//! Tests against real files. The files are generated with the `ffmpeg` command-line tool on first use, into
//! Cargo's temporary folder for integration tests (`target/tmp/`, never committed), and `ffprobe` provides
//! the expected answers.
//!
//! Every test is skipped, with a message, when `ffmpeg` or `ffprobe` is not on `PATH`.

use std::ffi::{OsStr, OsString};
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use cts_core::time::{Rational, Time};
use cts_media::{FrameIndex, MediaError, MediaKind, probe, pts_to_time};

// ---------------------------------------------------------------------------------------------------------
// Helpers: tools, fixtures, ffprobe answers
// ---------------------------------------------------------------------------------------------------------

/// True if both `ffmpeg` and `ffprobe` can be run.
fn tools_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let works = |tool: &str| {
            Command::new(tool)
                .arg("-version")
                .output()
                .is_ok_and(|out| out.status.success())
        };
        works("ffmpeg") && works("ffprobe")
    })
}

/// Returns early from a test (as a skip) when the tools are missing.
macro_rules! require_tools {
    () => {
        if !tools_available() {
            eprintln!("SKIPPED: this test needs `ffmpeg` and `ffprobe` on PATH to generate and check media");
            return;
        }
    };
}

/// Runs a program and returns its standard output. Panics with its error output if it fails.
fn run<S: AsRef<OsStr> + Debug>(program: &str, args: &[S]) -> String {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|err| panic!("cannot run {program}: {err}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("tool output is UTF-8")
}

/// Splits a command line at spaces and puts `input` in place of the word `INPUT`. The path stays one
/// argument even if it contains spaces; no other argument may contain one.
fn command_line(template: &str, input: Option<&Path>) -> Vec<OsString> {
    template
        .split_whitespace()
        .map(|word| match (word, input) {
            ("INPUT", Some(path)) => path.as_os_str().to_owned(),
            _ => OsString::from(word),
        })
        .collect()
}

/// Folder for generated media. Bump the version when a recipe changes, so old files aren't reused.
fn fixture_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cts-media-fixtures-v2");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The file `name` in the fixture folder, generated with `ffmpeg <args> <output>` if it doesn't exist yet.
/// `args` is a command line for [`command_line`]. The file is written under a temporary name and renamed,
/// so an interrupted run never leaves half a file.
fn fixture(name: &str, args: &str) -> PathBuf {
    fixture_from(name, args, None)
}

/// Like [`fixture`], made from another file, which replaces the word `INPUT` in `args`.
fn fixture_from(name: &str, args: &str, input: Option<&Path>) -> PathBuf {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = fixture_dir().join(name);
    if !path.exists() {
        // Keep the extension last: ffmpeg picks the output format from it.
        let partial = fixture_dir().join(format!("partial-{name}"));
        let mut all_args = command_line("-hide_banner -loglevel error -y", None);
        all_args.extend(command_line(args, input));
        all_args.push(partial.clone().into_os_string());
        run("ffmpeg", &all_args);
        std::fs::rename(&partial, &path).unwrap();
    }
    path
}

/// 2 s of 30 fps H.264 with B-frames, a keyframe every 15 frames, plus 48 kHz AAC audio.
fn cfr_clip() -> PathBuf {
    fixture(
        "cfr-bframes.mp4",
        "-f lavfi -i testsrc=s=160x96:r=30:d=2 \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration=2 \
         -c:v libx264 -bf 2 -g 15 -pix_fmt yuv420p -c:a aac",
    )
}

/// 3 s of variable frame rate H.264 with B-frames, time base 1/90000. Frame `n` is meant to be at
/// `(3000 n + 1200 (n mod 3)) / 90000` s (the recipe of spike S2): gaps of 46.7, 46.7 and 6.7 ms. The
/// encoder moves a few frames by one unit (frame 9 lands on 26999), which is why tests compare with ffprobe.
fn vfr_clip() -> PathBuf {
    fixture(
        "vfr-bframes.mp4",
        "-f lavfi -i testsrc2=s=160x96:r=30:d=3 \
         -vf settb=1/90000,setpts='(N*3000+mod(N,3)*1200)/90000/TB' \
         -fps_mode passthrough -enc_time_base:v 1/90000 \
         -c:v libx264 -bf 2 -g 20 -pix_fmt yuv420p -video_track_timescale 90000",
    )
}

/// The CFR clip cut by stream copy at 0.3 s: MP4 edit list, the first 9 packets are marked "discard".
fn edit_list_clip() -> PathBuf {
    let source = cfr_clip();
    fixture_from(
        "edit-list.mp4",
        "-ss 0.3 -i INPUT -c copy -an",
        Some(&source),
    )
}

/// 25 fps H.264 in Matroska (time base 1/1000) where frames 4 and 5 share the timestamp 160 ms.
fn duplicate_timestamp_clip() -> PathBuf {
    let base = fixture(
        "dup-base.mkv",
        "-f lavfi -i testsrc=s=96x64:r=25:d=1 -c:v libx264 -bf 0 -g 10 -pix_fmt yuv420p",
    );
    fixture_from(
        "duplicate-pts.mkv",
        "-i INPUT -c copy -bsf:v setts=ts='if(eq(N,5),PREV_INPTS,PTS)'",
        Some(&base),
    )
}

/// 2 s of video (B-frames) and sound whose timestamps start at `offset` seconds (plus 1.4 s for MPEG-TS).
fn offset_clip(name: &str, offset: &str) -> PathBuf {
    let args = format!(
        "-f lavfi -i testsrc=s=160x96:r=30:d=2 \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration=2 \
         -c:v libx264 -bf 2 -g 15 -pix_fmt yuv420p -c:a aac -output_ts_offset {offset}"
    );
    fixture(name, &args)
}

/// Files that don't start at timestamp 0: MPEG-TS, a recording that starts 10 hours in, Matroska, MP4.
fn offset_clips() -> [PathBuf; 4] {
    [
        offset_clip("offset.ts", "0"),
        offset_clip("offset-hours.ts", "36000"),
        offset_clip("offset.mkv", "0.5"),
        offset_clip("offset.mp4", "1"),
    ]
}

fn gif_clip() -> PathBuf {
    fixture("anim.gif", "-f lavfi -i testsrc=s=96x64:r=10:d=1.5")
}

fn webp_clip() -> PathBuf {
    fixture(
        "anim.webp",
        "-f lavfi -i testsrc=s=96x64:r=10:d=1.5 -c:v libwebp_anim -loop 0",
    )
}

fn apng_clip() -> PathBuf {
    fixture("anim.apng", "-f lavfi -i testsrc=s=96x64:r=10:d=1 -plays 0")
}

/// One frame of the test picture.
fn still(name: &str, extra: &str) -> PathBuf {
    let args = format!("-f lavfi -i testsrc=s=96x64:r=1:d=1 -frames:v 1 {extra}");
    fixture(name, &args)
}

/// Every frame's PTS as `ffprobe -show_frames` lists them (decoded frames, presentation order).
fn ffprobe_frame_pts(path: &Path) -> Vec<i64> {
    ffprobe_frame_field(path, "pts")
        .iter()
        .map(|value| value.parse().unwrap())
        .collect()
}

/// Every frame's key-frame flag as `ffprobe -show_frames` lists them.
fn ffprobe_frame_keys(path: &Path) -> Vec<bool> {
    ffprobe_frame_field(path, "key_frame")
        .iter()
        .map(|value| value == "1")
        .collect()
}

fn ffprobe_frame_field(path: &Path, field: &str) -> Vec<String> {
    let template =
        format!("-v error -select_streams v:0 -show_entries frame={field} -of csv=p=0 INPUT");
    let output = run("ffprobe", &command_line(&template, Some(path)));
    output
        .lines()
        .map(|line| line.trim().trim_end_matches(',').to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Checks the done criterion of M1: same frame count and timestamps as `ffprobe -show_frames`.
fn assert_index_matches_ffprobe(path: &Path) -> FrameIndex {
    let info = probe(path).unwrap();
    let stream = info.video.as_ref().expect("a video stream").stream_index;
    let index = FrameIndex::build(path, stream).unwrap();
    let ours: Vec<i64> = index.frames().iter().map(|frame| frame.pts).collect();
    let expected = ffprobe_frame_pts(path);
    assert_eq!(
        ours.len(),
        expected.len(),
        "frame count of {}",
        path.display()
    );
    assert_eq!(ours, expected, "frame timestamps of {}", path.display());
    // Every frame's time is the shared conversion of its PTS, counted from the start of the file.
    for frame in index.frames() {
        assert_eq!(
            frame.time,
            pts_to_time(frame.pts, index.time_base())
                .unwrap()
                .checked_sub(info.file_start)
                .unwrap()
        );
    }
    index
}

fn seconds(numerator: i64, denominator: i64) -> Time {
    pts_to_time(numerator, Rational::new(1, denominator)).unwrap()
}

// ---------------------------------------------------------------------------------------------------------
// Frame index
// ---------------------------------------------------------------------------------------------------------

#[test]
fn source_time_starts_with_the_file() {
    require_tools!();
    let frame = seconds(1, 30);
    for path in offset_clips() {
        let name = path.display();
        let info = probe(&path).unwrap();
        assert!(info.file_start > seconds(2, 5), "{name}");
        let video_start = info.video.unwrap().start_time.unwrap();
        let audio_start = info.audio[0].start_time.unwrap();
        // The sound may start earlier by its priming samples (1024 of 48000), which stays so.
        assert_eq!(video_start.min(audio_start), Time::ZERO, "{name}");
        assert!(video_start < frame, "{name}: {video_start}");

        let index = assert_index_matches_ffprobe(&path);
        assert_eq!(index.len(), 60, "{name}");
        assert_eq!(index.frames()[0].time, video_start, "{name}");
        // The length reaches the end of the last frame, and not much further.
        let end = index.frames()[59].time.checked_add(frame).unwrap();
        let duration = info.duration.unwrap();
        assert!(
            duration >= end.checked_sub(seconds(1, 1000)).unwrap(),
            "{name}: {duration}, {end}"
        );
        assert!(
            duration < end.checked_add(seconds(1, 20)).unwrap(),
            "{name}: {duration}, {end}"
        );

        // Saved indexes keep the start.
        let file = fixture_dir().join(format!("{}.idx", path.file_name().unwrap().display()));
        index.save(&file).unwrap();
        assert_eq!(FrameIndex::load(&file).unwrap(), index, "{name}");
    }
    // Negative priming timestamps and edit lists don't move anything.
    for path in [cfr_clip(), edit_list_clip()] {
        assert_eq!(probe(&path).unwrap().file_start, Time::ZERO);
    }
}

#[test]
fn seeks_are_exact_in_files_that_start_late() {
    require_tools!();
    for path in offset_clips() {
        check_seeks(&path, SOFTWARE, "nv12");
        check_sequential(&path, SOFTWARE, "nv12");
        if !skip_without_vaapi() {
            check_seeks(&path, HARDWARE, "nv12");
        }
    }
}

#[test]
fn vfr_index_matches_ffprobe() {
    require_tools!();
    let path = vfr_clip();
    let index = assert_index_matches_ffprobe(&path);
    assert_eq!(index.len(), 90);
    assert!(index.is_variable_rate());
    assert_eq!(index.duplicate_timestamps(), 0);
    // H.264 keyframe flags agree with the decoder's too.
    let keys: Vec<bool> = index.frames().iter().map(|frame| frame.keyframe).collect();
    assert_eq!(keys, ffprobe_frame_keys(&path));

    // Lookups land on the frame showing: frame 1 starts at 4200, frame 2 at 8400 (in 1/90000 s; the
    // recipe's pattern, which the encoder keeps for these frames).
    assert_eq!(index.frame_at(seconds(4198, 90_000)), Some(0));
    assert_eq!(index.frame_at(seconds(4200, 90_000)), Some(1));
    assert_eq!(index.frame_at(seconds(8398, 90_000)), Some(1));
    assert_eq!(index.frame_at(seconds(8400, 90_000)), Some(2));
}

#[test]
fn cfr_index_with_bframes_matches_ffprobe() {
    require_tools!();
    let path = cfr_clip();
    let index = assert_index_matches_ffprobe(&path);
    assert_eq!(index.len(), 60);
    assert!(!index.is_variable_rate());
    assert_eq!(index.longest_gop_frames(), 15);
    assert_eq!(index.longest_keyframe_interval(), Some(seconds(1, 2)));
    let keys: Vec<bool> = index.frames().iter().map(|frame| frame.keyframe).collect();
    assert_eq!(keys, ffprobe_frame_keys(&path));
    // With B-frames, DTS differs from PTS for some frames.
    assert!(index.frames().iter().any(|frame| frame.dts != frame.pts));

    // Keyframes every 15 frames = every 0.5 s.
    let key = index.keyframe_before(seconds(1, 1)).unwrap();
    assert_eq!(key.time, seconds(1, 1));
    let key = index.keyframe_before(seconds(99, 100)).unwrap();
    assert_eq!(key.time, seconds(1, 2));
    assert!(!key.hidden);
    assert_eq!(index.keyframe_before(seconds(-2, 1000)), None);
}

#[test]
fn duplicate_timestamps_last_frame_in_decode_order_wins() {
    require_tools!();
    let path = duplicate_timestamp_clip();
    let index = assert_index_matches_ffprobe(&path);
    assert_eq!(index.duplicate_timestamps(), 1);
    let frames = index.frames();
    assert_eq!((frames[4].pts, frames[5].pts), (160, 160));
    // Both frames at 160 ms are in the index; the one decoded later (file position 5) is shown.
    assert_eq!(index.frame_at(seconds(160, 1000)), Some(5));
    assert_eq!(index.frame_at(seconds(238, 1000)), Some(5));
    assert_eq!(index.frame_at(seconds(158, 1000)), Some(3));
}

#[test]
fn edit_list_hides_frames_but_keeps_their_keyframe_for_seeking() {
    require_tools!();
    let path = edit_list_clip();
    let index = assert_index_matches_ffprobe(&path);
    assert_eq!(index.discarded_packets(), 9);
    let first = index.frames()[0];
    assert_eq!(first.pts, 0);
    assert!(
        !first.keyframe,
        "the first shown frame is not a keyframe after the cut"
    );
    // To show 0 s, decoding must start at the hidden keyframe before it.
    let key = index.keyframe_before(Time::ZERO).unwrap();
    assert!(key.hidden);
    assert!(key.pts < 0 && key.dts <= key.pts);
}

#[test]
fn animated_image_indexes_match_ffprobe() {
    require_tools!();
    for (path, frames) in [(gif_clip(), 15), (webp_clip(), 15), (apng_clip(), 10)] {
        let index = assert_index_matches_ffprobe(&path);
        assert_eq!(index.len(), frames, "{}", path.display());
    }
}

#[test]
fn saved_index_loads_back_identical() {
    require_tools!();
    let path = edit_list_clip();
    let index = FrameIndex::build(&path, 0).unwrap();
    assert_eq!(index.source_size(), std::fs::metadata(&path).unwrap().len());
    let file = fixture_dir().join("saved-index-test.idx");
    index.save(&file).unwrap();
    assert_eq!(FrameIndex::load(&file).unwrap(), index);
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn index_errors() {
    require_tools!();
    let path = cfr_clip();
    assert!(matches!(
        FrameIndex::build(&path, 1),
        Err(MediaError::NotVideo { stream: 1, .. })
    ));
    assert!(matches!(
        FrameIndex::build(&path, 7),
        Err(MediaError::NoSuchStream { stream: 7, .. })
    ));
    let cancel = AtomicBool::new(true);
    assert!(matches!(
        FrameIndex::build_cancellable(&path, 0, &cancel),
        Err(MediaError::Cancelled)
    ));
}

// ---------------------------------------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------------------------------------

#[test]
fn probe_video_with_audio() {
    require_tools!();
    let info = probe(&cfr_clip()).unwrap();
    assert_eq!(info.kind, MediaKind::Video);
    assert_eq!(info.duration, Some(seconds(2, 1)));
    assert_eq!(info.stream_count, 2);
    let video = info.video.as_ref().unwrap();
    assert_eq!((video.width, video.height), (160, 96));
    assert_eq!((video.rotation, video.mirrored), (0, false));
    assert_eq!(video.codec, "h264");
    assert!(video.decodable);
    assert_eq!(video.nominal_rate.unwrap().to_string(), "30");
    assert!(!video.variable_rate);
    assert_eq!(video.pixel_format.as_deref(), Some("yuv420p"));
    assert_eq!(video.bit_depth, Some(8));
    assert!(!video.hdr);
    assert_eq!(info.audio.len(), 1);
    let audio = &info.audio[0];
    assert_eq!((audio.sample_rate, audio.channels), (48_000, 1));
    assert_eq!(audio.codec, "aac");
    assert_eq!(audio.time_base, Rational::new(1, 48_000));

    // The project model's view of the same facts.
    let probe = info.to_probe();
    assert_eq!(probe.duration, info.duration);
    assert_eq!(probe.video.as_ref().unwrap().width, 160);
    assert_eq!(probe.audio.len(), 1);
    assert_eq!(info.model_kind(), cts_core::model::MediaKind::Video);
}

#[test]
fn probe_flags_vfr_clip() {
    require_tools!();
    let video = probe(&vfr_clip()).unwrap().video.unwrap();
    assert!(video.variable_rate);
    assert_eq!(video.time_base, Rational::new(1, 90_000));
}

#[test]
fn probe_is_fast() {
    require_tools!();
    // A bigger clip than the others: 720p, 5 s, with audio.
    let path = fixture(
        "speed-720p.mp4",
        "-f lavfi -i testsrc2=s=1280x720:r=30:d=5 -f lavfi -i sine=duration=5 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac",
    );
    probe(&path).unwrap(); // warm-up: FFmpeg initialisation and the page cache
    let started = Instant::now();
    const RUNS: u32 = 10;
    for _ in 0..RUNS {
        probe(&path).unwrap();
    }
    let per_probe = started.elapsed() / RUNS;
    eprintln!("probe took {per_probe:?} per call");
    assert!(per_probe.as_millis() < 100, "probe took {per_probe:?}");
}

#[test]
fn probe_animated_images() {
    require_tools!();
    for (path, frames, duration) in [
        (gif_clip(), 15, seconds(3, 2)),
        (webp_clip(), 15, seconds(3, 2)),
        (apng_clip(), 10, seconds(1, 1)),
    ] {
        let info = probe(&path).unwrap();
        assert_eq!(info.kind, MediaKind::AnimatedImage, "{}", path.display());
        assert_eq!(info.duration, Some(duration), "{}", path.display());
        let video = info.video.unwrap();
        assert_eq!(video.frame_count, Some(frames), "{}", path.display());
        assert!(!video.variable_rate, "{}", path.display());
        assert_eq!(video.nominal_rate.unwrap().to_string(), "10");
    }
    // ffprobe says argb for animated WebP, but the decoder gives yuva420p: the probe only reports.
    let webp = probe(&webp_clip()).unwrap().video.unwrap();
    assert_eq!(webp.pixel_format.as_deref(), Some("argb"));
}

#[test]
fn probe_still_images() {
    require_tools!();
    let files = [
        still("still.png", ""),
        still("still.jpg", ""),
        still("still.webp", "-c:v libwebp"),
        fixture(
            "one-frame.gif",
            "-f lavfi -i testsrc=s=96x64:r=10:d=1 -frames:v 1",
        ),
    ];
    for path in files {
        let info = probe(&path).unwrap();
        assert_eq!(info.kind, MediaKind::Image, "{}", path.display());
        assert_eq!(info.duration, None, "{}", path.display());
        let video = info.video.as_ref().unwrap();
        assert_eq!((video.width, video.height), (96, 64), "{}", path.display());
        assert_eq!(video.frame_count, Some(1));
        assert_eq!(info.model_kind(), cts_core::model::MediaKind::Image);
    }
}

#[test]
fn probe_audio_only() {
    require_tools!();
    let path = fixture(
        "audio.m4a",
        "-f lavfi -i sine=sample_rate=44100:duration=1 -ac 2 -c:a aac",
    );
    let info = probe(&path).unwrap();
    assert_eq!(info.kind, MediaKind::Audio);
    assert!(info.video.is_none());
    assert_eq!(
        (info.audio[0].sample_rate, info.audio[0].channels),
        (44_100, 2)
    );
    assert_eq!(info.duration, Some(seconds(1, 1)));
}

/// Rotation and mirroring for all eight orientations, checked against `ffmpeg`'s own autorotate: turning
/// the stored picture the way the probe says must give exactly the picture `ffmpeg` shows.
#[test]
fn orientation_matches_ffmpeg_autorotate() {
    require_tools!();
    // A non-square, asymmetric test picture, so every wrong turn or flip changes the pixels.
    let base = fixture(
        "orientation-base.mp4",
        "-f lavfi -i testsrc=s=160x96:r=5:d=1 -c:v libx264 -pix_fmt yuv420p",
    );
    // (file, ffmpeg options that write the display matrix, expected rotation, expected mirrored)
    let cases = [
        ("orient-none.mp4", "", 0, false),
        ("orient-r90.mp4", "-display_rotation 90", 270, false), // the owner's phone
        ("orient-r180.mp4", "-display_rotation 180", 180, false),
        ("orient-r270.mp4", "-display_rotation 270", 90, false),
        ("orient-rm90.mp4", "-display_rotation -90", 90, false),
        ("orient-h.mp4", "-display_hflip", 0, true),
        (
            "orient-r90h.mp4",
            "-display_rotation 90 -display_hflip",
            90,
            true,
        ),
        (
            "orient-r180h.mp4",
            "-display_rotation 180 -display_hflip",
            180,
            true,
        ),
        (
            "orient-r270h.mp4",
            "-display_rotation 270 -display_hflip",
            270,
            true,
        ),
        ("orient-v.mp4", "-display_vflip", 180, true),
    ];
    for (name, display_options, rotation, mirrored) in cases {
        let args = format!("{display_options} -i INPUT -c copy");
        let path = fixture_from(name, &args, Some(&base));
        let video = probe(&path).unwrap().video.unwrap();
        assert_eq!(
            (video.rotation, video.mirrored),
            (rotation, mirrored),
            "{name}"
        );

        // Our transform, written as ffmpeg filters: mirror first, then turn clockwise.
        let mut filters = Vec::new();
        if video.mirrored {
            filters.push("hflip");
        }
        filters.push(match video.rotation {
            0 => "null",
            90 => "transpose=clock",
            180 => "hflip,vflip",
            270 => "transpose=cclock",
            other => panic!("unexpected rotation {other}"),
        });
        let filter = filters.join(",");
        let ours_template =
            format!("-v error -noautorotate -i INPUT -vf {filter} -frames:v 1 -f md5 -");
        let ours = run("ffmpeg", &command_line(&ours_template, Some(&path)));
        let upright_template = "-v error -i INPUT -frames:v 1 -f md5 -";
        let ffmpeg_upright = run("ffmpeg", &command_line(upright_template, Some(&path)));
        assert_eq!(
            ours, ffmpeg_upright,
            "{name}: our orientation differs from ffmpeg's autorotate"
        );
        let (shown_w, shown_h) = video.display_size();
        if rotation == 90 || rotation == 270 {
            assert_eq!((shown_w, shown_h), (96, 160), "{name}");
        }
    }
}

#[test]
fn probe_errors() {
    require_tools!();
    let missing = fixture_dir().join("does-not-exist.mp4");
    match probe(&missing) {
        Err(MediaError::Io { source, .. }) => {
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound)
        }
        other => panic!("expected Io error, got {other:?}"),
    }
    let text = fixture_dir().join("not-media.mp4");
    std::fs::write(&text, "this is not a video").unwrap();
    assert!(matches!(probe(&text), Err(MediaError::Open { .. })));
}

#[test]
fn awkward_file_names() {
    require_tools!();
    // A colon would make FFmpeg look for a protocol named "clip" if the path were relative; we always pass
    // `file:` plus the absolute path.
    let source = gif_clip();
    let colon = fixture_dir().join("clip:1 (copy).gif");
    std::fs::copy(&source, &colon).unwrap();
    assert_eq!(probe(&colon).unwrap().kind, MediaKind::AnimatedImage);

    // A relative path works too (tests run in the crate folder).
    let cwd = std::env::current_dir().unwrap();
    if let Ok(relative) = colon.strip_prefix(&cwd) {
        assert_eq!(probe(relative).unwrap().kind, MediaKind::AnimatedImage);
    }

    // A name that isn't UTF-8 gives an error instead of a panic inside ffmpeg-next.
    use std::os::unix::ffi::OsStrExt;
    let bad = fixture_dir().join(std::ffi::OsStr::from_bytes(b"bad-\xff-name.gif"));
    std::fs::copy(&source, &bad).unwrap();
    assert!(matches!(probe(&bad), Err(MediaError::NonUtf8Path { .. })));
}

// ---------------------------------------------------------------------------------------------------------
// Video decoder (M2)
//
// The reference is ffmpeg itself: `ffprobe -show_frames` lists every frame's PTS, and the `ffmpeg` CLI
// writes every frame's pixels upright (its own autorotate) in NV12 or RGBA. A seek to time t must return
// the frame with the largest PTS <= t from that list, with exactly ffmpeg's bytes. That checks the frame
// choice, the rotation and mirroring, and the format conversion at once.
// ---------------------------------------------------------------------------------------------------------

use cts_media::video::{
    DecodePath, SoftwareReason, vaapi_available, vaapi_disabled_by_environment,
};
use cts_media::{DecodedFrame, FrameFormat, VideoDecoder, VideoOptions};

/// Like [`run`], for programs that write binary data.
fn run_bytes<S: AsRef<OsStr> + Debug>(program: &str, args: &[S]) -> Vec<u8> {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|err| panic!("cannot run {program}: {err}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// Every frame of a file as ffmpeg shows it.
struct ExpectedFrames {
    /// PTS of every frame in the stream's time base, in ffprobe's order.
    pts: Vec<i64>,
    /// The same, converted with the shared conversion.
    times: Vec<Time>,
    rounding: Time,
    /// Every frame's upright pixels, one frame after the other.
    pixels: Vec<u8>,
    /// Bytes per frame in `pixels`.
    frame_size: usize,
}

impl ExpectedFrames {
    fn pixels_of(&self, position: usize) -> &[u8] {
        &self.pixels[position * self.frame_size..(position + 1) * self.frame_size]
    }

    /// The frame showing at `t`: largest PTS <= t, give or take the rounding of the PTS (the last of equal ones);
    /// the first frame before it.
    fn position_at(&self, t: Time) -> usize {
        self.times
            .partition_point(|&time| time <= t.checked_add(self.rounding).unwrap())
            .saturating_sub(1)
    }
}

/// One unit of the time base, at most 1 ms.
fn rounding(time_base: Rational) -> Time {
    let unit = pts_to_time(1, time_base).unwrap();
    unit.min(seconds(1, 1000))
}

/// ffmpeg's frames of `path`, upright, in `pixel_format` (`nv12` or `rgba`), unscaled.
fn expected_frames(path: &Path, pixel_format: &str) -> ExpectedFrames {
    let info = probe(path).unwrap();
    let time_base = info.video.unwrap().time_base;
    let pts = ffprobe_frame_pts(path);
    let times: Vec<Time> = pts
        .iter()
        .map(|&pts| {
            pts_to_time(pts, time_base)
                .unwrap()
                .checked_sub(info.file_start)
                .unwrap()
        })
        .collect();
    assert!(
        times.is_sorted(),
        "{}: ffprobe's frames are not in time order",
        path.display()
    );
    // Same scaler flags as the decoder, so conversions that do resample (4:4:4 -> 4:2:0) match too.
    let template = format!(
        "-v error -i INPUT -map 0:v:0 -fps_mode passthrough \
         -vf scale=flags=bilinear,format={pixel_format} -f rawvideo -"
    );
    let pixels = run_bytes("ffmpeg", &command_line(&template, Some(path)));
    assert_eq!(
        pixels.len() % pts.len(),
        0,
        "{}: ffmpeg's frame count differs from ffprobe's ({} frames, {} bytes)",
        path.display(),
        pts.len(),
        pixels.len()
    );
    let frame_size = pixels.len() / pts.len();
    ExpectedFrames {
        pts,
        times,
        rounding: rounding(time_base),
        pixels,
        frame_size,
    }
}

/// Small deterministic random numbers (SplitMix64), so every run seeks to the same times.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// 20 random times from a little before the first frame to a little after the last, in random order,
/// plus the edges: the first and last frame, every keyframe, and one tick before every keyframe.
fn seek_targets(expected: &ExpectedFrames, index: &FrameIndex, seed: u64) -> Vec<Time> {
    let first = expected.times[0];
    let last = *expected.times.last().unwrap();
    let margin = Time::TICKS_PER_SECOND / 5;
    let start = first.ticks() - margin;
    let span = (last.ticks() + margin - start) as u64;
    let mut rng = Rng(seed);
    let mut targets: Vec<Time> = (0..20)
        .map(|_| Time::from_ticks(start + (rng.next() % span) as i64))
        .collect();
    targets.push(first);
    targets.push(last);
    for key in index.keyframes().iter().filter(|key| !key.hidden) {
        targets.push(key.time);
        targets.push(Time::from_ticks(key.time.ticks() - 1));
    }
    targets
}

fn assert_frame_is(frame: &DecodedFrame, expected: &ExpectedFrames, position: usize, what: &str) {
    assert_eq!(
        frame.pts, expected.pts[position],
        "{what}: wrong frame (expected frame #{position})"
    );
    assert_eq!(frame.time, expected.times[position], "{what}: time");
    assert_eq!(frame.data.len(), expected.frame_size, "{what}: size");
    assert!(
        frame.data == expected.pixels_of(position),
        "{what}: pixels differ from ffmpeg's frame #{position} (pts {})",
        frame.pts
    );
    let plane_bytes: usize = frame
        .planes
        .iter()
        .map(|plane| plane.stride * plane.rows)
        .sum();
    assert_eq!(
        plane_bytes,
        frame.data.len(),
        "{what}: planes cover the data"
    );
}

/// Seeks to the targets of [`seek_targets`] and checks every frame against ffmpeg. Returns the decoder for
/// further checks.
fn check_seeks(path: &Path, options: VideoOptions, pixel_format: &str) -> VideoDecoder {
    let expected = expected_frames(path, pixel_format);
    let mut decoder = VideoDecoder::open(path, options).unwrap();
    let targets = seek_targets(&expected, decoder.index(), 0x5EED);
    for t in targets {
        let what = format!("{} at {} s", path.display(), t.to_seconds_string());
        let frame = decoder
            .seek_to(t)
            .unwrap_or_else(|err| panic!("{what}: {err}"));
        assert_frame_is(&frame, &expected, expected.position_at(t), &what);
    }
    decoder
}

/// Decodes the whole file with `next_frame` and checks every frame; then checks that `next_frame`
/// continues correctly after a seek.
fn check_sequential(path: &Path, options: VideoOptions, pixel_format: &str) {
    let expected = expected_frames(path, pixel_format);
    let mut decoder = VideoDecoder::open(path, options).unwrap();
    for position in 0..expected.pts.len() {
        let what = format!("{} frame #{position} in sequence", path.display());
        let frame = decoder
            .next_frame()
            .unwrap()
            .unwrap_or_else(|| panic!("{what}: missing"));
        assert_frame_is(&frame, &expected, position, &what);
    }
    assert_eq!(
        decoder.next_frame().unwrap(),
        None,
        "{}: end",
        path.display()
    );

    let middle = expected.pts.len() / 2;
    decoder.seek_to(expected.times[middle]).unwrap();
    for position in middle + 1..(middle + 4).min(expected.pts.len()) {
        let what = format!("{} frame #{position} after a seek", path.display());
        let frame = decoder.next_frame().unwrap().unwrap();
        assert_frame_is(&frame, &expected, position, &what);
    }
}

const SOFTWARE: VideoOptions = VideoOptions {
    hardware: false,
    max_size: VideoOptions::FULL_SIZE,
};

const HARDWARE: VideoOptions = VideoOptions {
    hardware: true,
    max_size: VideoOptions::FULL_SIZE,
};

/// True (with a message) if hardware tests can't run here.
fn skip_without_vaapi() -> bool {
    if vaapi_disabled_by_environment() {
        eprintln!("SKIPPED: hardware decoding is disabled by the environment");
        return true;
    }
    if !vaapi_available() {
        eprintln!("SKIPPED: no VAAPI device on this machine");
        return true;
    }
    false
}

/// The CFR clip (with B-frames) with a display matrix, made by stream copy: `-display_rotation 90` is the
/// owner's phone (shown turned 270° clockwise).
fn rotated_clip(name: &str, display_options: &str) -> PathBuf {
    let source = cfr_clip();
    let args = format!("{display_options} -i INPUT -c copy -an");
    fixture_from(name, &args, Some(&source))
}

/// 2 s of 8-bit HEVC with B-frames and open GOPs, like spike S2's phone-style clip.
fn hevc_clip() -> PathBuf {
    fixture(
        "hevc-open-gop.mp4",
        "-f lavfi -i testsrc2=s=320x192:r=30:d=2 \
         -c:v libx265 -x265-params keyint=20:open-gop=1:bframes=4:log-level=error \
         -pix_fmt yuv420p -tag:v hvc1",
    )
}

/// H.264 4:4:4 (High 4:4:4 Predictive): FFmpeg's decoder supports VAAPI, but GPUs don't decode this
/// profile, so FFmpeg falls back to software by itself.
fn h264_444_clip() -> PathBuf {
    fixture(
        "h264-444.mp4",
        "-f lavfi -i testsrc2=s=160x96:r=30:d=1 -c:v libx264 -g 10 -pix_fmt yuv444p",
    )
}

#[test]
fn video_seeks_land_on_ffmpegs_frame_in_software() {
    require_tools!();
    let clips = [
        cfr_clip(),
        vfr_clip(),
        edit_list_clip(),
        rotated_clip("rot-phone.mp4", "-display_rotation 90"),
        rotated_clip("rot-270.mp4", "-display_rotation 270"),
        rotated_clip("rot-mirror.mp4", "-display_rotation 90 -display_hflip"),
        rotated_clip("rot-hflip.mp4", "-display_hflip"),
        hevc_clip(),
    ];
    for path in clips {
        let decoder = check_seeks(&path, SOFTWARE, "nv12");
        assert_eq!(
            decoder.decode_path(),
            &DecodePath::Software(SoftwareReason::NotRequested)
        );
    }
}

#[test]
fn video_seeks_handle_duplicate_timestamps() {
    require_tools!();
    // Frames 4 and 5 share 160 ms; the later one in decode order is the frame shown (ADR 0002).
    let path = duplicate_timestamp_clip();
    let expected = expected_frames(&path, "nv12");
    assert_eq!((expected.pts[4], expected.pts[5]), (160, 160));
    assert!(expected.pixels_of(4) != expected.pixels_of(5));
    let mut decoder = VideoDecoder::open(&path, SOFTWARE).unwrap();
    for t in [seconds(160, 1000), seconds(199, 1000)] {
        let frame = decoder.seek_to(t).unwrap();
        assert_frame_is(&frame, &expected, 5, "duplicate timestamp");
    }
    // Continuing forward from frame 3 must also skip the first copy.
    decoder.seek_to(seconds(120, 1000)).unwrap();
    let frame = decoder.seek_to(seconds(170, 1000)).unwrap();
    assert_frame_is(&frame, &expected, 5, "duplicate timestamp, forward");
    check_seeks(&path, SOFTWARE, "nv12");
}

#[test]
fn video_seeks_in_pictures_and_animations() {
    require_tools!();
    for path in [gif_clip(), webp_clip(), apng_clip(), still("still.png", "")] {
        let decoder = check_seeks(&path, HARDWARE, "rgba");
        // Picture codecs have no VAAPI support; small files are kept in memory, so one decode pass.
        let reason = if vaapi_disabled_by_environment() {
            SoftwareReason::DisabledByEnvironment
        } else {
            SoftwareReason::CodecNotSupported
        };
        assert_eq!(
            decoder.decode_path(),
            &DecodePath::Software(reason),
            "{}",
            path.display()
        );
        assert!(decoder.stats().frames_decoded <= decoder.index().len() as u64 + 1);
    }
}

#[test]
fn video_seeks_in_animations_without_keeping_them_in_memory() {
    require_tools!();
    // Decoded on demand like video. The animated WebP demuxer can't seek, so this reopens the file.
    for path in [webp_clip(), gif_clip()] {
        let expected = expected_frames(&path, "rgba");
        let mut decoder = VideoDecoder::open(&path, SOFTWARE).unwrap();
        decoder.set_animation_memory_limit(0);
        for t in seek_targets(&expected, decoder.index(), 7) {
            let what = format!("{} at {} s", path.display(), t.to_seconds_string());
            let frame = decoder.seek_to(t).unwrap();
            assert_frame_is(&frame, &expected, expected.position_at(t), &what);
        }
        eprintln!("{}: {:?}", path.display(), decoder.stats());
    }
}

#[test]
fn video_next_frame_matches_ffmpeg() {
    require_tools!();
    check_sequential(&vfr_clip(), SOFTWARE, "nv12");
    check_sequential(&edit_list_clip(), SOFTWARE, "nv12");
    check_sequential(
        &rotated_clip("rot-mirror.mp4", "-display_rotation 90 -display_hflip"),
        SOFTWARE,
        "nv12",
    );
    check_sequential(&webp_clip(), SOFTWARE, "rgba");
}

#[test]
fn video_frames_are_scaled_to_fit() {
    require_tools!();
    // 160x96 stored; the phone-style clip is shown 96x160.
    let cases = [
        (cfr_clip(), (64, 64), (64, 38)),
        (
            rotated_clip("rot-phone.mp4", "-display_rotation 90"),
            (64, 64),
            (38, 64),
        ),
        (cfr_clip(), (1000, 1000), (160, 96)),
        (gif_clip(), (48, 48), (48, 32)),
    ];
    for (path, max_size, size) in cases {
        let options = VideoOptions {
            hardware: false,
            max_size,
        };
        let mut decoder = VideoDecoder::open(&path, options).unwrap();
        let frame = decoder.seek_to(seconds(1, 2)).unwrap();
        assert_eq!((frame.width, frame.height), size, "{}", path.display());
        let expected_index = decoder.index().frame_at(seconds(1, 2)).unwrap();
        assert_eq!(frame.pts, decoder.index().frames()[expected_index].pts);
        let bytes_per_pixel_times_2 = match frame.format {
            FrameFormat::Nv12 => 3,
            FrameFormat::Rgba => 8,
        };
        assert_eq!(
            frame.data.len(),
            size.0 as usize * size.1 as usize * bytes_per_pixel_times_2 / 2
        );
    }
}

#[test]
fn video_frames_carry_colour_and_layout() {
    require_tools!();
    let mut decoder = VideoDecoder::open(&cfr_clip(), SOFTWARE).unwrap();
    let frame = decoder.seek_to(Time::ZERO).unwrap();
    assert_eq!(frame.format, FrameFormat::Nv12);
    assert_eq!(frame.planes.len(), 2);
    assert_eq!((frame.planes[0].stride, frame.planes[0].rows), (160, 96));
    assert_eq!(frame.planes[1].offset, 160 * 96);
    assert_eq!((frame.planes[1].stride, frame.planes[1].rows), (160, 48));
    assert_eq!(frame.plane(1).len(), 160 * 48);
    // testsrc is not tagged; SD defaults are BT.601 matrix, limited range, BT.709 transfer.
    assert_eq!(frame.colour.matrix.code, 6);
    assert_eq!(frame.colour.range, cts_media::probe::ColourRange::Limited);
    assert_eq!(frame.colour.transfer.code, 1);

    let mut decoder = VideoDecoder::open(&gif_clip(), SOFTWARE).unwrap();
    let frame = decoder.seek_to(Time::ZERO).unwrap();
    assert_eq!(frame.format, FrameFormat::Rgba);
    assert_eq!(frame.planes.len(), 1);
    assert_eq!(frame.planes[0].stride, 96 * 4);
    assert_eq!(frame.colour.transfer.code, 13); // sRGB
    assert_eq!(frame.colour.matrix.code, 0); // RGB
}

#[test]
fn video_decoder_errors() {
    require_tools!();
    let audio = fixture(
        "audio.m4a",
        "-f lavfi -i sine=sample_rate=44100:duration=1 -ac 2 -c:a aac",
    );
    assert!(matches!(
        VideoDecoder::open(&audio, SOFTWARE),
        Err(MediaError::NoVideoStream { .. })
    ));
    let missing = fixture_dir().join("no-such-video.mp4");
    assert!(matches!(
        VideoDecoder::open(&missing, SOFTWARE),
        Err(MediaError::Io { .. })
    ));
    // A frame index can be reused, but not one of another file.
    let index = std::sync::Arc::new(FrameIndex::build(&cfr_clip(), 0).unwrap());
    let mut decoder = VideoDecoder::open_with_index(&cfr_clip(), index.clone(), SOFTWARE).unwrap();
    assert_eq!(decoder.seek_to(seconds(1, 1)).unwrap().time, seconds(1, 1));
    assert!(matches!(
        VideoDecoder::open_with_index(&gif_clip(), index, SOFTWARE).map(|_| ()),
        Err(MediaError::VideoDecode { .. })
    ));
}

#[test]
fn video_decoder_can_move_to_another_thread() {
    fn assert_send<T: Send>() {}
    assert_send::<VideoDecoder>();
    assert_send::<DecodedFrame>();
}

// --- Hardware (VAAPI) and the software fallback --------------------------------------------------------

#[test]
fn video_hardware_seeks_match_ffmpeg() {
    require_tools!();
    if skip_without_vaapi() {
        return;
    }
    // VAAPI output is bit-identical to software decoding (spike S2), so the same reference works.
    for path in [cfr_clip(), vfr_clip(), edit_list_clip(), hevc_clip()] {
        let decoder = check_seeks(&path, HARDWARE, "nv12");
        assert!(
            decoder.uses_hardware(),
            "{}: {:?}",
            path.display(),
            decoder.decode_path()
        );
    }
    check_sequential(
        &rotated_clip("rot-phone.mp4", "-display_rotation 90"),
        HARDWARE,
        "nv12",
    );
    let mut decoder = VideoDecoder::open(&cfr_clip(), HARDWARE).unwrap();
    assert!(decoder.seek_to(seconds(1, 1)).unwrap().was_hw);
}

#[test]
fn a_cancel_does_not_end_hardware_decoding() {
    require_tools!();
    if skip_without_vaapi() {
        return;
    }
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut decoder = VideoDecoder::open(&cfr_clip(), HARDWARE).unwrap();
    decoder.set_cancel(cancel.clone());
    assert!(decoder.seek_to(seconds(1, 2)).unwrap().was_hw);

    cancel.store(true, Ordering::Relaxed);
    assert!(matches!(decoder.next_frame(), Err(MediaError::Cancelled)));
    assert!(matches!(
        decoder.seek_to(seconds(1, 1)),
        Err(MediaError::Cancelled)
    ));
    assert!(decoder.uses_hardware(), "{:?}", decoder.decode_path());

    cancel.store(false, Ordering::Relaxed);
    let frame = decoder.seek_to(seconds(1, 1)).unwrap();
    assert!(frame.was_hw);
    assert_eq!(frame.time, seconds(1, 1));
    assert!(decoder.next_frame().unwrap().unwrap().was_hw);
    assert_eq!(decoder.stats().reopens, 0);
}

/// Matroska rounds timestamps to milliseconds, half of them up: still, each time on the frame grid gives its own
/// frame. With AVI (one unit per frame) and MP4 for comparison.
#[test]
fn every_frame_of_the_grid_shows_once() {
    require_tools!();
    for (name, rate) in [
        ("grid-30.mkv", (30, 1)),
        ("grid-60.mkv", (60, 1)),
        ("grid-2997.mkv", (30_000, 1001)),
        ("grid-5994.mkv", (60_000, 1001)),
        ("grid-2397.mkv", (24_000, 1001)),
        ("grid-30-mjpeg.avi", (30, 1)),
        ("grid-2997.mp4", (30_000, 1001)),
    ] {
        let (num, den) = rate;
        // FFmpeg gives no timestamps for H.264 in AVI.
        let codec = if name.ends_with("avi") {
            "mjpeg -pix_fmt yuvj420p"
        } else {
            "libx264 -bf 2 -pix_fmt yuv420p"
        };
        let path = fixture(
            name,
            &format!(
                "-f lavfi -i testsrc2=s=160x96:r={num}/{den} -frames:v 180 -g 40 -c:v {codec}"
            ),
        );
        let rate = cts_core::time::FrameRate::from_fraction(num, den).unwrap();
        let times: Vec<Time> = (0..180)
            .map(|n| Time::from_frame(n, rate).unwrap())
            .collect();
        let mut modes = vec![SOFTWARE];
        if !skip_without_vaapi() {
            modes.push(HARDWARE);
        }
        for options in modes {
            let mut decoder = VideoDecoder::open(&path, options).unwrap();
            let pts: Vec<i64> = decoder.index().frames().iter().map(|f| f.pts).collect();
            assert_eq!(pts.len(), 180, "{name}");
            // Forward, then jumping around (77 and 180 have no common factor).
            for n in (0..180).chain((0..180).map(|n| n * 77 % 180)) {
                let frame = decoder.seek_to(times[n]).unwrap();
                assert_eq!(frame.pts, pts[n], "{name}: seek to frame {n}");
                if codec.starts_with("libx264") {
                    assert_eq!(frame.was_hw, options.hardware, "{name}");
                }
                // Up to the end of the frame's time it is still the same one.
                if let Some(next) = times.get(n + 1) {
                    let late = next.checked_sub(seconds(17, 10_000)).unwrap();
                    assert_eq!(decoder.index().frame_at(late), Some(n), "{name}");
                }
            }
            decoder.seek_to(times[0]).unwrap();
            for (n, &expected) in pts.iter().enumerate().skip(1) {
                let frame = decoder.next_frame().unwrap().unwrap();
                assert_eq!(frame.pts, expected, "{name}: frame {n} in sequence");
            }
            decoder.seek_to(times[0]).unwrap();
            for n in (7..180).step_by(7) {
                // Skipping may go a few frames too far, never back.
                assert!(
                    decoder.skip_to(times[n]).unwrap().pts >= pts[n],
                    "{name}: skip to {n}"
                );
            }
        }
    }
}

/// Timestamps that were rounded twice: a file cut without re-encoding, and one that starts at 16/30 s.
#[test]
fn twice_rounded_timestamps_show_every_frame_once() {
    require_tools!();
    let base = fixture(
        "twice-base.mkv",
        "-f lavfi -i testsrc2=s=160x96:r=30 -frames:v 150 -c:v libx264 -bf 2 -g 16 -pix_fmt yuv420p",
    );
    let cut = fixture_from("twice-cut.mkv", "-ss 1.07 -i INPUT -c copy", Some(&base));
    let late = fixture(
        "twice-late.mkv",
        "-f lavfi -i testsrc2=s=160x96:r=30 -frames:v 150 -vf setpts=PTS+16/30/TB -c:v libx264 -bf 2 \
         -pix_fmt yuv420p",
    );
    let rate = cts_core::time::FrameRate::from_integer(30).unwrap();
    for path in [cut, late] {
        let mut decoder = VideoDecoder::open(&path, SOFTWARE).unwrap();
        let pts: Vec<i64> = decoder.index().frames().iter().map(|f| f.pts).collect();
        assert!(pts.len() > 100);
        // The files must really need more than half a millisecond, or this tests nothing.
        let needs_more = |n: usize| (pts[n] - pts[0]) * 3 - n as i64 * 100 > 1;
        assert!((0..pts.len()).any(needs_more), "{}", path.display());
        for (n, &expected) in pts.iter().enumerate() {
            let frame = decoder
                .seek_to(Time::from_frame(n as i64, rate).unwrap())
                .unwrap();
            assert_eq!(frame.pts, expected, "{}: frame {n}", path.display());
        }
    }
}

/// AVI stores no timestamps for frames that are out of order. Such a file must not open with holes.
#[test]
fn video_without_timestamps_is_refused() {
    require_tools!();
    let source = "-f lavfi -i testsrc2=s=160x96:r=30:d=2 -g 10";
    for (name, codec) in [("b.avi", "mpeg4 -bf 2"), ("h264.avi", "libx264")] {
        let path = fixture(name, &format!("{source} -c:v {codec}"));
        let error = FrameIndex::build(&path, 0).unwrap_err();
        assert!(
            matches!(error, MediaError::NoTimestamps { .. }),
            "{name}: {error}"
        );
    }
    for (name, codec) in [
        ("plain.avi", "mpeg4 -bf 0"),
        (
            "mpeg2.mpg",
            "mpeg2video -bf 2 -b:v 4M -minrate 4M -maxrate 4M -bufsize 2M",
        ),
        ("mpeg2.ts", "mpeg2video -bf 2"),
        ("mpeg4.mkv", "mpeg4 -bf 2"),
        ("theora.ogv", "libtheora"),
    ] {
        let path = fixture(name, &format!("{source} -c:v {codec}"));
        assert_eq!(FrameIndex::build(&path, 0).unwrap().len(), 60, "{name}");
    }
}

/// The range label says what the pixels are: white is 235 in limited range.
#[test]
fn white_grey_pictures_are_labelled_with_their_real_range() {
    require_tools!();
    use cts_media::probe::ColourRange::{Full, Limited};
    for (format, extension, expected) in [
        ("gray", "png", (235, Limited)),
        ("gray16be", "png", (235, Limited)),
        ("gray10le", "mkv", (235, Limited)),
        // Already limited in the file: 235 must not be squeezed again.
        ("gray-limited", "mkv", (235, Limited)),
        ("monob", "png", (255, Full)),
    ] {
        let pixels = match format {
            "gray-limited" => "-vf format=yuv420p,extractplanes=y -color_range tv".to_owned(),
            _ => format!("-pix_fmt {format}"),
        };
        let args = format!("-f lavfi -i color=c=white:s=64x64 -frames:v 1 {pixels}");
        let codec = if extension == "mkv" { "-c:v ffv1" } else { "" };
        let name = format!("white-{format}.{extension}");
        let path = fixture(&name, &format!("{args} {codec}"));
        let mut decoder = VideoDecoder::open(&path, SOFTWARE).unwrap();
        let frame = decoder.seek_to(Time::ZERO).unwrap();
        assert_eq!(frame.format, FrameFormat::Nv12, "{name}");
        // 16-bit white comes out one step higher (swscale's rounding).
        let (white, range) = (frame.data[0], frame.colour.range);
        assert!(white.abs_diff(expected.0) <= 1, "{name}: white is {white}");
        assert_eq!(range, expected.1, "{name}");
    }
}

#[test]
fn video_falls_back_to_software_when_the_gpu_refuses_the_stream() {
    require_tools!();
    if skip_without_vaapi() {
        return;
    }
    let path = h264_444_clip();
    // ffmpeg's own 4:4:4 -> 4:2:0 conversion differs slightly from ours, so only the frame choice is
    // compared with ffprobe; the pixels must equal a pure software decoder's.
    let expected = expected_frames(&path, "nv12");
    let mut decoder = VideoDecoder::open(&path, HARDWARE).unwrap();
    // Before decoding, VAAPI is attached: h264 supports it.
    assert_eq!(decoder.decode_path(), &DecodePath::Hardware);
    let mut reference = VideoDecoder::open(&path, SOFTWARE).unwrap();
    for t in [seconds(1, 2), seconds(1, 10), seconds(9, 10), seconds(1, 3)] {
        let frame = decoder.seek_to(t).unwrap();
        assert!(!frame.was_hw);
        assert_eq!(frame.pts, expected.pts[expected.position_at(t)]);
        assert_eq!(frame, reference.seek_to(t).unwrap());
    }
    assert_eq!(
        decoder.decode_path(),
        &DecodePath::Software(SoftwareReason::GpuRefusedStream)
    );
    // The decoder was rebuilt in software at the second seek (with frame threads).
    assert!(decoder.stats().reopens >= 1);
}

/// Runs only as a child process of [`video_hardware_can_be_disabled_by_environment`], which sets the
/// variables; on its own it does nothing.
#[test]
fn video_environment_child() {
    if std::env::var_os("CTS_MEDIA_TEST_CHILD").is_none() {
        return;
    }
    assert!(vaapi_disabled_by_environment());
    let path = cfr_clip();
    let expected = expected_frames(&path, "nv12");
    let mut decoder = VideoDecoder::open(&path, HARDWARE).unwrap();
    assert_eq!(
        decoder.decode_path(),
        &DecodePath::Software(SoftwareReason::DisabledByEnvironment)
    );
    let t = seconds(7, 10);
    let frame = decoder.seek_to(t).unwrap();
    assert!(!frame.was_hw);
    assert_frame_is(
        &frame,
        &expected,
        expected.position_at(t),
        "disabled by environment",
    );
    println!("CHILD-CHECKED");
}

#[test]
fn video_hardware_can_be_disabled_by_environment() {
    require_tools!();
    // Changing the environment of this process would affect tests running in parallel, so run the check
    // in a child process: this same test program, only the child test, with the variable set.
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "video_environment_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(cts_media::video::DISABLE_VAAPI_VARIABLE, "1")
        .env("CTS_MEDIA_TEST_CHILD", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("CHILD-CHECKED"),
        "child failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// --- Deferred check against real clips -----------------------------------------------------------------

/// ffmpeg's upright NV12 pixels of only the frames at `positions` (in ffprobe's order), read from one
/// streamed decode, so full-HD clips don't need gigabytes of memory.
fn ffmpeg_frames_at(
    path: &Path,
    frame_size: usize,
    positions: &std::collections::BTreeSet<usize>,
) -> (std::collections::BTreeMap<usize, Vec<u8>>, usize) {
    use std::io::Read as _;
    let template = "-v error -i INPUT -map 0:v:0 -fps_mode passthrough \
                    -vf scale=flags=bilinear,format=nv12 -f rawvideo -";
    let mut child = Command::new("ffmpeg")
        .args(command_line(template, Some(path)))
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut frames = std::collections::BTreeMap::new();
    let mut buffer = vec![0u8; frame_size];
    let mut count = 0;
    while stdout.read_exact(&mut buffer).is_ok() {
        if positions.contains(&count) {
            frames.insert(count, buffer.clone());
        }
        count += 1;
    }
    assert!(child.wait().unwrap().success(), "ffmpeg failed");
    (frames, count)
}

/// The M2 done criterion on a real clip (the owner's samples are not generated, so this is opt-in):
/// 20 random seeks plus edges return ffmpeg's frame, in software and, if available, with VAAPI. Video with
/// 4:2:0 colour only (it compares NV12 bytes).
///
/// ```sh
/// CTS_SAMPLE=~/Videos/cts-samples/clip.mp4 \
///   cargo test --release -p cts-media --test media video_real_clip -- --ignored --nocapture
/// ```
#[test]
#[ignore = "needs CTS_SAMPLE=<video file>"]
fn video_real_clip() {
    require_tools!();
    let Some(path) = std::env::var_os("CTS_SAMPLE").map(PathBuf::from) else {
        eprintln!("SKIPPED: set CTS_SAMPLE to a video file");
        return;
    };
    let info = probe(&path).unwrap();
    let video = info.video.expect("a video stream");
    let (width, height) = video.display_size();
    let frame_size = width as usize * height as usize * 3 / 2;
    let pts = ffprobe_frame_pts(&path);
    let times: Vec<Time> = pts
        .iter()
        .map(|&pts| {
            pts_to_time(pts, video.time_base)
                .unwrap()
                .checked_sub(info.file_start)
                .unwrap()
        })
        .collect();
    let index = FrameIndex::build(&path, video.stream_index).unwrap();
    assert_eq!(
        index
            .frames()
            .iter()
            .map(|frame| frame.pts)
            .collect::<Vec<_>>(),
        pts,
        "frame index differs from ffprobe"
    );

    // 20 random times, the first and last frame, and the first 3 keyframes (and 1 tick before each).
    let (first, last) = (times[0].ticks(), times.last().unwrap().ticks());
    let mut rng = Rng(0xC0FFEE);
    let mut targets: Vec<Time> = (0..20)
        .map(|_| Time::from_ticks(first + (rng.next() % (last - first + 1) as u64) as i64))
        .collect();
    targets.extend([times[0], *times.last().unwrap()]);
    for key in index
        .keyframes()
        .iter()
        .filter(|key| !key.hidden)
        .skip(1)
        .take(3)
    {
        targets.extend([key.time, Time::from_ticks(key.time.ticks() - 1)]);
    }
    let position_at = |t: Time| {
        let latest = t.checked_add(rounding(video.time_base)).unwrap();
        times
            .partition_point(|&time| time <= latest)
            .saturating_sub(1)
    };
    let positions = targets.iter().map(|&t| position_at(t)).collect();
    let (reference, count) = ffmpeg_frames_at(&path, frame_size, &positions);
    assert_eq!(
        count,
        pts.len(),
        "ffmpeg's frame count differs from ffprobe's"
    );

    let mut runs = vec![SOFTWARE];
    if !skip_without_vaapi() {
        runs.push(HARDWARE);
    }
    for options in runs {
        let mut decoder = VideoDecoder::open(&path, options).unwrap();
        let started = Instant::now();
        let mut from_gpu = 0;
        for &t in &targets {
            let position = position_at(t);
            let frame = decoder.seek_to(t).unwrap();
            assert_eq!(
                frame.pts,
                pts[position],
                "wrong frame at {}",
                t.to_seconds_string()
            );
            assert!(
                frame.data == reference[&position],
                "pixels differ at {} (frame #{position})",
                t.to_seconds_string()
            );
            from_gpu += usize::from(frame.was_hw);
        }
        eprintln!(
            "{}: {} seeks exact, {from_gpu} from the GPU, {:?} per seek, {:?}, {:?}",
            path.display(),
            targets.len(),
            started.elapsed() / targets.len() as u32,
            decoder.decode_path(),
            decoder.stats()
        );
    }
}

// --- Failure states ------------------------------------------------------------------------------------

/// A copy of `source` with zero bytes appended up to `size` bytes (the MP4 reader ignores them).
fn padded_copy(source: &Path, name: &str, size: u64) -> PathBuf {
    let mut bytes = std::fs::read(source).unwrap();
    bytes.resize(usize::try_from(size).unwrap(), 0);
    let path = fixture_dir().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn video_next_frame_after_a_failed_seek_is_an_error() {
    require_tools!();
    // A stale frame index: built for another clip of the same size (both padded to equal length), so the
    // size check passes, but its timestamps don't exist in this file and seeks fail.
    let (other, this) = (cfr_clip(), vfr_clip());
    let size = std::fs::metadata(&other)
        .unwrap()
        .len()
        .max(std::fs::metadata(&this).unwrap().len())
        + 16;
    let other = padded_copy(&other, "padded-cfr.mp4", size);
    let this = padded_copy(&this, "padded-vfr.mp4", size);
    // The padded file itself is fine.
    let mut own = VideoDecoder::open(&this, SOFTWARE).unwrap();
    assert!(own.seek_to(seconds(1, 1)).is_ok());

    let stale = std::sync::Arc::new(FrameIndex::build(&other, 0).unwrap());
    let mut decoder = VideoDecoder::open_with_index(&this, stale, SOFTWARE).unwrap();
    // The stale index wants the frame with PTS 15360 (1 s in 1/15360), which this file doesn't have.
    assert!(matches!(
        decoder.seek_to(seconds(1, 1)),
        Err(MediaError::VideoDecode { .. })
    ));
    // The decoder stands somewhere unknown now: no guessing which frame comes next.
    for _ in 0..2 {
        assert!(matches!(
            decoder.next_frame(),
            Err(MediaError::VideoDecode { .. })
        ));
    }
    // A seek that works (both files have a frame with PTS 0) makes `next_frame` usable again.
    assert_eq!(decoder.seek_to(Time::ZERO).unwrap().pts, 0);
    assert!(decoder.next_frame().is_ok());
}
