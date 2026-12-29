//! End-to-end tests of the MVP (plan task Q3): everything goes through `App::dispatch`, on generated clips in
//! temporary folders, with the real audio engine playing into nothing. Exports are checked with `ffprobe` and
//! `ffmpeg`. Here and not in `tests/`, because `cts-app` has no library to link an integration test against.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::Arc;
use std::time::Duration;

use cts_core::edit::{Command, Edge};
use cts_core::file::ImportMode;
use cts_core::id::{ClipId, MediaId, TrackId};
use cts_core::model::{ClipContent, Project, Timing};
use cts_core::time::Time;
use cts_engine::audio::AudioEngine;
use cts_engine::audio::output::NullOutput;
use cts_engine::clock::MasterClock;
use cts_engine::export::Preset;
use cts_engine::timeline::Timeline;

use super::testing::*;
use super::*;

#[path = "../../../cts-media/tests/support/gen_fixtures.rs"]
mod gen_fixtures;

/// Frame rate of the edited project: that of the first clip.
const FPS: i64 = 30;

macro_rules! require_tools {
    () => {
        if !gen_fixtures::tools_available() {
            eprintln!("SKIPPED: this test needs `ffmpeg` and `ffprobe` on PATH");
            return;
        }
    };
}

// Helpers -------------------------------------------------------------------------------------------------

fn at(frame: i64) -> Time {
    Time::from_ticks(frame * Time::TICKS_PER_SECOND / FPS)
}

fn null_audio() -> state::ClockFactory {
    Arc::new(|on_event| {
        let empty = Timeline {
            project: Arc::new(Project::new("")),
            revision: 0,
            media_paths: Arc::default(),
            cache_dir: None,
        };
        let output = NullOutput::new(480, Duration::from_millis(10));
        AudioEngine::new(Box::new(output), empty, on_event)
            .map(|engine| Box::new(engine) as Box<dyn MasterClock>)
            .map_err(|err| err.to_string())
    })
}

/// An app with a new project.
fn new_project() -> (TestDir, TestApp) {
    let dir = TestDir::new();
    let app = TestApp::with_clock(dir.path(), null_audio());
    app.dispatch(AppAction::NewProject);
    app.wait_for("the new project", |s| s.phase() == Phase::Open);
    app.wait_for("the engine", |s| s.clock().is_some());
    app.wait_for("the tool check", |s| s.ffmpeg_available == Some(true));
    (dir, app)
}

/// A copy of a fixture next to the project, as the user's own file. On the same drive, so it can be linked.
fn own_file(dir: &TestDir, fixture: &Path, name: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::copy(fixture, &path).unwrap();
    path
}

/// Imports one file, answers "copy or link?" and waits until it is in the project folder.
fn import(app: &TestApp, path: &Path, mode: ImportMode, place_at: Option<Time>) -> MediaId {
    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
    app.dispatch(AppAction::Import {
        paths: vec![path.to_owned()],
        place_at,
    });
    app.wait_for("the import", |s| s.imports.is_empty());
    app.dispatch(AppAction::ChooseImportMode {
        mode,
        remember: false,
    });
    let media = app.with_state(|s| {
        let media = &s.content().unwrap().media;
        media.values().find(|m| m.name == name).unwrap().id
    });
    app.wait_for("the file to be ready", |s| {
        s.media_status(media) == Some(MediaStatus::Ready)
    });
    media
}

fn project_folder(app: &App) -> PathBuf {
    app.with_state(|s| s.project.as_ref().unwrap().folder.path().to_owned())
}

fn content(app: &App) -> Project {
    app.with_state(|s| s.content().unwrap().clone())
}

/// One line per clip, video first, then by start: `V a.mp4 0..30 from 0`, in frames.
fn layout(app: &App) -> Vec<String> {
    app.with_state(|s| {
        let media = &s.content().unwrap().media;
        let sequence = s.sequence().unwrap();
        let frames =
            |time: Time| (time.ticks() * FPS + Time::TICKS_PER_SECOND / 2) / Time::TICKS_PER_SECOND;
        let mut lines: Vec<(bool, i64, String)> = sequence
            .clips
            .values()
            .map(|clip| {
                let (audio, id, muted) = match &clip.content {
                    ClipContent::Visual { media, .. } => (false, *media, false),
                    ClipContent::Audio { media, mix, .. } => (true, *media, mix.muted),
                    ClipContent::Text { .. } => unreachable!(),
                };
                let Timing::Play { source_in, .. } = clip.timing else {
                    unreachable!()
                };
                let (start, length) = (frames(clip.start), frames(clip.duration));
                let line = format!(
                    "{} {} {start}..{} from {}{}{}",
                    if audio { "A" } else { "V" },
                    media[&id].name,
                    start + length,
                    frames(source_in),
                    if clip.link.is_some() { "" } else { " alone" },
                    if muted { " muted" } else { "" },
                );
                (audio, start, line)
            })
            .collect();
        lines.sort();
        lines.into_iter().map(|(_, _, line)| line).collect()
    })
}

/// The video clip that starts at this frame, and its track.
fn video_at(app: &App, frame: i64) -> (ClipId, TrackId) {
    app.with_state(|s| {
        let clip = s
            .sequence()
            .unwrap()
            .clips
            .values()
            .find(|c| matches!(c.content, ClipContent::Visual { .. }) && c.start == at(frame))
            .unwrap_or_else(|| panic!("no video clip at frame {frame}"));
        (clip.id, clip.track)
    })
}

/// Runs one edit and checks that it was not refused.
fn edit(app: &App, command: Command) {
    let before = content(app);
    app.dispatch(AppAction::Edit(command.clone()));
    assert_ne!(content(app), before, "{command:?} changed nothing");
}

/// Places `a.mp4` (copied, 2 s testsrc with a tone) and `b.mov` (linked, 5 s black with flashes and beeps),
/// then edits them into 5 s: a 0..1, a 1..3 with muted detached sound, b 3..5 from 2 s into its source.
/// Returns the project after every undo step, starting with the empty one.
fn edited_project(dir: &TestDir, app: &TestApp) -> Vec<Project> {
    let a = own_file(dir, &gen_fixtures::cfr(), "a.mp4");
    let b = own_file(dir, &gen_fixtures::flash_beep(), "b.mov");
    let mut history = vec![content(app)];

    let media_a = import(app, &a, ImportMode::Copy, Some(at(0)));
    history.push(content(app));
    import(app, &b, ImportMode::Link, Some(at(60)));
    history.push(content(app));
    assert_eq!(
        layout(app),
        [
            "V a.mp4 0..60 from 0",
            "V b.mov 60..210 from 0",
            "A a.mp4 0..60 from 0",
            "A b.mov 60..210 from 0",
        ],
        "after import"
    );

    let mut step = |name: &str, command: Command, expected: &[&str]| {
        edit(app, command);
        assert_eq!(layout(app), expected, "after {name}");
        history.push(content(app));
    };
    step(
        "place",
        Command::AddToTimeline {
            media: media_a,
            at: at(240),
        },
        &[
            "V a.mp4 0..60 from 0",
            "V b.mov 60..210 from 0",
            "V a.mp4 240..300 from 0",
            "A a.mp4 0..60 from 0",
            "A b.mov 60..210 from 0",
            "A a.mp4 240..300 from 0",
        ],
    );
    step(
        "split",
        Command::Split {
            clip: video_at(app, 60).0,
            at: at(120),
        },
        &[
            "V a.mp4 0..60 from 0",
            "V b.mov 60..120 from 0",
            "V b.mov 120..210 from 60",
            "V a.mp4 240..300 from 0",
            "A a.mp4 0..60 from 0",
            "A b.mov 60..120 from 0",
            "A b.mov 120..210 from 60",
            "A a.mp4 240..300 from 0",
        ],
    );
    step(
        "move with overwrite",
        Command::Move {
            clip: video_at(app, 240).0,
            start: at(30),
        },
        &[
            "V a.mp4 0..30 from 0",
            "V a.mp4 30..90 from 0",
            "V b.mov 90..120 from 30",
            "V b.mov 120..210 from 60",
            "A a.mp4 0..30 from 0",
            "A a.mp4 30..90 from 0",
            "A b.mov 90..120 from 30",
            "A b.mov 120..210 from 60",
        ],
    );
    step(
        "trim",
        Command::Trim {
            clip: video_at(app, 120).0,
            edge: Edge::Out,
            to: at(180),
        },
        &[
            "V a.mp4 0..30 from 0",
            "V a.mp4 30..90 from 0",
            "V b.mov 90..120 from 30",
            "V b.mov 120..180 from 60",
            "A a.mp4 0..30 from 0",
            "A a.mp4 30..90 from 0",
            "A b.mov 90..120 from 30",
            "A b.mov 120..180 from 60",
        ],
    );
    step(
        "delete",
        Command::Delete {
            clips: vec![video_at(app, 90).0],
        },
        &[
            "V a.mp4 0..30 from 0",
            "V a.mp4 30..90 from 0",
            "V b.mov 120..180 from 60",
            "A a.mp4 0..30 from 0",
            "A a.mp4 30..90 from 0",
            "A b.mov 120..180 from 60",
        ],
    );
    step(
        "close all gaps",
        Command::CloseAllGaps {
            track: video_at(app, 0).1,
        },
        &[
            "V a.mp4 0..30 from 0",
            "V a.mp4 30..90 from 0",
            "V b.mov 90..150 from 60",
            "A a.mp4 0..30 from 0",
            "A a.mp4 30..90 from 0",
            "A b.mov 90..150 from 60",
        ],
    );
    step(
        "detach audio",
        Command::DetachAudio {
            clip: video_at(app, 30).0,
        },
        &[
            "V a.mp4 0..30 from 0",
            "V a.mp4 30..90 from 0 alone",
            "V b.mov 90..150 from 60",
            "A a.mp4 0..30 from 0",
            "A a.mp4 30..90 from 0 alone",
            "A b.mov 90..150 from 60",
        ],
    );
    let sound = app.with_state(|s| {
        let clips = &s.sequence().unwrap().clips;
        let found = clips
            .values()
            .find(|c| matches!(c.content, ClipContent::Audio { .. }) && c.start == at(30));
        found.unwrap().id
    });
    step(
        "mute",
        Command::SetMuted {
            clip: sound,
            muted: true,
        },
        &[
            "V a.mp4 0..30 from 0",
            "V a.mp4 30..90 from 0 alone",
            "V b.mov 90..150 from 60",
            "A a.mp4 0..30 from 0",
            "A a.mp4 30..90 from 0 alone muted",
            "A b.mov 90..150 from 60",
        ],
    );
    history
}

/// Exports and waits. Returns the file.
fn export(app: &TestApp, preset: Preset, fit_mb: Option<u32>) -> PathBuf {
    app.dispatch(AppAction::Export { preset, fit_mb });
    app.wait_for("the export", |s| {
        s.exports.last().is_some_and(ExportEntry::is_finished)
    });
    app.with_state(|s| match &s.exports.last().unwrap().state {
        ExportState::Done(output) => output.file.clone().unwrap(),
        other => panic!("the export ended with {other:?}"),
    })
}

fn run(program: &str, before: &[&str], input: &Path, after: &[&str]) -> Vec<u8> {
    let output = Process::new(program)
        .args(before)
        .arg(input)
        .args(after)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{program}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// What `ffprobe` says about a finished file.
struct Probed {
    size: (u32, u32),
    frames: u32,
    seconds: f64,
    audio_streams: usize,
    bytes: u64,
}

fn ffprobe(path: &Path) -> Probed {
    let out = run(
        "ffprobe",
        &[
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            "stream=codec_type,width,height,nb_read_frames:format=duration",
            "-of",
            "json",
        ],
        path,
        &[],
    );
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let streams = json["streams"].as_array().unwrap();
    let video = streams.iter().find(|s| s["codec_type"] == "video").unwrap();
    let number = |value: &serde_json::Value| value.as_u64().unwrap() as u32;
    Probed {
        size: (number(&video["width"]), number(&video["height"])),
        frames: video["nb_read_frames"].as_str().unwrap().parse().unwrap(),
        seconds: json["format"]["duration"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
        audio_streams: streams
            .iter()
            .filter(|s| s["codec_type"] == "audio")
            .count(),
        bytes: std::fs::metadata(path).unwrap().len(),
    }
}

/// Every frame, scaled to `size`, as grey bytes.
fn grey_frames(path: &Path, filter: &str, size: (usize, usize)) -> Vec<Vec<u8>> {
    let filter = format!("{filter}scale={}:{},format=gray", size.0, size.1);
    let bytes = run(
        "ffmpeg",
        &["-v", "error", "-i"],
        path,
        &[
            "-map",
            "0:v",
            "-fps_mode",
            "passthrough",
            "-vf",
            &filter,
            "-f",
            "rawvideo",
            "-",
        ],
    );
    bytes
        .chunks_exact(size.0 * size.1)
        .map(<[u8]>::to_vec)
        .collect()
}

/// The loudest sample between two times, 0 to 1.
fn peak(path: &Path, from: f64, to: f64) -> f32 {
    let bytes = run(
        "ffmpeg",
        &["-v", "error", "-i"],
        path,
        &[
            "-map", "0:a", "-ac", "1", "-ar", "48000", "-f", "f32le", "-",
        ],
    );
    let samples = bytes.chunks_exact(4).skip((from * 48_000.0) as usize);
    samples
        .take(((to - from) * 48_000.0) as usize)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs())
        .fold(0.0, f32::max)
}

fn difference(a: &[u8], b: &[u8]) -> f64 {
    let total: u64 = a
        .iter()
        .zip(b)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    total as f64 / a.len() as f64
}

// Editing and the project folder --------------------------------------------------------------------------

#[test]
fn imports_by_copy_and_by_link() {
    require_tools!();
    let (dir, app) = new_project();
    let a = own_file(&dir, &gen_fixtures::cfr(), "a.mp4");
    let b = own_file(&dir, &gen_fixtures::flash_beep(), "b.mov");
    import(&app, &a, ImportMode::Copy, None);
    import(&app, &b, ImportMode::Link, None);
    let media = project_folder(&app).join("media");
    let inode = |path: &Path| std::fs::metadata(path).unwrap().ino();
    assert_ne!(inode(&media.join("a.mp4")), inode(&a), "copy");
    assert_eq!(
        std::fs::read(media.join("a.mp4")).unwrap(),
        std::fs::read(&a).unwrap()
    );
    assert_eq!(inode(&media.join("b.mov")), inode(&b), "link");
}

#[test]
fn every_edit_can_be_undone_and_redone() {
    require_tools!();
    let (dir, app) = new_project();
    let history = edited_project(&dir, &app);

    for (step, expected) in history.iter().enumerate().rev().skip(1) {
        app.dispatch(AppAction::Undo);
        assert_eq!(content(&app), *expected, "undo back to step {step}");
    }
    assert!(!app.with_state(|s| s.can_undo()));
    for (step, expected) in history.iter().enumerate().skip(1) {
        app.dispatch(AppAction::Redo);
        assert_eq!(content(&app), *expected, "redo to step {step}");
    }
    assert!(!app.with_state(|s| s.can_redo()));
    assert!(app.with_state(|s| s.missing_media().is_empty()));
}

#[test]
fn reopening_gives_the_same_project_playhead_and_zoom() {
    require_tools!();
    let (dir, app) = new_project();
    edited_project(&dir, &app);
    app.dispatch(AppAction::Seek(at(100)));
    app.dispatch(AppAction::SetView {
        zoom: 47.5,
        scroll: at(30),
    });
    let before = content(&app);
    let folder = project_folder(&app);
    app.close();
    app.open(&folder);
    assert_eq!(content(&app), before);
    app.with_state(|s| {
        assert_eq!(s.playhead, at(100));
        let session = s.session().unwrap();
        assert_eq!((session.zoom, session.scroll), (Some(47.5), at(30)));
    });
}

#[test]
fn a_second_window_cannot_open_the_same_project() {
    let (dir, app) = new_project();
    let folder = project_folder(&app);
    let second = TestApp::new(dir.path());
    second.dispatch(AppAction::OpenProject(folder));
    second.wait_for("the refusal", |s| {
        s.notices.iter().any(|n| n.text.contains("already open"))
    });
    assert_eq!(second.with_state(|s| s.phase()), Phase::NoProject);
}

/// Changes the project's name in its file, as a text editor would. Returns what the file then holds.
fn edit_outside(folder: &Path) -> Vec<u8> {
    let file = folder.join("project.ctso.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let old = text.lines().find(|l| l.starts_with("  \"name\"")).unwrap();
    let changed = text.replace(old, "  \"name\": \"outside\",");
    std::fs::write(&file, &changed).unwrap();
    changed.into_bytes()
}

/// An edited project whose file was then changed outside the app, with the question waiting.
fn changed_outside() -> (TestDir, TestApp, Vec<u8>) {
    let (dir, app) = new_project();
    edited_project(&dir, &app);
    let folder = project_folder(&app);
    // Everything saved first, or the app's own pending write and the outside one cross.
    app.close();
    app.open(&folder);
    let outside = edit_outside(&folder);
    app.wait_for("the question", |s| s.external_change.is_some());
    (dir, app, outside)
}

#[test]
fn reload_takes_the_outside_edit_as_one_undo_step() {
    require_tools!();
    let (_dir, app, _) = changed_outside();
    let mine = content(&app);
    app.dispatch(AppAction::ReloadFromDisk);
    app.wait_for("the reload", |s| s.external_change.is_none());
    let mut theirs = mine.clone();
    theirs.name = "outside".to_owned();
    assert_eq!(content(&app), theirs);
    app.dispatch(AppAction::Undo);
    assert_eq!(content(&app), mine);
}

#[test]
fn keep_mine_saves_my_version_and_backs_up_the_outside_one() {
    require_tools!();
    let (_dir, app, outside) = changed_outside();
    let mine = content(&app);
    let folder = project_folder(&app);
    app.dispatch(AppAction::KeepMine);
    app.wait_for("the answer", |s| s.external_change.is_none());
    app.close();

    let kept = std::fs::read_dir(folder.join("backups"))
        .unwrap()
        .any(|entry| std::fs::read(entry.unwrap().path()).unwrap() == outside);
    assert!(kept, "no backup holds the outside version");
    app.open(&folder);
    assert_eq!(content(&app), mine);
}

// Export --------------------------------------------------------------------------------------------------

#[test]
fn mp4_export_shows_the_edits() {
    require_tools!();
    let (dir, app) = new_project();
    edited_project(&dir, &app);
    let file = export(&app, Preset::Mp4Original, None);
    let probed = ffprobe(&file);
    assert_eq!((probed.size, probed.frames), ((320, 240), 150));
    assert!((probed.seconds - 5.0).abs() < 0.05, "{}", probed.seconds);
    assert_eq!(probed.audio_streams, 1);

    // The first flash of `b` that the trim and the moves left over is at 3.0 s.
    let brightness: Vec<u32> = grey_frames(&file, "", (1, 1))
        .iter()
        .map(|f| u32::from(f[0]))
        .collect();
    let white: Vec<usize> = (0..150).filter(|&n| brightness[n] > 170).collect();
    assert_eq!(white, [90, 91, 92]);
    assert!(brightness[93..].iter().all(|&b| b < 30), "`b` is black");
    assert!(brightness[..90].iter().all(|&b| b > 30), "`a` is testsrc");

    assert!(peak(&file, 0.2, 0.8) > 0.05, "the tone of `a`");
    assert!(peak(&file, 1.2, 2.8) < 0.01, "the muted clip");
    assert!(peak(&file, 3.02, 3.08) > 0.5, "the beep with the flash");
    assert!(peak(&file, 3.3, 4.8) < 0.01, "after the beep");
}

#[test]
fn gif_export_of_the_edits_has_15_fps_and_no_sound() {
    require_tools!();
    let (dir, app) = new_project();
    edited_project(&dir, &app);
    let probed = ffprobe(&export(&app, Preset::MemeGif, None));
    assert_eq!((probed.size, probed.frames), ((320, 240), 75));
    assert!((probed.seconds - 5.0).abs() < 0.1, "{}", probed.seconds);
    assert_eq!(probed.audio_streams, 0);
}

#[test]
fn mp4_export_with_all_audio_muted_has_no_audio_stream() {
    require_tools!();
    let (dir, app) = new_project();
    let a = own_file(&dir, &gen_fixtures::cfr(), "a.mp4");
    import(&app, &a, ImportMode::Copy, Some(Time::ZERO));
    let clip = video_at(&app, 0).0;
    edit(&app, Command::SetMuted { clip, muted: true });
    let probed = ffprobe(&export(&app, Preset::Mp4Original, None));
    assert_eq!((probed.frames, probed.audio_streams), (60, 0));
}

/// A project of `copies` times one second of noise with a tone, which compresses badly.
fn noise_project(copies: i64) -> (TestDir, TestApp) {
    let noise = gen_fixtures::fixture(
        "flow-noise.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=gray:s=320x240:r=30:d=1,noise=alls=80:allf=t+u",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=48000:d=1",
            "-c:v",
            "libx264",
            "-crf",
            "36",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ],
    );
    let (dir, app) = new_project();
    let own = own_file(&dir, &noise, "noise.mp4");
    let media = import(&app, &own, ImportMode::Copy, Some(Time::ZERO));
    for n in 1..copies {
        let at = at(n * FPS);
        edit(&app, Command::AddToTimeline { media, at });
    }
    (dir, app)
}

#[test]
fn mp4_stays_under_the_size_limit() {
    require_tools!();
    let (_dir, app) = noise_project(6);
    let free = ffprobe(&export(&app, Preset::Mp4Original, None));
    assert!(
        free.bytes > 1_000_000,
        "the limit must matter: {}",
        free.bytes
    );
    let fitted = ffprobe(&export(&app, Preset::Mp4Original, Some(1)));
    assert!(fitted.bytes <= 1_000_000, "{}", fitted.bytes);
    assert_eq!((fitted.frames, fitted.audio_streams), (180, 1));
    assert!((fitted.seconds - 6.0).abs() < 0.05, "{}", fitted.seconds);
}

#[test]
fn gif_stays_under_the_size_limit() {
    require_tools!();
    let (_dir, app) = noise_project(1);
    let free = ffprobe(&export(&app, Preset::MemeGif, None));
    assert!(
        free.bytes > 1_000_000,
        "the limit must matter: {}",
        free.bytes
    );
    let fitted = ffprobe(&export(&app, Preset::MemeGif, Some(1)));
    assert!(fitted.bytes <= 1_000_000, "{}", fitted.bytes);
    // The frame rate may be lowered to fit; the length may not.
    assert!((fitted.seconds - 1.0).abs() < 0.11, "{}", fitted.seconds);
}

#[test]
fn a_portrait_phone_clip_exports_upright() {
    require_tools!();
    let (dir, app) = new_project();
    let own = own_file(&dir, &gen_fixtures::portrait_rotated(), "phone.mp4");
    import(&app, &own, ImportMode::Copy, Some(Time::ZERO));
    let file = export(&app, Preset::Mp4Original, None);
    assert_eq!(ffprobe(&file).size, (180, 320));

    // `ffmpeg` turns the source upright by itself, so it shows what a player would.
    let size = (90, 160);
    let source = &grey_frames(&own, "", size)[10];
    let upside_down = &grey_frames(&own, "hflip,vflip,", size)[10];
    let exported = &grey_frames(&file, "", size)[10];
    let (right, wrong) = (
        difference(exported, source),
        difference(exported, upside_down),
    );
    assert!(
        right < 8.0 && wrong > 3.0 * right,
        "{right} against {wrong}"
    );
}

#[test]
fn a_gif_on_the_timeline_exports_as_mp4_and_gif() {
    require_tools!();
    let (dir, app) = new_project();
    let own = own_file(&dir, &gen_fixtures::gif(), "anim.gif");
    import(&app, &own, ImportMode::Copy, Some(Time::ZERO));
    // Only a video sets the frame rate (ADR 0005), so the timeline stays at 30 fps and the GIF export at 15.
    for (preset, frame_count) in [(Preset::Mp4Original, 45), (Preset::MemeGif, 23)] {
        let file = export(&app, preset, None);
        let probed = ffprobe(&file);
        assert_eq!(
            (probed.size, probed.frames),
            ((96, 64), frame_count),
            "{preset:?}"
        );
        assert!((probed.seconds - 1.5).abs() < 0.05, "{}", probed.seconds);
        assert_eq!(probed.audio_streams, 0);
        let frames = grey_frames(&file, "", (96, 64));
        assert!(
            difference(&frames[0], &frames[frames.len() - 1]) > 1.0,
            "it moves"
        );
    }
}

#[test]
fn an_odd_sized_clip_exports_with_even_sides() {
    require_tools!();
    let odd = gen_fixtures::fixture(
        "flow-odd.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=321x241:r=30:d=0.5",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv444p",
        ],
    );
    let (dir, app) = new_project();
    let own = own_file(&dir, &odd, "odd.mp4");
    import(&app, &own, ImportMode::Copy, Some(Time::ZERO));
    let probed = ffprobe(&export(&app, Preset::Mp4Original, None));
    assert_eq!((probed.size, probed.frames), ((320, 240), 15));
}
