//! Playback engine and `render_frame` on generated clips (plan task E2). Nothing is played: the clock is a
//! system clock or a fake one, and there is no audio output.
//!
//! The numbers of the plan's "Done when" (best run alone):
//! `cargo test --release -p cts-engine --test playback -- --ignored --nocapture --test-threads 1`

#[path = "../../cts-media/tests/support/gen_fixtures.rs"]
mod gen_fixtures;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cts_core::file::fingerprint;
use cts_core::id::{ClipId, MediaId, SequenceId, TrackId};
use cts_core::model::{Clip, Color, MediaKind, Project, Sequence, Track};
use cts_core::test_support;
use cts_core::time::{Rational, Time};
use cts_engine::clock::{ClockReader, MasterClock};
use cts_engine::jobs::{Job, JobEventKind, JobRunner, index_path};
use cts_engine::pictures::{Pictures, Source, Wanted};
use cts_engine::playback::{
    self, EngineCmd, EngineEvent, EngineEvents, EngineHandle, EngineOptions, SystemClock,
};
use cts_engine::render::{Decoders, Frame, render_frame};
use cts_engine::timeline::Timeline;
use cts_media::{FrameFormat, FrameIndex, VideoDecoder, VideoOptions, pts_to_time};

const TPS: i64 = Time::TICKS_PER_SECOND;
const FRAME: i64 = TPS / 30;
const PATIENCE: Duration = Duration::from_secs(20);

fn frame_time(n: i64) -> Time {
    Time::from_ticks(n * FRAME)
}

// ---------------------------------------------------------------------------------------------------------
// Building timelines
// ---------------------------------------------------------------------------------------------------------

/// A clip at `start` for `length` sequence frames, showing media `media` from `source_in` (all in 1/30 s).
fn clip(media: u64, start: i64, length: i64, source_in: i64) -> Clip {
    Clip {
        timing: test_support::play(frame_time(source_in)),
        ..test_support::clip(
            ClipId::from_u64(1 + start as u64),
            TrackId::from_u64(1),
            frame_time(start),
            frame_time(length),
            test_support::visual(MediaId::from_u64(media)),
        )
    }
}

/// Media ids count from 1, in the order of `files`. `None`: missing.
fn timeline(size: (u32, u32), files: &[(MediaKind, Option<&Path>)], clips: Vec<Clip>) -> Timeline {
    let mut project = Project::new("test");
    let mut paths = HashMap::new();
    for (id, (kind, path)) in (1..).map(MediaId::from_u64).zip(files) {
        let source = test_support::media(id, kind.clone());
        project.media.insert(id, source);
        if let Some(path) = path {
            paths.insert(id, path.to_path_buf());
        }
    }
    let sequence = Sequence {
        id: SequenceId::from_u64(1),
        name: String::new(),
        settings: test_support::settings(size.0, size.1),
        video_tracks: vec![Track::new(TrackId::from_u64(1))],
        audio_tracks: Vec::new(),
        clips: clips.into_iter().map(|clip| (clip.id, clip)).collect(),
        transitions: BTreeMap::new(),
    };
    project.sequences.insert(sequence.id, sequence);
    Timeline {
        project: Arc::new(project),
        revision: 1,
        media_paths: Arc::new(paths),
        cache_dir: None,
    }
}

fn with_background(mut timeline: Timeline, background: Color) -> Timeline {
    let project = Arc::make_mut(&mut timeline.project);
    for sequence in project.sequences.values_mut() {
        sequence.settings.background = background;
    }
    timeline
}

fn one_video(path: &Path, size: (u32, u32), frames: i64) -> Timeline {
    let files = [(MediaKind::Video, Some(path))];
    timeline(size, &files, vec![clip(1, 0, frames, 0)])
}

// ---------------------------------------------------------------------------------------------------------
// Reference frames from the ffmpeg CLI
// ---------------------------------------------------------------------------------------------------------

/// Every frame of `path` as ffmpeg decodes it, in raw `format`.
fn ffmpeg_frames(path: &Path, format: &str, frame_bytes: usize) -> Vec<Vec<u8>> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-pix_fmt", format, "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout.len() % frame_bytes, 0);
    output
        .stdout
        .chunks(frame_bytes)
        .map(<[u8]>::to_vec)
        .collect()
}

/// The timestamps `ffprobe` lists.
fn ffprobe_pts(path: &Path) -> Vec<i64> {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "frame=pts", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.trim_end_matches(',').parse().unwrap())
        .collect()
}

// ---------------------------------------------------------------------------------------------------------
// render_frame
// ---------------------------------------------------------------------------------------------------------

/// For every sequence frame of the VFR clip: the picture ffmpeg decodes for the last timestamp ffprobe lists
/// at or before it.
fn expected_vfr_frames(path: &Path) -> Vec<Vec<u8>> {
    let pictures = ffmpeg_frames(path, "nv12", 160 * 96 * 3 / 2);
    let pts = ffprobe_pts(path);
    assert_eq!(pictures.len(), pts.len());
    let time_base = Rational::new(1, gen_fixtures::VFR_TICKS_PER_SECOND);
    let times: Vec<Time> = pts
        .iter()
        .map(|&pts| pts_to_time(pts, time_base).unwrap())
        .collect();
    (0..60)
        .map(|n| {
            let count = times.partition_point(|time| *time <= frame_time(n));
            pictures[count.saturating_sub(1)].clone()
        })
        .collect()
}

#[test]
fn vfr_frames_match_ffprobe_in_any_order() {
    let path = gen_fixtures::vfr();
    let expected = expected_vfr_frames(&path);
    let timeline = one_video(&path, (160, 96), 60);
    for hardware in [false, true] {
        let mut decoders = Decoders::new(hardware);
        let forward = 0..60;
        let backward = (0..60).rev();
        let jumping = (0..60).map(|n| n * 37 % 60);
        for n in forward.chain(backward).chain(jumping) {
            let frame = render_frame(&timeline, frame_time(n), (160, 96), &mut decoders);
            assert_eq!(frame.format(), FrameFormat::Nv12);
            assert!(
                frame.data() == expected[n as usize],
                "frame {n}, hardware {hardware}"
            );
        }
        assert_eq!(decoders.take_problems(), []);
    }
}

#[test]
fn cuts_gaps_and_the_end() {
    let path = gen_fixtures::vfr();
    let expected = expected_vfr_frames(&path);
    // Frames 0-9, a gap of 5, frames 40-49.
    let clips = vec![clip(1, 0, 10, 0), clip(1, 15, 10, 40)];
    let red = Color { r: 255, g: 0, b: 0 };
    let timeline = timeline((160, 96), &[(MediaKind::Video, Some(&path))], clips);
    let timeline = with_background(timeline, red);
    let mut decoders = Decoders::new(true);
    let mut at = |n| render_frame(&timeline, frame_time(n), (160, 96), &mut decoders);
    assert!(at(9).data() == expected[9]);
    for n in [10, 14, 25, 1000] {
        let gap = at(n);
        assert_eq!((gap.width(), gap.height()), (160, 96));
        assert!(
            gap.data()
                .as_chunks()
                .0
                .iter()
                .all(|p| *p == [255, 0, 0, 255])
        );
    }
    assert!(at(10).ptr_eq(&at(14)));
    assert!(at(15).data() == expected[40]);
    assert!(at(24).data() == expected[49]);
}

/// The last frame's timestamp in a saved index, moved far behind the end: then the frame before it is shown.
fn hide_last_frame(index: &Path) {
    let mut bytes = std::fs::read(index).unwrap();
    let last = bytes.len() - 17;
    bytes[last..last + 8].copy_from_slice(&9_000_000_i64.to_le_bytes());
    std::fs::write(index, bytes).unwrap();
}

#[test]
fn saved_frame_indexes_are_used_for_the_right_file_only() {
    let dir = std::env::temp_dir().join(format!("cts-index-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("clip.mp4");
    std::fs::copy(gen_fixtures::vfr(), &path).unwrap();
    let pictures = ffmpeg_frames(&path, "nv12", 160 * 96 * 3 / 2);
    let expected = pictures.last().unwrap();

    let mut timeline = one_video(&path, (160, 96), 61);
    timeline.cache_dir = Some(dir.join("cache"));
    let media = MediaId::from_u64(1);
    let project = Arc::make_mut(&mut timeline.project);
    project.media.get_mut(&media).unwrap().fingerprint = fingerprint(&path).unwrap();
    let last_frame = |timeline: &Timeline| {
        let mut decoders = Decoders::new(false);
        let frame = render_frame(timeline, frame_time(60), (160, 96), &mut decoders);
        assert_eq!(decoders.take_problems(), []);
        frame.data().to_vec()
    };
    let index = index_path(&dir.join("cache"), media);
    let wait_for_index = || {
        let started = Instant::now();
        while FrameIndex::load(&index).is_err() {
            assert!(started.elapsed() < PATIENCE, "the index was not saved");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // Not there yet: built and saved. Then used.
    assert!(last_frame(&timeline) == *expected);
    wait_for_index();
    hide_last_frame(&index);
    assert!(last_frame(&timeline) != *expected);

    // Damaged: built again.
    std::fs::write(&index, "damaged").unwrap();
    assert!(last_frame(&timeline) == *expected);
    wait_for_index();

    // The file isn't the imported one any more, although it has the same size.
    hide_last_frame(&index);
    let mut bytes = std::fs::read(&path).unwrap();
    let encoder = bytes.windows(4).position(|w| w == b"Lavf").unwrap();
    bytes[encoder] = b'X';
    std::fs::write(&path, bytes).unwrap();
    assert!(last_frame(&timeline) == *expected);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn portrait_video_is_letterboxed_in_nv12() {
    let path = gen_fixtures::portrait_rotated();
    let green = Color { r: 0, g: 255, b: 0 };
    let timeline = with_background(one_video(&path, (640, 360), 30), green);
    let mut decoders = Decoders::new(false);
    let frame = render_frame(&timeline, Time::ZERO, (640, 360), &mut decoders);
    assert_eq!(frame.format(), FrameFormat::Nv12);
    // 180x320 enlarged to 202x360, centred.
    let (left, right) = (218, 218 + 202);
    let (luma, chroma) = (frame.plane(0), frame.plane(1));
    // Green in BT.601 (the clip is SD), limited range.
    let mut decoder = VideoDecoder::open(&path, VideoOptions::default()).unwrap();
    let picture = decoder.next_frame().unwrap().unwrap();
    for y in [0, 100, 359] {
        let row = &luma[y * 640..(y + 1) * 640];
        assert!(
            row[..left].iter().chain(&row[right..]).all(|v| *v == 145),
            "row {y}"
        );
        let row = &chroma[y / 2 * 640..(y / 2 + 1) * 640];
        let bars = row[..left].iter().chain(&row[right..]);
        assert!(bars.eq([54u8, 34].repeat(219).iter()), "chroma row {y}");
    }
    // Upright: the average brightness of the four quarters matches the decoder's own picture.
    let mean = |data: &[u8], stride: usize, x: usize, y: usize, w: usize, h: usize| -> f64 {
        let rows = (y..y + h).flat_map(|y| &data[y * stride + x..y * stride + x + w]);
        rows.map(|v| f64::from(*v)).sum::<f64>() / (w * h) as f64
    };
    for (qx, qy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let shown = mean(luma, 640, left + qx * 101, qy * 180, 101, 180);
        let source = mean(picture.plane(0), 180, qx * 90, qy * 160, 90, 160);
        assert!((shown - source).abs() < 2.0, "{shown} {source}");
    }
}

#[test]
fn pictures_are_opaque_and_the_right_ones() {
    let gif = gen_fixtures::gif();
    let still = gen_fixtures::fixture(
        "half-red.png",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red@0.5:s=64x64,format=rgba",
            "-frames:v",
            "1",
        ],
    );
    let files = [
        (MediaKind::AnimatedImage, Some(&*gif)),
        (MediaKind::Image, Some(&*still)),
    ];
    // The still's source time lies far outside the file, which must not matter.
    let clips = vec![clip(1, 0, 45, 0), clip(2, 45, 30, 9000)];
    let blue = Color { r: 0, g: 0, b: 200 };
    let timeline = with_background(timeline((96, 64), &files, clips), blue);
    let mut decoders = Decoders::new(true);
    let expected = ffmpeg_frames(&gif, "rgba", 96 * 64 * 4);
    for n in [0, 2, 3, 20, 44, 7] {
        let frame = render_frame(&timeline, frame_time(n), (96, 64), &mut decoders);
        assert_eq!(frame.format(), FrameFormat::Rgba);
        // 10 fps on a 30 fps grid.
        assert!(frame.data() == expected[n as usize / 3], "frame {n}");
    }
    let frame = render_frame(&timeline, frame_time(45), (96, 64), &mut decoders);
    let row = frame.plane(0)[..96 * 4].as_chunks::<4>().0;
    assert!(
        row[..16]
            .iter()
            .chain(&row[80..])
            .all(|p| *p == [0, 0, 200, 255])
    );
    for pixel in &row[16..80] {
        assert!(
            pixel[0].abs_diff(128) <= 2 && pixel[2].abs_diff(100) <= 2,
            "{pixel:?}"
        );
        assert_eq!((pixel[1], pixel[3]), (0, 255));
    }
    // A still doesn't change, so its frame is reused.
    let later = render_frame(&timeline, frame_time(70), (96, 64), &mut decoders);
    assert!(later.ptr_eq(&frame));
    // Enlarged for a big canvas.
    let large = render_frame(&timeline, Time::ZERO, (960, 640), &mut decoders);
    assert_eq!((large.width(), large.height()), (960, 640));
}

#[test]
fn unusable_media_gives_a_placeholder_and_one_problem() {
    let folder = gen_fixtures::cache_dir();
    let garbage = folder.join(format!("garbage-{}.mp4", std::process::id()));
    std::fs::write(&garbage, b"this is not a video").unwrap();
    let tone = gen_fixtures::tone_audio();
    let files = [
        (MediaKind::Video, None),
        (MediaKind::Video, Some(&*garbage)),
        (MediaKind::Video, Some(&*tone)),
    ];
    let clips = vec![clip(1, 0, 10, 0), clip(2, 10, 10, 0), clip(3, 20, 10, 0)];
    let timeline = timeline((160, 96), &files, clips);
    let mut decoders = Decoders::new(true);
    let mut frames = Vec::new();
    for n in 0..30 {
        frames.push(render_frame(
            &timeline,
            frame_time(n),
            (160, 96),
            &mut decoders,
        ));
    }
    assert!(frames.iter().all(|frame| frame.ptr_eq(&frames[0])));
    assert!(frames[0].data().contains(&0x70));
    let problems: Vec<MediaId> = decoders.take_problems().iter().map(|p| p.media).collect();
    assert_eq!(problems, [1, 2, 3].map(MediaId::from_u64));

    // Repaired: found again without any help.
    std::fs::copy(gen_fixtures::vfr(), &garbage).unwrap();
    let frame = render_frame(&timeline, frame_time(10), (160, 96), &mut decoders);
    std::fs::remove_file(&garbage).unwrap();
    assert_eq!(frame.format(), FrameFormat::Nv12);
    assert_eq!(decoders.take_problems(), []);
}

/// A file cut off in the middle: pictures up to there, then placeholders, and never a long stall.
#[test]
fn truncated_file() {
    let whole = std::fs::read(gen_fixtures::fixture_from(
        "faststart.mp4",
        &[],
        &gen_fixtures::cfr(),
        &["-an", "-c", "copy", "-movflags", "+faststart"],
    ))
    .unwrap();
    let path = gen_fixtures::cache_dir().join(format!("cut-{}.mp4", std::process::id()));
    std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
    let timeline = one_video(&path, (320, 240), 60);
    let mut decoders = Decoders::new(false);
    let first = render_frame(&timeline, Time::ZERO, (320, 240), &mut decoders);
    assert_eq!(first.format(), FrameFormat::Nv12);
    for n in 0..60 {
        render_frame(&timeline, frame_time(n), (320, 240), &mut decoders);
    }
    std::fs::remove_file(&path).unwrap();
}

/// Catching up skips ahead, and exact seeks afterwards are exact again.
#[test]
fn skip_to_lands_at_or_after_the_target() {
    let path = gen_fixtures::cfr();
    for hardware in [false, true] {
        let options = VideoOptions {
            hardware,
            ..VideoOptions::default()
        };
        let mut decoder = VideoDecoder::open(&path, options).unwrap();
        let mut reference = VideoDecoder::open(&path, options).unwrap();
        decoder.seek_to(Time::ZERO).unwrap();
        // Within a group of pictures, and across a keyframe.
        for n in [6, 13, 40] {
            let target = frame_time(n);
            let frame = decoder.skip_to(target).unwrap();
            assert!(
                frame.time >= target && frame.time <= frame_time(n + 3),
                "{n}"
            );
            assert!(frame == reference.seek_to(frame.time).unwrap());
            for _ in 0..4 {
                let next = decoder.next_frame().unwrap().unwrap();
                assert!(next == reference.seek_to(next.time).unwrap());
            }
            let exact = frame_time(n + 9);
            assert!(decoder.seek_to(exact).unwrap() == reference.seek_to(exact).unwrap());
        }
    }
}

/// Intel's driver used to fail for good after a few hundred frames dropped on the way to seek targets.
#[test]
fn long_scrubbing_stays_on_the_gpu() {
    let mut decoder = VideoDecoder::open(&gen_fixtures::cfr(), VideoOptions::default()).unwrap();
    decoder.seek_to(Time::ZERO).unwrap();
    let hardware = decoder.uses_hardware();
    for n in 0..400 {
        decoder.seek_to(frame_time(n * 37 % 60)).unwrap();
    }
    assert!(decoder.stats().frames_decoded > 1500);
    assert_eq!(decoder.uses_hardware(), hardware);
}

// ---------------------------------------------------------------------------------------------------------
// The engine
// ---------------------------------------------------------------------------------------------------------

/// A clock that only moves when the test says so.
#[derive(Clone, Default)]
struct FakeClock(Arc<FakeState>);

#[derive(Default)]
struct FakeState {
    ticks: AtomicI64,
    generation: AtomicU64,
    ready: AtomicBool,
    playing: AtomicBool,
    calls: Mutex<Vec<&'static str>>,
}

impl MasterClock for FakeClock {
    fn set_timeline(&mut self, _: Timeline) {}
    fn seek(&mut self, position: Time, generation: u64) {
        self.0.playing.store(false, Ordering::SeqCst);
        self.0.ticks.store(position.ticks(), Ordering::SeqCst);
        self.0.generation.store(generation, Ordering::SeqCst);
        self.0.calls.lock().unwrap().push("seek");
    }
    fn is_ready(&self) -> bool {
        self.0.ready.load(Ordering::SeqCst)
    }
    fn play(&mut self) {
        self.0.playing.store(true, Ordering::SeqCst);
        self.0.calls.lock().unwrap().push("play");
    }
    fn pause(&mut self) {
        self.0.playing.store(false, Ordering::SeqCst);
        self.0.calls.lock().unwrap().push("pause");
    }
    fn reader(&self) -> Arc<dyn ClockReader> {
        self.0.clone()
    }
}

impl ClockReader for FakeState {
    fn position_at(&self, _: Instant) -> Time {
        Time::from_ticks(self.ticks.load(Ordering::SeqCst))
    }
    fn is_playing(&self) -> bool {
        self.playing.load(Ordering::SeqCst)
    }
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
}

fn start(clock: Box<dyn MasterClock>, hardware: bool) -> (EngineHandle, EngineEvents) {
    playback::spawn(clock, EngineOptions { hardware }).unwrap()
}

/// The next event, or a panic after [`PATIENCE`].
fn next(events: &EngineEvents) -> EngineEvent {
    let started = Instant::now();
    loop {
        if let Some(event) = events.try_recv() {
            return event;
        }
        assert!(started.elapsed() < PATIENCE, "no event came");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn next_frame(events: &EngineEvents) -> (u64, Time, Frame) {
    loop {
        if let EngineEvent::Frame {
            generation,
            time,
            frame,
        } = next(events)
        {
            return (generation, time, frame);
        }
    }
}

/// Collects frame times until nothing has come for 150 ms.
fn frames_until_quiet(events: &EngineEvents) -> Vec<Time> {
    let mut times = Vec::new();
    let mut last = Instant::now();
    while last.elapsed() < Duration::from_millis(150) {
        match events.try_recv() {
            Some(EngineEvent::Frame { time, .. }) => {
                times.push(time);
                last = Instant::now();
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    times
}

#[test]
fn seeking_and_stepping_show_the_exact_frame() {
    let path = gen_fixtures::vfr();
    let expected = expected_vfr_frames(&path);
    let (engine, events) = start(Box::new(SystemClock::new()), true);
    engine.send(EngineCmd::SetTimeline(one_video(&path, (160, 96), 60)));
    let expect = |generation: u64, n: usize| {
        let (got, time, frame) = next_frame(&events);
        assert_eq!((got, time), (generation, frame_time(n as i64)));
        assert!(frame.data() == expected[n], "frame {n}");
    };
    expect(0, 0);
    // Between two frames: the earlier one shows.
    let time = Time::from_ticks(33 * FRAME + FRAME / 2);
    expect(engine.send(EngineCmd::Seek(time)), 33);
    expect(engine.send(EngineCmd::Step(1)), 34);
    expect(engine.send(EngineCmd::Step(-1)), 33);
    for n in (0..33).rev() {
        expect(engine.send(EngineCmd::Step(-1)), n);
    }
    // Stops at the start.
    expect(engine.send(EngineCmd::Step(-1)), 0);
    // Pressing faster than decoding still shows every frame.
    let generations = [1, 2, 3, 4].map(|n| (n, engine.send(EngineCmd::Step(1))));
    for (n, generation) in generations {
        expect(generation, n);
    }
    expect(engine.send(EngineCmd::Seek(Time::from_ticks(-5))), 0);
}

#[test]
fn old_generations_never_arrive() {
    let path = gen_fixtures::cfr();
    let (engine, events) = start(Box::new(SystemClock::new()), true);
    engine.send(EngineCmd::SetTimeline(one_video(&path, (320, 240), 60)));
    engine.send(EngineCmd::Play);
    for round in 0..40 {
        let target = round * 23 % 50;
        let generation = engine.send(EngineCmd::Seek(frame_time(target)));
        // The first frame after the seek is the target, and playback goes on from there.
        for ahead in 0..round % 4 {
            let (got, time, _) = next_frame(&events);
            assert_eq!(got, generation, "round {round}");
            assert!(time >= frame_time(target + ahead));
            assert!(ahead > 0 || time == frame_time(target));
        }
    }
}

#[test]
fn a_drag_does_only_the_newest_seek() {
    let path = gen_fixtures::cfr();
    let (engine, events) = start(Box::new(SystemClock::new()), false);
    engine.send(EngineCmd::SetTimeline(one_video(&path, (320, 240), 60)));
    next_frame(&events);
    let mut generation = 0;
    for n in 0..500 {
        generation = engine.send(EngineCmd::Scrub(frame_time(n * 7 % 60)));
    }
    // Pictures from the way there may come first, in order.
    let mut last = 0;
    loop {
        let (got, time, _) = next_frame(&events);
        assert!(got > last);
        last = got;
        if got == generation {
            assert_eq!(time, frame_time(499 * 7 % 60));
            break;
        }
    }
    assert!(engine.stats().seeks < 250, "{:?}", engine.stats());
    assert_eq!(frames_until_quiet(&events), []);
    // Anything but another scrub ends the drag: its frames are outdated now.
    engine.send(EngineCmd::Scrub(frame_time(5)));
    let generation = engine.send(EngineCmd::Seek(frame_time(6)));
    assert_eq!(next_frame(&events).0, generation);
}

#[test]
fn the_clock_starts_only_when_frames_and_sound_are_ready() {
    let path = gen_fixtures::cfr();
    let clock = FakeClock::default();
    let state = Arc::clone(&clock.0);
    let (engine, events) = start(Box::new(clock), false);
    engine.send(EngineCmd::SetTimeline(one_video(&path, (320, 240), 60)));
    engine.send(EngineCmd::Seek(frame_time(10)));
    engine.send(EngineCmd::Play);
    // Frames are queued ahead, but the sound isn't ready.
    let mut times = frames_until_quiet(&events);
    times.dedup();
    assert_eq!(times, (10..=18).map(frame_time).collect::<Vec<_>>());
    assert!(!state.is_playing());

    state.ready.store(true, Ordering::SeqCst);
    let started = Instant::now();
    while !state.is_playing() {
        assert!(started.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(1));
    }
    // The clock stands, so nothing more is decoded; one frame later, one more is.
    assert_eq!(frames_until_quiet(&events), []);
    state.ticks.store(11 * FRAME, Ordering::SeqCst);
    assert_eq!(frames_until_quiet(&events), [frame_time(19)]);
    // The decoder fell behind: it drops what would be late instead of showing it.
    state.ticks.store(40 * FRAME, Ordering::SeqCst);
    assert_eq!(
        frames_until_quiet(&events),
        (40..=48).map(frame_time).collect::<Vec<_>>()
    );
    assert_eq!(engine.stats().frames_dropped, 20);

    // Pause: the frame at the final position is confirmed.
    engine.send(EngineCmd::Pause);
    assert_eq!(frames_until_quiet(&events), [frame_time(40)]);
    assert!(!state.is_playing());
    // Resuming doesn't seek, so no sound is repeated or lost.
    engine.send(EngineCmd::Play);
    frames_until_quiet(&events);
    assert!(state.is_playing());
    let calls = state.calls.lock().unwrap().clone();
    assert_eq!(calls[calls.len() - 3..], ["play", "pause", "play"]);
}

#[test]
fn plays_to_the_end() {
    let path = gen_fixtures::cfr();
    let clips = vec![clip(1, 0, 10, 0), clip(1, 15, 10, 40)];
    let timeline = timeline((320, 240), &[(MediaKind::Video, Some(&path))], clips);
    let (engine, events) = start(Box::new(SystemClock::new()), false);
    engine.send(EngineCmd::SetTimeline(timeline));
    next_frame(&events);
    engine.send(EngineCmd::Play);
    let (mut times, mut position) = (Vec::new(), None);
    loop {
        match next(&events) {
            EngineEvent::Frame { time, .. } => times.push(time),
            EngineEvent::Position(time) => position = Some(time),
            EngineEvent::Ended => break,
            EngineEvent::MediaProblem(problem) => panic!("{problem:?}"),
        }
    }
    assert!(times.is_sorted());
    assert_eq!(times[0], Time::ZERO);
    assert!(times.iter().all(|time| *time < frame_time(25)));
    assert_eq!(position, Some(frame_time(25)));
    assert!(!engine.clock().is_playing());
    // At the end, playing has nothing to do; one step back shows the last frame.
    engine.send(EngineCmd::Play);
    while !matches!(next(&events), EngineEvent::Ended) {}
    engine.send(EngineCmd::Step(-1));
    assert_eq!(next_frame(&events).1, frame_time(24));
}

#[test]
fn edits_and_resizes_send_the_frame_again() {
    let path = gen_fixtures::cfr();
    let clock = FakeClock::default();
    let state = Arc::clone(&clock.0);
    state.ready.store(true, Ordering::SeqCst);
    let (engine, events) = start(Box::new(clock), false);
    engine.send(EngineCmd::SetTimeline(one_video(&path, (320, 240), 60)));
    let (_, _, before) = next_frame(&events);
    assert_eq!((before.width(), before.height()), (320, 240));
    engine.send(EngineCmd::SetPreviewSize(200, 60));
    let (generation, time, small) = next_frame(&events);
    assert_eq!((small.width(), small.height()), (80, 60));
    assert_eq!((generation, time), (0, Time::ZERO));

    // While playing, an edit replaces the frames already queued, without touching the clock.
    engine.send(EngineCmd::Play);
    frames_until_quiet(&events);
    let shifted = timeline(
        (320, 240),
        &[(MediaKind::Video, Some(&path))],
        vec![clip(1, 0, 30, 30)],
    );
    engine.send(EngineCmd::SetTimeline(shifted));
    assert_eq!(
        frames_until_quiet(&events),
        (0..=8).map(frame_time).collect::<Vec<_>>()
    );
    assert!(state.is_playing());
    assert_eq!(*state.calls.lock().unwrap(), ["play"]);
}

#[test]
fn broken_media_is_reported_and_playback_goes_on() {
    let good = gen_fixtures::cfr();
    let missing = PathBuf::from("/nonexistent/clip.mp4");
    let files = [
        (MediaKind::Video, Some(&*missing)),
        (MediaKind::Video, Some(&*good)),
    ];
    let clips = vec![clip(1, 0, 10, 0), clip(2, 10, 5, 0)];
    let (engine, events) = start(Box::new(SystemClock::new()), false);
    engine.send(EngineCmd::SetTimeline(timeline((320, 240), &files, clips)));
    engine.send(EngineCmd::Play);
    let (mut problems, mut formats) = (0, Vec::new());
    loop {
        match next(&events) {
            EngineEvent::Frame { frame, .. } => formats.push(frame.format()),
            EngineEvent::MediaProblem(problem) => {
                assert_eq!(problem.media, MediaId::from_u64(1));
                problems += 1;
            }
            EngineEvent::Ended => break,
            EngineEvent::Position(_) => {}
        }
    }
    assert_eq!(problems, 1);
    formats.dedup();
    assert_eq!(formats, [FrameFormat::Rgba, FrameFormat::Nv12]);
}

#[test]
fn dropping_the_handle_stops_everything_at_once() {
    let path = gen_fixtures::cfr();
    // Nobody reads the events, so the engine also has to cope with a full queue.
    for play in [false, true] {
        let clock = FakeClock::default();
        let state = Arc::downgrade(&clock.0);
        let (engine, events) = start(Box::new(clock), true);
        engine.send(EngineCmd::SetTimeline(one_video(&path, (320, 240), 60)));
        if play {
            engine.send(EngineCmd::Play);
        }
        for n in 0..100 {
            engine.send(EngineCmd::Seek(frame_time(n % 60)));
        }
        std::thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        drop(engine);
        assert!(started.elapsed() < Duration::from_secs(2));
        // The thread is gone, and its clock with it.
        assert!(state.upgrade().is_none());
        while events.try_recv().is_some() {}
        assert!(events.recv_blocking().is_none());
    }
}

// ---------------------------------------------------------------------------------------------------------
// Measurements
// ---------------------------------------------------------------------------------------------------------

/// 1080p30 HEVC with B-frames and a keyframe every second, 10 s. Noise makes the bit rate phone-like.
fn hevc() -> PathBuf {
    gen_fixtures::fixture(
        "hevc-1080p.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1920x1080:r=30:d=10,noise=alls=12:allf=t",
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-b:v",
            "15M",
            "-x265-params",
            "log-level=error:keyint=30:min-keyint=30:bframes=3",
            "-pix_fmt",
            "yuv420p",
            "-tag:v",
            "hvc1",
        ],
    )
}

/// Like a phone clip: 20 Mbit/s, a keyframe every second, no B-frames.
fn h264() -> PathBuf {
    let args = "-f lavfi -i testsrc2=s=1920x1080:r=30:d=10,noise=alls=12:allf=t -c:v libx264 -preset ultrafast \
                -b:v 20M -maxrate 20M -bufsize 20M -g 30 -bf 0 -pix_fmt yuv420p";
    let args: Vec<&str> = args.split_whitespace().collect();
    gen_fixtures::fixture("h264-1080p.mp4", &args)
}

fn five_minutes(name: &str, clip: &Path) -> PathBuf {
    let args = ["-c", "copy"];
    gen_fixtures::fixture_from(name, &["-stream_loop", "29"], clip, &args)
}

fn hevc_5_minutes() -> PathBuf {
    five_minutes("hevc-5min.mp4", &hevc())
}

/// CPU time of this process so far, user and system.
fn cpu_time() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let fields: Vec<&str> = stat
        .rsplit(')')
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    Duration::from_millis(ticks * 10)
}

fn milliseconds(mut times: Vec<Duration>) -> String {
    times.sort();
    let at = |percent: usize| times[(times.len() - 1) * percent / 100].as_secs_f64() * 1e3;
    format!(
        "median {:.0} ms, 95 % {:.0} ms, max {:.0} ms ({} times)",
        at(50),
        at(95),
        at(100),
        times.len()
    )
}

#[test]
#[ignore = "measures speed; run in release"]
fn measure_seeks() {
    let clips = [
        ("H.264", five_minutes("h264-5min.mp4", &h264())),
        ("HEVC", hevc_5_minutes()),
    ];
    for (codec, path) in clips {
        let frames = FrameIndex::build(&path, 0).unwrap().len() as i64;
        for (hardware, preview, rounds) in [
            (true, (960, 540), 150),
            (true, (1920, 1080), 150),
            (false, (960, 540), 50),
        ] {
            let (engine, events) = start(Box::new(SystemClock::new()), hardware);
            engine.send(EngineCmd::SetPreviewSize(preview.0, preview.1));
            let opened = Instant::now();
            engine.send(EngineCmd::SetTimeline(one_video(
                &path,
                (1920, 1080),
                frames,
            )));
            next_frame(&events);
            let opened = opened.elapsed();
            let mut times = Vec::new();
            for round in 1..=rounds {
                let target = round * 7919 % frames;
                let started = Instant::now();
                let generation = engine.send(EngineCmd::Seek(frame_time(target)));
                let (got, time, _) = next_frame(&events);
                times.push(started.elapsed());
                assert_eq!((got, time), (generation, frame_time(target)));
            }
            println!(
                "seek, {codec}, hardware {hardware}, preview {preview:?}: {}; first open {:.0} ms",
                milliseconds(times),
                opened.as_secs_f64() * 1e3
            );
        }
    }
}

/// How long a long file takes to import, and to show its first picture with and without a saved frame index. Run it
/// once per step, with the file dropped from the page cache in between:
/// `CTS_LONG_FILE=<video> CTS_STEP=import|open|reopen` (`reopen` uses what `open` saved next to the file).
#[test]
#[ignore = "needs CTS_LONG_FILE and CTS_STEP; run in release"]
fn measure_opening_a_long_file() {
    let path = PathBuf::from(std::env::var_os("CTS_LONG_FILE").expect("CTS_LONG_FILE"));
    let step = std::env::var("CTS_STEP").expect("CTS_STEP");
    let cache = path.with_extension("cache");
    let started = Instant::now();
    if step == "import" {
        let (runner, events) = JobRunner::new().unwrap();
        runner.submit(Job::Import {
            path: path.clone(),
            media: MediaId::from_u64(9),
            cache_dir: cache.clone(),
        });
        while !matches!(events.recv_blocking().unwrap().kind, JobEventKind::Done(_)) {}
    } else {
        let mut timeline = one_video(&path, (1920, 1080), 3000);
        timeline.cache_dir = Some(cache.clone());
        let project = Arc::make_mut(&mut timeline.project);
        let source = project.media.get_mut(&MediaId::from_u64(1)).unwrap();
        source.fingerprint = fingerprint(&path).unwrap();
        let (engine, events) = start(Box::new(SystemClock::new()), true);
        engine.send(EngineCmd::SetTimeline(timeline));
        next_frame(&events);
    }
    println!("{step}: {:.0} ms", started.elapsed().as_secs_f64() * 1e3);
    if step == "open" {
        // Saved in the background.
        while FrameIndex::load(&index_path(&cache, MediaId::from_u64(1))).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
#[ignore = "measures speed; run in release"]
fn measure_dragging() {
    let path = hevc_5_minutes();
    for hardware in [true, false] {
        let (engine, events) = start(Box::new(SystemClock::new()), hardware);
        engine.send(EngineCmd::SetPreviewSize(960, 540));
        engine.send(EngineCmd::SetTimeline(one_video(&path, (1920, 1080), 9000)));
        next_frame(&events);
        // A 3 s drag across the whole clip, 120 mouse events per second.
        let (mut shown, mut generation) = (0, 0);
        for n in 0..360 {
            generation = engine.send(EngineCmd::Scrub(frame_time(n * 25)));
            let until = Instant::now() + Duration::from_micros(8333);
            while Instant::now() < until {
                if let Some(EngineEvent::Frame { .. }) = events.try_recv() {
                    shown += 1;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let released = Instant::now();
        let last = loop {
            let (got, time, _) = next_frame(&events);
            if got == generation {
                break time;
            }
        };
        println!(
            "drag, hardware {hardware}: 360 positions, {} seeks done, {shown} frames shown in time, last \
             frame {:.0} ms after release",
            engine.stats().seeks,
            released.elapsed().as_secs_f64() * 1e3
        );
        assert_eq!(last, frame_time(359 * 25));
    }
}

/// Plays 300 frames; returns the numbers as text and how many frames weren't shown in time.
fn play_300(path: &Path, hardware: bool, preview: (u32, u32)) -> (String, u64) {
    let (engine, events) = start(Box::new(SystemClock::new()), hardware);
    engine.send(EngineCmd::SetPreviewSize(preview.0, preview.1));
    engine.send(EngineCmd::SetTimeline(one_video(path, (1920, 1080), 300)));
    next_frame(&events);
    let clock = engine.clock();
    let (started, cpu) = (Instant::now(), cpu_time());
    engine.send(EngineCmd::Play);
    let (mut on_time, mut late) = (0, 0);
    loop {
        match next(&events) {
            EngineEvent::Frame { time, .. } => {
                let gone = time.checked_add(frame_time(1)).unwrap();
                if clock.position_at(Instant::now()) < gone {
                    on_time += 1;
                } else {
                    late += 1;
                }
            }
            EngineEvent::Ended => break,
            _ => {}
        }
    }
    let wall = started.elapsed();
    let dropped = engine.stats().frames_dropped;
    let text = format!(
        "hardware {hardware}, preview {preview:?}: {on_time} on time, {late} late, {dropped} dropped, {:.1} s, CPU \
         {:.0} % of one core",
        wall.as_secs_f64(),
        100.0 * (cpu_time() - cpu).as_secs_f64() / wall.as_secs_f64()
    );
    (text, late + dropped)
}

#[test]
#[ignore = "measures speed; run in release"]
fn measure_playback() {
    let (h264, hevc) = (h264(), hevc());
    for (codec, path, hardware, preview) in [
        ("H.264", &h264, true, (960, 540)),
        ("H.264", &h264, false, (960, 540)),
        ("HEVC", &hevc, true, (960, 540)),
        ("HEVC", &hevc, false, (960, 540)),
        ("H.264", &h264, true, (1920, 1080)),
    ] {
        let (text, _) = play_300(path, hardware, preview);
        println!("play 300 frames, {codec}, {text}");
    }
}

/// Playback while hundreds of thumbnails of another file are wanted, paused as the app does it, and not paused.
#[test]
#[ignore = "measures speed; run in release"]
fn measure_playback_with_pictures() {
    let (played, other) = (h264(), hevc_5_minutes());
    for (hardware, paused) in [(true, true), (true, false), (false, true), (false, false)] {
        let cache_dir = played.with_extension("pictures-cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let source = Arc::new(Source {
            media: MediaId::from_u64(3),
            path: other.clone(),
            fingerprint: fingerprint(&other).unwrap(),
            cache_dir: cache_dir.clone(),
        });
        let (pictures, made) = Pictures::new(cache_dir.join("cards")).unwrap();
        let slot = |second| Wanted::Slot {
            source: Arc::clone(&source),
            second,
        };
        pictures.want((0..300).map(slot).collect());
        made.recv_blocking().unwrap();
        pictures.pause(paused);
        let (text, missed) = play_300(&played, hardware, (960, 540));
        println!(
            "pictures wanted, paused {paused}, {text}; {} pictures made",
            made.len()
        );
        drop(pictures);
        std::fs::remove_dir_all(&cache_dir).unwrap();
        assert!(!paused || missed == 0);
    }
}

/// A clock that runs `speed` times too fast, so that decoding can't keep up.
struct FastClock(Arc<FastState>);

struct FastState {
    speed: i64,
    base: Mutex<(Time, Option<Instant>)>,
}

impl MasterClock for FastClock {
    fn set_timeline(&mut self, _: Timeline) {}
    fn seek(&mut self, position: Time, _: u64) {
        *self.0.base.lock().unwrap() = (position, None);
    }
    fn is_ready(&self) -> bool {
        true
    }
    fn play(&mut self) {
        self.0.base.lock().unwrap().1 = Some(Instant::now());
    }
    fn pause(&mut self) {
        let position = self.0.position_at(Instant::now());
        *self.0.base.lock().unwrap() = (position, None);
    }
    fn reader(&self) -> Arc<dyn ClockReader> {
        self.0.clone()
    }
}

impl ClockReader for FastState {
    fn position_at(&self, at: Instant) -> Time {
        let (base, started) = *self.base.lock().unwrap();
        let elapsed = started.map_or(0, |started| {
            at.saturating_duration_since(started).as_micros() as i64
        });
        Time::from_ticks(base.ticks() + elapsed * (TPS / 1_000_000) * self.speed)
    }
    fn is_playing(&self) -> bool {
        self.base.lock().unwrap().1.is_some()
    }
    fn generation(&self) -> u64 {
        0
    }
}

/// Far too slow for the clock: frames are skipped, but what arrives stays close to the clock.
#[test]
#[ignore = "measures speed; run in release"]
fn measure_falling_behind() {
    let path = hevc_5_minutes();
    let clock = FastClock(Arc::new(FastState {
        speed: 8,
        base: Mutex::default(),
    }));
    let (engine, events) = start(Box::new(clock), false);
    engine.send(EngineCmd::SetTimeline(one_video(&path, (1920, 1080), 2400)));
    next_frame(&events);
    let clock = engine.clock();
    engine.send(EngineCmd::Play);
    let mut behind = Vec::new();
    loop {
        match next(&events) {
            EngineEvent::Frame { time, .. } if clock.is_playing() => {
                let late = clock.position_at(Instant::now()).ticks() - time.ticks();
                // Back to real time.
                behind.push(Duration::from_micros(
                    (late / 8 / (TPS / 1_000_000)).max(0) as u64
                ));
            }
            EngineEvent::Ended => break,
            _ => {}
        }
    }
    println!(
        "80 s at 8x speed in software: {} frames shown, {} dropped, behind the clock: {}",
        behind.len(),
        engine.stats().frames_dropped,
        milliseconds(behind)
    );
}
