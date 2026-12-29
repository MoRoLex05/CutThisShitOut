//! Exports of generated clips, checked with `ffprobe` and `ffmpeg` (plan tasks X1 to X4).
//!
//! The longer ones: `cargo test --release -p cts-engine --test export -- --ignored --nocapture --test-threads 1`

#[path = "../../cts-media/tests/support/gen_fixtures.rs"]
mod gen_fixtures;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use async_channel::Receiver;
use cts_core::id::{ClipId, MediaId, SequenceId, TrackId};
use cts_core::model::{
    Clip, ClipContent, Color, Fades, Fingerprint, Look, MediaKind, MediaSource, Mix, Probe,
    Project, QuickHash, RelPath, Sequence, SequenceSettings, Speed, Timing, Track,
};
use cts_core::time::{FrameRate, Time};
use cts_engine::export::{
    ExportOptions, ExportRefusal, ExportRequest, Preset, export_job, export_job_with,
};
use cts_engine::jobs::{HeavyOutput, Job, JobEvent, JobEventKind, JobId, JobResult, JobRunner};
use cts_engine::render::{Decoders, render_frame};
use cts_engine::timeline::Timeline;

const PATIENCE: Duration = Duration::from_secs(120);

// ---------------------------------------------------------------------------------------------------------
// Timelines
// ---------------------------------------------------------------------------------------------------------

fn frame_time(n: i64) -> Time {
    Time::from_frame(n, FrameRate::from_integer(30).unwrap()).unwrap()
}

#[derive(Clone, Copy)]
enum On {
    Video,
    Audio,
}

/// Builds a timeline at 30 fps. All numbers are frames. Media ids count from 1.
struct Builder {
    project: Project,
    paths: HashMap<MediaId, PathBuf>,
}

impl Builder {
    fn new(width: u32, height: u32) -> Builder {
        let mut project = Project::new("test");
        let sequence = Sequence {
            id: SequenceId::from_u64(1),
            name: String::new(),
            settings: SequenceSettings {
                width,
                height,
                frame_rate: FrameRate::from_integer(30).unwrap(),
                sample_rate: 48_000,
                background: Color::default(),
            },
            video_tracks: vec![Track::new(TrackId::from_u64(1))],
            audio_tracks: vec![Track::new(TrackId::from_u64(2))],
            clips: BTreeMap::new(),
            transitions: BTreeMap::new(),
        };
        project.sequences.insert(sequence.id, sequence);
        Builder {
            project,
            paths: HashMap::new(),
        }
    }

    fn sequence(&mut self) -> &mut Sequence {
        self.project.sequences.values_mut().next().unwrap()
    }

    fn media(mut self, kind: MediaKind, path: &Path) -> Builder {
        let id = MediaId::from_u64(self.project.media.len() as u64 + 1);
        let source = MediaSource {
            id,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path: RelPath::new(format!("media/{id}")),
            imported_from: None,
            fingerprint: Fingerprint {
                size: 0,
                quick_hash: QuickHash::from_bytes([0; 32]),
            },
            kind,
            probe: Probe::default(),
        };
        self.project.media.insert(id, source);
        self.paths.insert(id, path.to_owned());
        self
    }

    fn clip(mut self, on: On, media: u64, start: i64, length: i64, source_in: i64) -> Builder {
        let media = MediaId::from_u64(media);
        let (track, content) = match on {
            On::Video => (
                1,
                ClipContent::Visual {
                    media,
                    look: Look::default(),
                },
            ),
            On::Audio => (
                2,
                ClipContent::Audio {
                    media,
                    stream: 0,
                    mix: Mix::default(),
                },
            ),
        };
        let sequence = self.sequence();
        let clip = Clip {
            id: ClipId::from_u64(sequence.clips.len() as u64 + 1),
            track: TrackId::from_u64(track),
            start: frame_time(start),
            duration: frame_time(length),
            link: None,
            content,
            timing: Timing::Play {
                source_in: frame_time(source_in),
                speed: Speed::default(),
                repeat: None,
            },
            fades: Fades::default(),
            effects: Vec::new(),
        };
        sequence.clips.insert(clip.id, clip);
        self
    }

    fn mute_all(mut self) -> Builder {
        for clip in self.sequence().clips.values_mut() {
            if let ClipContent::Audio { mix, .. } = &mut clip.content {
                mix.muted = true;
            }
        }
        self
    }

    fn build(self) -> Timeline {
        Timeline {
            project: Arc::new(self.project),
            revision: 1,
            media_paths: Arc::new(self.paths),
            cache_dir: None,
        }
    }
}

/// One clip with sound, whole.
fn whole(path: &Path, size: (u32, u32), frames: i64) -> Timeline {
    Builder::new(size.0, size.1)
        .media(MediaKind::Video, path)
        .clip(On::Video, 1, 0, frames, 0)
        .clip(On::Audio, 1, 0, frames, 0)
        .build()
}

fn picture_only(kind: MediaKind, path: &Path, size: (u32, u32), frames: i64) -> Timeline {
    Builder::new(size.0, size.1)
        .media(kind, path)
        .clip(On::Video, 1, 0, frames, 0)
        .build()
}

/// `cfr` cut into three pieces, out of order, with a gap: 20 + 10 (gap) + 15 + 12 = 57 frames.
fn cut_and_gapped() -> Timeline {
    Builder::new(320, 240)
        .media(MediaKind::Video, &gen_fixtures::cfr())
        .clip(On::Video, 1, 0, 20, 7)
        .clip(On::Video, 1, 30, 15, 27)
        .clip(On::Video, 1, 45, 12, 3)
        .clip(On::Audio, 1, 0, 20, 7)
        .build()
}

/// `ffmpeg` arguments in one text, separated by spaces.
fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

/// Noise is hard to compress, so size limits bite.
fn noise(name: &str, size: &str, seconds: u32) -> PathBuf {
    let args = format!(
        "-f lavfi -i color=c=gray:s={size}:r=30:d={seconds} \
         -f lavfi -i sine=f=440:r=48000:d={seconds} -vf noise=alls=60:allf=t \
         -c:v libx264 -preset ultrafast -crf 18 -pix_fmt yuv420p -c:a aac"
    );
    gen_fixtures::fixture(name, &words(&args))
}

// ---------------------------------------------------------------------------------------------------------
// Running exports
// ---------------------------------------------------------------------------------------------------------

/// An output folder that doesn't exist yet, inside one that is deleted at the end.
struct TestDir(PathBuf);

impl TestDir {
    fn new() -> TestDir {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("cts-export-test-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        TestDir(path)
    }

    fn out(&self) -> PathBuf {
        self.0.join("deep/out")
    }

    /// Everything in the output folder, sorted.
    fn files(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.out()) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A program that stands in for `ffmpeg`. Written by another process: if we held the file open for
    /// writing while another test starts a program, running the script could fail with "text file busy".
    fn script(&self, body: &str) -> PathBuf {
        let path = self.0.join("fake-ffmpeg");
        let write = r#"printf '#!/bin/sh\n%s\n' "$1" > "$2" && chmod +x "$2""#;
        let written = Command::new("sh")
            .args(["-c", write, "sh", body])
            .arg(&path)
            .status()
            .unwrap();
        assert!(written.success());
        path
    }

    /// Real ffmpeg, but every picture stream is also saved to the returned file.
    fn capturing(&self) -> (PathBuf, PathBuf) {
        let capture = self.0.join("capture");
        let script = self.script(&format!(
            r#"case " $* " in *" pipe:0 "*) tee '{}' | ffmpeg "$@";; *) exec ffmpeg "$@";; esac"#,
            capture.display()
        ));
        (script, capture)
    }

    fn request(&self, timeline: &Timeline, preset: Preset, fit_mb: Option<u32>) -> ExportRequest {
        ExportRequest {
            timeline: timeline.clone(),
            project_name: "Holiday".to_owned(),
            preset,
            fit_mb,
            out_dir: self.out(),
        }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn software() -> ExportOptions {
    ExportOptions {
        software_encoder: true,
        ..ExportOptions::default()
    }
}

fn with_program(ffmpeg: PathBuf) -> ExportOptions {
    ExportOptions {
        ffmpeg,
        ..ExportOptions::default()
    }
}

/// The events of one job up to its end, which is the last one.
fn events_of(events: &Receiver<JobEvent>, id: JobId) -> Vec<JobEventKind> {
    let deadline = Instant::now() + PATIENCE;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        match events.try_recv() {
            Ok(event) if event.id == id => {
                let last = matches!(event.kind, JobEventKind::Done(_) | JobEventKind::Failed(_));
                seen.push(event.kind);
                if last {
                    return seen;
                }
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    panic!("the export didn't end");
}

/// Runs one export: its result and its status texts.
fn export_all(
    request: ExportRequest,
    options: ExportOptions,
) -> (Result<HeavyOutput, String>, Vec<String>) {
    let (runner, events) = JobRunner::new().unwrap();
    let id = runner.submit(export_job_with(request, options).unwrap());
    let mut seen = events_of(&events, id);
    let result = match seen.pop() {
        Some(JobEventKind::Done(JobResult::Heavy(output))) => Ok(output),
        Some(JobEventKind::Failed(reason)) => Err(reason),
        other => panic!("{other:?}"),
    };
    let mut statuses = Vec::new();
    for event in seen {
        if let JobEventKind::Status(text) = event {
            statuses.push(text);
        }
    }
    (result, statuses)
}

fn export(request: ExportRequest, options: ExportOptions) -> (PathBuf, String) {
    let output = export_all(request, options).0.unwrap();
    (output.file.unwrap(), output.summary.unwrap())
}

// ---------------------------------------------------------------------------------------------------------
// Looking at the results
// ---------------------------------------------------------------------------------------------------------

/// `ffprobe -show_entries <what>` for one stream, as text.
fn ffprobe(path: &Path, stream: &str, what: &str) -> String {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", stream])
        .args(["-show_entries", what, "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", path.display());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn frame_count(path: &Path) -> i64 {
    ffprobe(path, "v:0", "stream=nb_read_frames")
        .parse()
        .unwrap()
}

fn size_of(path: &Path) -> (u32, u32) {
    let text = ffprobe(path, "v:0", "stream=width,height");
    let (width, height) = text.split_once(',').unwrap();
    (width.parse().unwrap(), height.parse().unwrap())
}

fn seconds(path: &Path) -> f64 {
    ffprobe(path, "v:0", "format=duration").parse().unwrap()
}

/// Decoded by the ffmpeg program: raw pictures or raw sound.
fn decoded(path: &Path, args: &str) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(words(args))
        .arg("-")
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(output.status.success());
    output.stdout
}

/// The mean brightness of every frame.
fn brightness(path: &Path) -> Vec<f64> {
    let (width, height) = size_of(path);
    let raw = decoded(
        path,
        "-map 0:v -fps_mode passthrough -pix_fmt gray -f rawvideo",
    );
    raw.chunks((width * height) as usize)
        .map(|frame| frame.iter().map(|v| f64::from(*v)).sum::<f64>() / frame.len() as f64)
        .collect()
}

// ---------------------------------------------------------------------------------------------------------
// X1: pictures
// ---------------------------------------------------------------------------------------------------------

#[test]
fn cuts_and_gaps_come_out_frame_for_frame() {
    let timeline = cut_and_gapped();
    let dir = TestDir::new();
    let (script, capture) = dir.capturing();
    let request = dir.request(&timeline, Preset::Mp4Original, None);
    let (file, summary) = export(request, with_program(script));

    assert_eq!(file, dir.out().join("Holiday - original size.mp4"));
    assert!(summary.starts_with("320 × 240, "), "{summary}");
    // Created, and nothing but the result in it.
    assert_eq!(dir.files(), ["Holiday - original size.mp4"]);
    assert_eq!(frame_count(&file), 57);
    assert!((seconds(&file) - 57.0 / 30.0).abs() < 0.001);
    let times = ffprobe(&file, "v:0", "frame=pts_time");
    for (n, time) in times.lines().enumerate() {
        let time: f64 = time.trim_end_matches(',').parse().unwrap();
        assert!((time - n as f64 / 30.0).abs() < 1e-4, "frame {n} at {time}");
    }

    // What went into the encoder, against what the preview gets, asked in another order and in software.
    let sent = fs::read(capture).unwrap();
    let sent: Vec<&[u8]> = sent.chunks(320 * 240 * 3 / 2).collect();
    assert_eq!(sent.len(), 57);
    let mut decoders = Decoders::new(false);
    for n in [45, 0, 19, 56, 30, 44, 46, 31, 1, 55] {
        let frame = render_frame(&timeline, frame_time(n), (320, 240), &mut decoders);
        assert!(frame.data() == sent[n as usize], "frame {n} differs");
    }
    let mut black = vec![16; 320 * 240];
    black.resize(320 * 240 * 3 / 2, 128);
    for (n, frame) in sent.iter().enumerate().take(30).skip(20) {
        assert!(*frame == black, "frame {n} is not black");
    }
    let brightness = brightness(&file);
    assert!(
        brightness[20..30].iter().all(|v| *v < 1.0),
        "{brightness:?}"
    );
    assert!(brightness[19] > 50.0 && brightness[30] > 50.0);
}

#[test]
fn colours_keep_their_description_or_are_converted() {
    let video = |name, matrix: &str, range: &str| {
        let args = format!(
            "-f lavfi -i color=c=0xc83214:s=64x64:r=30:d=0.5 -vf \
             format=gbrp,scale=out_color_matrix={matrix}:out_range={range},format=yuv420p,\
             setparams=range={range}:colorspace={matrix}:color_primaries={matrix}:color_trc={matrix} \
             -c:v libx264"
        );
        gen_fixtures::fixture(name, &words(&args))
    };
    // Full-range BT.601, like many phones and webcams.
    let sd = video("full-601.mp4", "smpte170m", "full");
    let hd = video("limited-709.mp4", "bt709", "limited");
    let still = gen_fixtures::fixture(
        "orange.png",
        &words("-f lavfi -i color=c=0xc83214:s=64x64,format=rgb24 -frames:v 1"),
    );
    // The first clip, then the second, 10 frames each.
    let pair = |kind, second: &Path| {
        Builder::new(320, 320)
            .media(MediaKind::Video, &sd)
            .media(kind, second)
            .clip(On::Video, 1, 0, 10, 0)
            .clip(On::Video, 2, 10, 10, 0)
            .build()
    };
    let same = pair(MediaKind::Image, &still);
    let mixed = pair(MediaKind::Video, &hd);
    let tags = "stream=color_range,color_space,color_transfer,color_primaries";
    for options in [ExportOptions::default(), software()] {
        for (timeline, expected) in [
            (&same, "pc,smpte170m,smpte170m,smpte170m"),
            (&mixed, "tv,bt709,bt709,bt709"),
        ] {
            let dir = TestDir::new();
            let request = dir.request(timeline, Preset::Mp4Original, None);
            let (file, _) = export(request, options.clone());
            assert_eq!(ffprobe(&file, "v:0", tags), expected);
            // ffmpeg reads the tags when it converts to RGB.
            let rgb = decoded(&file, "-pix_fmt rgb24 -f rawvideo");
            let frames: Vec<&[u8]> = rgb.chunks(320 * 320 * 3).collect();
            assert_eq!(frames.len(), 20);
            for n in [2, 17] {
                let pixel = &frames[n][320 * 160 * 3 + 480..][..3];
                for (value, wanted) in pixel.iter().zip([0xc8, 0x32, 0x14]) {
                    assert!(
                        value.abs_diff(wanted) <= 5,
                        "frame {n}: {pixel:?}, {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn odd_canvases_lose_a_line_and_large_ones_shrink() {
    let dir = TestDir::new();
    let clip = gen_fixtures::cfr();
    let result = |size, preset| {
        let timeline = picture_only(MediaKind::Video, &clip, size, 3);
        export(dir.request(&timeline, preset, None), software()).0
    };
    let odd = result((321, 241), Preset::Mp4Original);
    assert_eq!(size_of(&odd), (320, 240));
    let large = result((1440, 1200), Preset::Mp4_1080p);
    assert_eq!(size_of(&large), (1296, 1080));
    let small = result((1280, 720), Preset::Mp4_1080p);
    assert_eq!(size_of(&small), (1280, 720));
    assert_eq!(small, dir.out().join("Holiday - 1080p (2).mp4"));
}

// ---------------------------------------------------------------------------------------------------------
// X2: sound and GIF
// ---------------------------------------------------------------------------------------------------------

#[test]
fn flash_and_beep_stay_together() {
    let clip = gen_fixtures::flash_beep();
    for options in [ExportOptions::default(), software()] {
        let dir = TestDir::new();
        let timeline = whole(&clip, (160, 96), i64::from(gen_fixtures::FLASH_BEEP_FRAMES));
        let (file, _) = export(dir.request(&timeline, Preset::Mp4Original, None), options);
        assert_eq!(
            ffprobe(&file, "a:0", "stream=codec_name,sample_rate,channels"),
            "aac,48000,2"
        );

        let light = brightness(&file);
        let flashes: Vec<usize> = (1..light.len())
            .filter(|&n| light[n] > 100.0 && light[n - 1] <= 100.0)
            .collect();
        assert_eq!(flashes, gen_fixtures::FLASH_FRAMES.map(|n| n as usize));

        let sound = decoded(&file, "-map 0:a -ac 1 -f f32le");
        let samples = sound.as_chunks::<4>().0.iter();
        let sound: Vec<f32> = samples.map(|b| f32::from_le_bytes(*b).abs()).collect();
        for first in gen_fixtures::BEEP_SAMPLES {
            // From 0.2 s before: silence, then the beep.
            let from = first as usize - 9600;
            let found = from + sound[from..].iter().position(|v| *v > 0.3).unwrap();
            let off = found.abs_diff(first as usize);
            println!("beep off by {off} samples");
            assert!(
                off < 1600,
                "the beep is {off} samples off (one frame is 1600)"
            );
        }
        assert!((sound.len() as f64 / 48_000.0 - 5.0).abs() < 0.03);
    }
}

/// Imports `clip` and exports it whole, placed like the app does: from source time 0, as long as the probe says.
/// `lead`: by how many frames the sound starts before the picture (encoder priming).
fn check_whole_file(clip: &Path, lead: usize) {
    let name = clip.display();
    let dir = TestDir::new();
    let (runner, events) = JobRunner::new().unwrap();
    let id = runner.submit(Job::Import {
        path: clip.to_owned(),
        media: MediaId::from_u64(1),
        cache_dir: dir.0.join("cache"),
    });
    let duration = match events_of(&events, id).pop() {
        Some(JobEventKind::Done(JobResult::Imported(imported))) => imported.probe.duration.unwrap(),
        other => panic!("{name}: {other:?}"),
    };
    assert!(
        (duration.as_seconds_f64() - 4.0).abs() < 0.08,
        "{name}: {duration}"
    );

    let frames = 120 + lead;
    let timeline = whole(clip, (160, 96), frames as i64);
    let (file, _) = export(
        dir.request(&timeline, Preset::Mp4Original, None),
        software(),
    );
    assert_eq!(frame_count(&file), frames as i64, "{name}");
    let (from, to) = (brightness(clip), brightness(&file));
    assert_eq!(from.len(), 120, "{name}");
    for (n, light) in to.iter().enumerate() {
        // Every frame is a step brighter than the one before.
        let expected = from[n.saturating_sub(lead)];
        assert!(
            (light - expected).abs() < 0.6,
            "{name}: frame {n} is {light}, not {expected}"
        );
    }

    let sound = decoded(&file, "-map 0:a -ac 1 -f f32le");
    let samples = sound.as_chunks::<4>().0.iter();
    let sound: Vec<f32> = samples.map(|b| f32::from_le_bytes(*b).abs()).collect();
    let first = sound.iter().position(|v| *v > 0.2).unwrap();
    // MPEG-TS can't say that the first 1024 samples are priming.
    assert!(first < 2_400, "{name}: silent up to sample {first}");
    let near_end = &sound[48_000 * 39 / 10..48_000 * 395 / 100];
    assert!(near_end.iter().any(|v| *v > 0.2), "{name}: silent end");
}

#[test]
fn files_that_start_late_are_exported_whole() {
    let clip = |name: &str, extra: &str| {
        let args = format!(
            "-f lavfi -i color=c=black:s=160x96:r=30:d=4,format=yuv420p,geq=lum=50+N:cb=128:cr=128 \
             -f lavfi -i aevalsrc=0.5*sin(2*PI*1000*t):s=48000:d=4 \
             -c:v libx264 -bf 2 -g 30 -crf 8 -c:a aac {extra}"
        );
        gen_fixtures::fixture(name, &words(&args))
    };
    check_whole_file(&clip("ramp.mp4", ""), 0);
    check_whole_file(&clip("ramp.mkv", ""), 0);
    check_whole_file(&clip("ramp-late.mkv", "-output_ts_offset 0.5"), 0);
    check_whole_file(&clip("ramp.ts", ""), 1);
    check_whole_file(&clip("ramp-hours.ts", "-output_ts_offset 36000"), 1);
}

/// Matroska rounds timestamps to milliseconds; the export must still show every frame once.
#[test]
fn rounded_timestamps_repeat_and_lose_no_frame() {
    for (name, num, den) in [
        ("ramp-30.mkv", 30, 1),
        ("ramp-60.mkv", 60, 1),
        ("ramp-2997.mkv", 30_000, 1001),
    ] {
        let args = format!(
            "-f lavfi -i color=c=black:s=160x96:r={num}/{den},format=yuv420p,geq=lum=50+N:cb=128:cr=128 \
             -frames:v 150 -c:v libx264 -bf 2 -g 30 -crf 8"
        );
        let clip = gen_fixtures::fixture(name, &words(&args));
        let rate = FrameRate::from_fraction(num, den).unwrap();
        let mut timeline = picture_only(MediaKind::Video, &clip, (160, 96), 150);
        let project = Arc::make_mut(&mut timeline.project);
        let sequence = project.sequences.values_mut().next().unwrap();
        sequence.settings.frame_rate = rate;
        for clip in sequence.clips.values_mut() {
            clip.duration = Time::from_frame(150, rate).unwrap();
        }
        let dir = TestDir::new();
        let request = dir.request(&timeline, Preset::Mp4Original, None);
        let (file, _) = export(request, software());
        let (from, to) = (brightness(&clip), brightness(&file));
        assert_eq!((from.len(), to.len()), (150, 150), "{name}");
        for (n, (from, to)) in from.iter().zip(&to).enumerate() {
            assert!(
                (from - to).abs() < 0.6,
                "{name}: frame {n} is {to}, not {from}"
            );
        }
    }
}

#[test]
fn an_mp4_without_sound_has_no_audio_track() {
    let clip = gen_fixtures::cfr();
    let muted = Builder::new(320, 240)
        .media(MediaKind::Video, &clip)
        .clip(On::Video, 1, 0, 10, 0)
        .clip(On::Audio, 1, 0, 15, 0)
        .mute_all()
        .build();
    let dir = TestDir::new();
    let (file, _) = export(dir.request(&muted, Preset::Mp4Original, None), software());
    assert_eq!(ffprobe(&file, "a", "stream=codec_name"), "");
    // The muted clip still counts for the length.
    assert_eq!(frame_count(&file), 15);
}

#[test]
fn gif_has_15_fps_and_the_right_colours() {
    let timeline = Builder::new(1280, 960)
        .media(MediaKind::Video, &gen_fixtures::cfr())
        .media(MediaKind::AnimatedImage, &gen_fixtures::gif())
        .clip(On::Video, 1, 0, 30, 0)
        .clip(On::Video, 2, 40, 21, 0)
        .build();
    let dir = TestDir::new();
    let request = dir.request(&timeline, Preset::MemeGif, None);
    let (file, summary) = export(request, software());
    assert_eq!(file, dir.out().join("Holiday - meme.gif"));
    assert!(
        summary.starts_with("480 × 360, 15 fps, 256 colours, "),
        "{summary}"
    );
    assert_eq!(size_of(&file), (480, 360));
    // 61 frames at 30 fps last 30.5 frames at 15 fps; the half one is shown too.
    assert_eq!(frame_count(&file), 31);
    assert!((seconds(&file) - 31.0 / 15.0).abs() < 0.03);
    assert_eq!(dir.files(), ["Holiday - meme.gif"]);

    // Against ffmpeg's own reading of the source.
    let raw = "-pix_fmt rgb24 -f rawvideo";
    let rgb = decoded(&file, &format!("-fps_mode passthrough {raw}"));
    let frames: Vec<&[u8]> = rgb.chunks(480 * 360 * 3).collect();
    let source = decoded(
        &gen_fixtures::cfr(),
        &format!("-frames:v 1 -vf scale=480:360 {raw}"),
    );
    let sum: u64 = frames[0]
        .iter()
        .zip(&source)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    let off = sum as f64 / source.len() as f64;
    assert!(off < 6.0, "mean difference {off}");
    assert!(frames[17].iter().all(|v| *v < 4), "the gap is black");
}

// ---------------------------------------------------------------------------------------------------------
// X3: queue, refusals, failures
// ---------------------------------------------------------------------------------------------------------

#[test]
fn queued_exports_run_in_order_from_their_own_snapshot() {
    let dir = TestDir::new();
    let clip = gen_fixtures::cfr();
    let mut timeline = picture_only(MediaKind::Video, &clip, (320, 240), 40);
    let (runner, events) = JobRunner::new().unwrap();
    let submit = |timeline: &Timeline| {
        let request = dir.request(timeline, Preset::Mp4Original, None);
        runner.submit(export_job(request).unwrap())
    };
    let first = submit(&timeline);
    // An edit after submitting.
    let project = Arc::make_mut(&mut timeline.project);
    for sequence in project.sequences.values_mut() {
        for clip in sequence.clips.values_mut() {
            clip.duration = frame_time(10);
        }
    }
    let second = submit(&timeline);

    let mut order = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    while files.len() < 2 {
        let event = events.recv_blocking().unwrap();
        order.push(event.id);
        // Whatever has its final name is complete.
        for name in dir.files().iter().filter(|name| name.ends_with(".mp4")) {
            assert!(frame_count(&dir.out().join(name)) >= 10);
        }
        match event.kind {
            JobEventKind::Done(JobResult::Heavy(output)) => files.push(output.file.unwrap()),
            JobEventKind::Failed(reason) => panic!("{reason}"),
            _ => {}
        }
    }
    order.dedup();
    assert_eq!(order, [first, second]);
    let counts: Vec<i64> = files.iter().map(|file| frame_count(file)).collect();
    assert_eq!(counts, [40, 10]);
    assert_eq!(
        dir.files(),
        [
            "Holiday - original size (2).mp4",
            "Holiday - original size.mp4"
        ]
    );
}

#[test]
fn cancel_leaves_nothing_behind() {
    let clip = noise("noise-360.mp4", "640x360", 12);
    let timeline = whole(&clip, (640, 360), 360);
    let real = r#"exec ffmpeg "$@""#;
    // Never ends and never reads.
    let hanging = r#"case " $* " in *lavfi*) exit 1;; *) exec sleep 60;; esac"#;
    for (preset, body) in [
        (Preset::Mp4Original, real),
        (Preset::MemeGif, real),
        (Preset::Mp4Original, hanging),
    ] {
        let dir = TestDir::new();
        let options = with_program(dir.script(body));
        let (runner, events) = JobRunner::new().unwrap();
        let request = dir.request(&timeline, preset, None);
        let id = runner.submit(export_job_with(request, options).unwrap());
        // Until it has started.
        while !matches!(
            events.recv_blocking().unwrap().kind,
            JobEventKind::Progress(_)
        ) {}
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(dir.files().len(), 1, "only the temporary folder");
        let asked = Instant::now();
        runner.cancel(id);
        let last = events_of(&events, id).pop();
        assert_eq!(last, Some(JobEventKind::Done(JobResult::Cancelled)));
        assert!(
            asked.elapsed() < Duration::from_millis(500),
            "{:?}",
            asked.elapsed()
        );
        assert!(dir.files().is_empty(), "{:?}", dir.files());
    }
}

#[test]
fn bad_requests_are_refused_up_front() {
    let dir = TestDir::new();
    let refused =
        |timeline: &Timeline, preset| export_job(dir.request(timeline, preset, None)).err();
    let empty = Builder::new(320, 240).build();
    assert_eq!(
        refused(&empty, Preset::Mp4Original),
        Some(ExportRefusal::EmptyTimeline)
    );

    let mut hidden = Builder::new(320, 240)
        .media(MediaKind::Video, &gen_fixtures::cfr())
        .clip(On::Video, 1, 0, 10, 0);
    hidden.sequence().video_tracks[0].enabled = false;
    assert_eq!(
        refused(&hidden.build(), Preset::Mp4Original),
        Some(ExportRefusal::EmptyTimeline)
    );

    // Two missing pictures, one of them used twice, and a missing sound.
    let missing = Builder::new(320, 240)
        .media(MediaKind::Video, Path::new("/nowhere/b.mp4"))
        .media(MediaKind::Video, Path::new("/nowhere/a.mp4"))
        .media(MediaKind::Audio, Path::new("/nowhere/c.wav"))
        .media(MediaKind::Video, Path::new("/nowhere/unused.mp4"))
        .clip(On::Video, 2, 0, 10, 0)
        .clip(On::Video, 1, 10, 10, 0)
        .clip(On::Video, 2, 20, 10, 0)
        .clip(On::Audio, 3, 5, 10, 0)
        .build();
    let refusal = refused(&missing, Preset::Mp4Original).unwrap();
    assert_eq!(refusal.to_string(), "missing media: a.mp4, c.wav, b.mp4");
    // A GIF doesn't need the sound.
    let refusal = refused(&missing, Preset::MemeGif).unwrap();
    assert_eq!(refusal.to_string(), "missing media: a.mp4, b.mp4");
    assert!(!dir.out().exists());
}

#[test]
fn unreadable_media_fails_instead_of_showing_a_placeholder() {
    let dir = TestDir::new();
    let copy = dir.0.join("clip.mp4");
    fs::copy(gen_fixtures::cfr(), &copy).unwrap();
    let broken = dir.0.join("broken.wav");
    fs::write(&broken, "this is no sound").unwrap();

    let timeline = whole(&copy, (320, 240), 30);
    let job = export_job(dir.request(&timeline, Preset::Mp4Original, None)).unwrap();
    // Gone between the click and the start.
    fs::remove_file(&copy).unwrap();
    let (runner, events) = JobRunner::new().unwrap();
    let id = runner.submit(job);
    match events_of(&events, id).pop() {
        Some(JobEventKind::Failed(reason)) => assert!(reason.contains("clip.mp4"), "{reason}"),
        other => panic!("{other:?}"),
    }

    let timeline = Builder::new(320, 240)
        .media(MediaKind::Video, &gen_fixtures::cfr())
        .media(MediaKind::Audio, &broken)
        .clip(On::Video, 1, 0, 10, 0)
        .clip(On::Audio, 2, 0, 10, 0)
        .build();
    let request = dir.request(&timeline, Preset::Mp4Original, None);
    let reason = export_all(request, software()).0.unwrap_err();
    assert!(reason.contains("sound of \"broken.wav\""), "{reason}");
    assert!(dir.files().is_empty());
}

#[test]
fn ffmpeg_failures_are_explained() {
    let clip = gen_fixtures::cfr();
    let timeline = picture_only(MediaKind::Video, &clip, (320, 240), 40);
    // Reads a little, says a lot more than a pipe holds, fails.
    let chatty = "head -c 100000 > /dev/null; i=0; while [ $i -lt 3000 ]; do \
                  echo 'some warning that repeats itself again and again' >&2; i=$((i+1)); done";
    for (last_words, expected) in [
        (
            "[out#0/mp4 @ 0x5] Error writing trailer: No space left on device",
            "the disk is full: Error writing trailer: No space left on device",
        ),
        (
            "[libx264 @ 0x5] broken in two",
            "ffmpeg failed: broken in two",
        ),
    ] {
        let dir = TestDir::new();
        let script = dir.script(&format!(
            "{chatty}; echo '{last_words}' >&2; echo 'Conversion failed!' >&2; exit 1"
        ));
        for preset in [Preset::Mp4Original, Preset::MemeGif] {
            let request = dir.request(&timeline, preset, None);
            let (result, _) = export_all(request, with_program(script.clone()));
            assert_eq!(result.unwrap_err(), expected);
            assert!(dir.files().is_empty());
        }
    }

    // A program that stops reading but claims success didn't make a whole video.
    let failure = |dir: &TestDir, options| {
        let request = dir.request(&timeline, Preset::Mp4Original, None);
        let reason = export_all(request, options).0.unwrap_err();
        assert!(dir.files().is_empty());
        reason
    };
    let dir = TestDir::new();
    failure(&dir, with_program(dir.script("exit 0")));

    let reason = failure(&dir, with_program(PathBuf::from("/nowhere/ffmpeg")));
    assert!(reason.contains("/nowhere/ffmpeg"), "{reason}");

    // The output folder can't be made.
    let dir = TestDir::new();
    fs::write(dir.0.join("deep"), "a file").unwrap();
    let reason = failure(&dir, software());
    assert!(
        reason.starts_with("can't write to the output folder"),
        "{reason}"
    );
}

#[test]
fn a_failing_gpu_encoder_is_replaced_by_the_processor() {
    let dir = TestDir::new();
    // Passes the test at the start (which uses lavfi), then fails after some frames.
    let script = dir.script(
        r#"case " $* " in
        *" lavfi "*) exit 0;;
        *h264_vaapi*) echo hardware >> "$(dirname "$0")/log"; head -c 500000 > /dev/null; exit 1;;
        *) exec ffmpeg "$@";;
        esac"#,
    );
    let timeline = whole(&gen_fixtures::cfr(), (320, 240), 40);
    let request = dir.request(&timeline, Preset::Mp4Original, Some(1));
    let (file, summary) = export(request, with_program(script));
    assert_eq!(frame_count(&file), 40);
    assert!(summary.ends_with("1 attempt"), "{summary}");
    let log = fs::read_to_string(dir.0.join("log")).unwrap();
    assert_eq!(log, "hardware\n");
}

// ---------------------------------------------------------------------------------------------------------
// X4: size limits
// ---------------------------------------------------------------------------------------------------------

/// Checks everything the size guarantee promises; returns the picture size.
fn check_fit(timeline: &Timeline, preset: Preset, mb: u32, options: ExportOptions) -> (u32, u32) {
    let dir = TestDir::new();
    let request = dir.request(timeline, preset, Some(mb));
    let (result, statuses) = export_all(request, options);
    let output = result.unwrap();
    let (file, summary) = (output.file.unwrap(), output.summary.unwrap());
    let bytes = fs::metadata(&file).unwrap().len();
    println!("{summary}: {bytes} bytes");
    assert!(bytes <= u64::from(mb) * 1_000_000, "{summary}");
    assert!(summary.starts_with(&format!("fit {mb} MB: ")), "{summary}");
    let attempts = statuses.len();
    let expected: Vec<String> = (1..=attempts).map(|n| format!("attempt {n}")).collect();
    assert_eq!(statuses, expected);
    assert!(
        summary.contains(&format!(", {attempts} attempt")),
        "{summary}"
    );
    assert_eq!(dir.files().len(), 1);
    if preset.is_gif() {
        let rate = ffprobe(&file, "v:0", "stream=avg_frame_rate");
        let (num, den) = rate.split_once('/').unwrap();
        let fps = num.parse::<f64>().unwrap() / den.parse::<f64>().unwrap();
        assert!(fps < 15.2, "{rate}");
    }
    size_of(&file)
}

#[test]
fn an_mp4_fits_the_limit() {
    let clip = noise("noise-360.mp4", "640x360", 12);
    let timeline = whole(&clip, (640, 360), 120);
    for options in [ExportOptions::default(), software()] {
        let size = check_fit(&timeline, Preset::Mp4Original, 1, options);
        assert_eq!(size, (640, 360));
    }
}

#[test]
fn a_gif_fits_the_limit() {
    let clip = noise("noise-360.mp4", "640x360", 12);
    let timeline = whole(&clip, (640, 360), 60);
    let small = check_fit(&timeline, Preset::MemeGif, 1, software());
    let large = check_fit(&timeline, Preset::MemeGif, 3, software());
    assert!(small.0 < large.0 && large.0 <= 480, "{small:?} {large:?}");
}

#[test]
fn impossible_limits_fail_without_a_file() {
    let clip = noise("noise-360.mp4", "640x360", 12);
    let gif = whole(&clip, (320, 180), 60);
    // An hour of the same picture.
    let hour = picture_only(MediaKind::Image, &gen_fixtures::gif(), (320, 180), 108_000);
    for (timeline, preset, mb, expected) in [
        (
            &gif,
            Preset::MemeGif,
            0,
            "Can't fit 0:02 of GIF under 0 MB; try shortening it or exporting MP4",
        ),
        (
            &hour,
            Preset::Mp4Original,
            1,
            "Can't fit 1:00:00 of video under 1 MB; try shortening it or a higher limit",
        ),
    ] {
        let dir = TestDir::new();
        let (result, _) = export_all(dir.request(timeline, preset, Some(mb)), software());
        assert_eq!(result.unwrap_err(), expected);
        assert!(dir.files().is_empty());
    }
}

// ---------------------------------------------------------------------------------------------------------
// Longer runs
// ---------------------------------------------------------------------------------------------------------

#[test]
#[ignore = "takes minutes"]
fn many_limits() {
    let clip = noise("noise-720.mp4", "1280x720", 20);
    let timeline = whole(&clip, (1280, 720), 600);
    for options in [ExportOptions::default(), software()] {
        for mb in [1, 2, 8] {
            let size = check_fit(&timeline, Preset::Mp4_1080p, mb, options.clone());
            assert!(size.1 <= 720);
        }
    }
    for mb in [2, 5, 20] {
        check_fit(&timeline, Preset::MemeGif, mb, software());
    }
    // A real failure at the end of the ladder.
    let dir = TestDir::new();
    let request = dir.request(&timeline, Preset::MemeGif, Some(1));
    let (result, statuses) = export_all(request, software());
    println!("{result:?} after {} attempts", statuses.len());
    let reason = result.unwrap_err();
    assert!(
        reason.starts_with("Can't fit 0:20 of GIF under 1 MB"),
        "{reason}"
    );
    assert!(dir.files().is_empty());
}

#[test]
#[ignore = "a measurement, not a test"]
fn encode_speed_1080p() {
    let clip = gen_fixtures::fixture(
        "speed-1080.mp4",
        &words(
            "-f lavfi -i testsrc2=s=1920x1080:r=30:d=20 -f lavfi -i sine=f=440:r=48000:d=20 \
             -vf noise=alls=8:allf=t -c:v libx264 -preset veryfast -b:v 17M -g 30 -bf 0 \
             -pix_fmt yuv420p -c:a aac",
        ),
    );
    let timeline = whole(&clip, (1920, 1080), 600);
    for (name, options) in [("VAAPI", ExportOptions::default()), ("libx264", software())] {
        let dir = TestDir::new();
        let request = dir.request(&timeline, Preset::Mp4Original, None);
        let started = Instant::now();
        let (_, summary) = export(request, options);
        let time = started.elapsed().as_secs_f64();
        println!(
            "{name}: {:.1} frames/s, {time:.1} s, {summary}",
            600.0 / time
        );
    }
}
