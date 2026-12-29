//! Tests of the mixer and the audio engine (plan task E3).
//!
//! Nothing is ever played or recorded: the engine runs against outputs without a device, and the tests look at
//! the samples that a device would have got. Media is generated with the `ffmpeg` command-line tool into
//! `target/tmp/`; without `ffmpeg` the tests are skipped with a message.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cts_core::id::{ClipId, MediaId, SequenceId, TrackId};
use cts_core::model::{
    Clip, ClipContent, Fades, Mix, Project, Sequence, SequenceSettings, Speed, Timing, Track,
};
use cts_core::time::{FrameRate, Rational, Time, TimeRange};
use cts_engine::audio::mix::{AudioSources, AudioWarning, frames_in, mix_range};
use cts_engine::audio::output::{AudioOutput, Connection, NullOutput, OutputStream};
use cts_engine::audio::{AudioEngine, AudioError, AudioEvent};
use cts_engine::clock::{ClockReader, MasterClock};
use cts_engine::timeline::Timeline;
use cts_media::{AudioDecoder, FrameIndex};

// ---------------------------------------------------------------------------------------------------------
// Counting allocations made inside the audio callback
// ---------------------------------------------------------------------------------------------------------

struct CountingAllocator;

thread_local! {
    static IN_CALLBACK: Cell<bool> = const { Cell::new(false) };
}
static CALLBACK_ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

fn count() {
    if IN_CALLBACK.try_with(Cell::get).unwrap_or(false) {
        CALLBACK_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

// SAFETY: passes everything on to the system allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// ---------------------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------------------

fn tools_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|out| out.status.success())
    })
}

macro_rules! require_tools {
    () => {
        if !tools_available() {
            eprintln!("SKIPPED: this test needs `ffmpeg` on PATH to generate media");
            return;
        }
    };
}

/// The file `name`, generated with `ffmpeg <args> <output>` on first use. `args` is split at spaces.
fn fixture(name: &str, args: &str) -> PathBuf {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cts-engine-audio-fixtures-v1");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    if !path.exists() {
        let partial = dir.join(format!("partial-{name}"));
        let mut all: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-y"]
            .map(OsString::from)
            .to_vec();
        all.extend(args.split_whitespace().map(OsString::from));
        all.push(partial.clone().into_os_string());
        let output = Command::new("ffmpeg").args(&all).output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "ffmpeg {all:?} failed:\n{errors}");
        std::fs::rename(&partial, &path).unwrap();
    }
    path
}

/// 20 s of a rising tone, so every moment sounds different. The right channel is half as loud.
fn chirp() -> PathBuf {
    fixture(
        "chirp.wav",
        "-f lavfi -i aevalsrc=0.5*sin(2*PI*(200*t+10*t*t))|0.25*sin(2*PI*(200*t+10*t*t)):s=48000:d=20 \
         -c:a pcm_f32le",
    )
}

/// One white frame and a 100 ms beep at every whole second (as in spike S3).
fn flash_beep(seconds: u32) -> PathBuf {
    let beep = r"if(lt(mod(t\,1)\,0.1)\,0.25*sin(2*PI*1000*t)\,0)";
    fixture(
        &format!("flashbeep-{seconds}.mp4"),
        &format!(
            "-f lavfi -i color=c=black:s=320x180:r=30:d={seconds},format=yuv420p,\
             drawbox=c=white:t=fill:enable=eq(mod(n\\,30)\\,0) \
             -f lavfi -i aevalsrc={beep}|{beep}:s=48000:d={seconds} \
             -c:v libx264 -preset veryfast -bf 3 -g 60 -c:a aac -b:a 128k"
        ),
    )
}

// ---------------------------------------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------------------------------------

const MEDIA: MediaId = MediaId::from_u64(1);
const A1: TrackId = TrackId::from_u64(11);
const A2: TrackId = TrackId::from_u64(12);

fn secs(seconds: f64) -> Time {
    // Test values are exact in 1/1000 s.
    let ms = (seconds * 1000.0).round() as i64;
    Time::from_ticks(ms * (Time::TICKS_PER_SECOND / 1000))
}

fn samples(n: i64) -> Time {
    Time::from_ticks(n * (Time::TICKS_PER_SECOND / 48_000))
}

fn range(from: Time, to: Time) -> TimeRange {
    TimeRange::new(from, to).unwrap()
}

fn clip(id: u64, track: TrackId, start: Time, duration: Time, source_in: Time) -> Clip {
    Clip {
        id: ClipId::from_u64(id),
        track,
        start,
        duration,
        link: None,
        content: ClipContent::Audio {
            media: MEDIA,
            stream: 0,
            mix: Mix::default(),
        },
        timing: Timing::Play {
            source_in,
            speed: Speed::default(),
            repeat: None,
        },
        fades: Fades::default(),
        effects: Vec::new(),
    }
}

fn mix_of(clip: &mut Clip) -> &mut Mix {
    match &mut clip.content {
        ClipContent::Audio { mix, .. } => mix,
        _ => unreachable!(),
    }
}

fn project(clips: Vec<Clip>) -> Project {
    let mut project = Project::new("test");
    let id = SequenceId::from_u64(10);
    project.sequences.insert(
        id,
        Sequence {
            id,
            name: "Main".into(),
            settings: SequenceSettings {
                width: 320,
                height: 180,
                frame_rate: FrameRate::from_integer(30).unwrap(),
                sample_rate: 48_000,
                background: Default::default(),
            },
            video_tracks: Vec::new(),
            audio_tracks: vec![Track::new(A1), Track::new(A2)],
            clips: clips.into_iter().map(|clip| (clip.id, clip)).collect(),
            transitions: Default::default(),
        },
    );
    project
}

fn paths(path: &Path) -> Arc<HashMap<MediaId, PathBuf>> {
    Arc::new(HashMap::from([(MEDIA, path.to_owned())]))
}

fn timeline(project: Project, path: &Path) -> Timeline {
    Timeline {
        project: Arc::new(project),
        revision: 0,
        media_paths: paths(path),
        cache_dir: None,
    }
}

fn mix(project: &Project, path: &Path, range: TimeRange) -> Vec<f32> {
    let mut sources = AudioSources::new(paths(path));
    let mut out = vec![9.0; frames_in(range) * 2];
    mix_range(project, range, &mut sources, &mut out);
    assert_eq!(sources.take_warnings(), []);
    out
}

/// `count` frames of the file from sample `first` on, straight from the decoder.
fn decode(path: &Path, first: i64, count: usize) -> Vec<f32> {
    let info = cts_media::probe(path).unwrap();
    let mut decoder = AudioDecoder::open(path, info.audio[0].stream_index).unwrap();
    decoder.seek(samples(first)).unwrap();
    let mut out = vec![0.0; count * 2];
    let mut filled = 0;
    while let Ok(n @ 1..) = decoder.read(&mut out[filled..]) {
        filled += n;
    }
    out
}

fn is_silent(sound: &[f32]) -> bool {
    sound.iter().all(|v| *v == 0.0)
}

// ---------------------------------------------------------------------------------------------------------
// The mixer
// ---------------------------------------------------------------------------------------------------------

#[test]
fn clips_play_their_part_of_the_source_and_gaps_are_silent() {
    require_tools!();
    let path = chirp();
    let project = project(vec![
        clip(1, A1, secs(0.5), secs(1.0), secs(3.0)),
        // A detached audio clip on another track, after a gap.
        clip(2, A2, secs(2.0), secs(1.0), secs(7.25)),
    ]);
    let out = mix(&project, &path, range(Time::ZERO, secs(3.5)));
    assert_eq!(out.len(), 168_000 * 2);
    assert!(is_silent(&out[..48_000]));
    assert_eq!(out[48_000..144_000], decode(&path, 144_000, 48_000));
    assert!(is_silent(&out[144_000..192_000]));
    assert_eq!(out[192_000..288_000], decode(&path, 348_000, 48_000));
    assert!(is_silent(&out[288_000..]));
}

#[test]
fn the_mix_does_not_depend_on_the_block_size() {
    require_tools!();
    let path = flash_beep(5);
    let mut faded = clip(2, A2, samples(12_345), secs(2.0), secs(0.95));
    faded.fades = Fades {
        fade_in: secs(0.3),
        fade_out: secs(0.4),
    };
    mix_of(&mut faded).volume = 0.7;
    // An NTSC frame time, which lies between two samples.
    let ntsc = Time::from_frame(31, FrameRate::from_fraction(30_000, 1001).unwrap()).unwrap();
    let mut slow = clip(3, A2, secs(2.6), secs(1.0), secs(1.0));
    slow.timing = Timing::Play {
        source_in: secs(1.0),
        speed: Speed {
            rate: Rational::new(2, 3),
            reverse: true,
        },
        repeat: None,
    };
    let project = project(vec![clip(1, A1, ntsc, secs(2.0), secs(0.98)), faded, slow]);
    let whole = mix(&project, &path, range(Time::ZERO, secs(4.0)));
    assert!(!is_silent(&whole));

    for block in [1, 333, 1601, 48_000] {
        let mut sources = AudioSources::new(paths(&path));
        let mut out = Vec::new();
        let mut from = 0;
        while from < 192_000 {
            let part = range(samples(from), samples((from + block).min(192_000)));
            let at = out.len();
            out.resize(at + 2 * frames_in(part), 9.0);
            mix_range(&project, part, &mut sources, &mut out[at..]);
            from += block;
        }
        assert!(out == whole, "blocks of {block} frames differ");
    }
}

#[test]
fn ranges_between_samples_fit_together() {
    let rate = FrameRate::from_fraction(30_000, 1001).unwrap();
    let frame = |n| Time::from_frame(n, rate).unwrap();
    let sum: usize = (0..300)
        .map(|n| frames_in(range(frame(n), frame(n + 1))))
        .sum();
    assert_eq!(sum, frames_in(range(frame(0), frame(300))));
    assert_eq!(sum, 480_480);
}

#[test]
fn a_split_clip_sounds_like_the_whole_clip() {
    require_tools!();
    let path = flash_beep(5);
    let whole = clip(1, A1, secs(0.2), secs(3.0), secs(0.1));
    // Off the sample grid, in the middle of a beep.
    let cut = secs(1.95).checked_add(Time::from_ticks(1234)).unwrap();
    let (left_timing, right_timing) = whole.split_timing(cut).unwrap();
    let (mut left, mut right) = (whole.clone(), whole.clone());
    left.duration = cut.checked_sub(whole.start).unwrap();
    left.timing = left_timing;
    right.id = ClipId::from_u64(2);
    right.start = cut;
    right.duration = secs(3.2).checked_sub(cut).unwrap();
    right.timing = right_timing;
    let all = range(Time::ZERO, secs(4.0));
    let expected = mix(&project(vec![whole]), &path, all);
    assert!(mix(&project(vec![left, right]), &path, all) == expected);
}

#[test]
fn mute_disabled_tracks_volume_fades_and_the_limit() {
    require_tools!();
    let path = chirp();
    let all = range(Time::ZERO, secs(1.0));
    let plain = clip(1, A1, Time::ZERO, secs(1.0), secs(2.0));
    let source = decode(&path, 96_000, 48_000);

    let mut muted = plain.clone();
    mix_of(&mut muted).muted = true;
    assert!(is_silent(&mix(&project(vec![muted]), &path, all)));

    let mut disabled = project(vec![plain.clone()]);
    for sequence in disabled.sequences.values_mut() {
        sequence.audio_tracks[0].enabled = false;
    }
    assert!(is_silent(&mix(&disabled, &path, all)));

    let mut faded = plain.clone();
    mix_of(&mut faded).volume = 0.5;
    faded.fades.fade_in = secs(0.5);
    let out = mix(&project(vec![faded]), &path, all);
    for n in 0..48_000 {
        let gain = 0.5 * (n as f32 / 24_000.0).min(1.0);
        let expected = source[2 * n] * gain;
        assert!((out[2 * n] - expected).abs() < 1e-6, "sample {n}");
    }

    let mut loud = plain.clone();
    mix_of(&mut loud).volume = 3.0;
    let mut other = plain;
    (other.id, other.track) = (ClipId::from_u64(2), A2);
    let out = mix(&project(vec![loud, other]), &path, all);
    for (out, source) in out.iter().zip(&source) {
        assert!((out - (source * 4.0).clamp(-1.0, 1.0)).abs() < 1e-6);
    }
    assert!(out.contains(&1.0) && out.contains(&-1.0));
}

#[test]
fn sound_that_starts_late_in_its_file_stays_in_sync() {
    require_tools!();
    // The beep belongs to the flash frames; here the sound stream starts 1.5 s into the file.
    let path = fixture(
        "late-audio.mp4",
        "-f lavfi -i color=c=black:s=64x64:r=30:d=4 -itsoffset 1.5 \
         -f lavfi -i aevalsrc=0.5*sin(2*PI*1000*t):s=48000:d=2 -c:v libx264 -c:a aac",
    );
    let info = cts_media::probe(&path).unwrap();
    let decoder = AudioDecoder::open(&path, info.audio[0].stream_index).unwrap();
    // AAC's priming samples (1024) come before the sound here.
    assert!(decoder.start() > secs(1.47) && decoder.start() <= secs(1.5));
    let project = project(vec![clip(1, A1, secs(1.0), secs(3.0), secs(1.0))]);
    let out = mix(&project, &path, range(Time::ZERO, secs(4.0)));
    // Quieter sound just before is the encoder's pre-echo, which ffmpeg decodes at the same place.
    let first = out.iter().position(|v| v.abs() > 0.2).unwrap() / 2;
    // Timeline 1.5 s is source 1.5 s.
    assert!((72_000..72_010).contains(&first), "starts at {first}");
}

#[test]
fn reverse_and_double_speed() {
    require_tools!();
    let path = chirp();
    let source = decode(&path, 48_000, 48_000);
    let with = |rate: i64, reverse: bool, seconds: f64| {
        let mut clip = clip(1, A1, Time::ZERO, secs(seconds), secs(1.0));
        clip.timing = Timing::Play {
            source_in: secs(1.0),
            speed: Speed {
                rate: Rational::from_integer(rate),
                reverse,
            },
            repeat: None,
        };
        mix(
            &project(vec![clip]),
            &path,
            range(Time::ZERO, secs(seconds)),
        )
    };
    let backwards = with(1, true, 1.0);
    let double = with(2, false, 0.5);
    for n in 0..48_000 {
        assert_eq!(backwards[2 * n], source[2 * (47_999 - n)], "sample {n}");
    }
    for n in 0..24_000 {
        assert_eq!(double[2 * n], source[4 * n], "sample {n}");
    }
}

#[test]
fn unreadable_media_is_silent_and_reported_once() {
    require_tools!();
    let path = chirp();
    let broken = path.with_file_name("broken.wav");
    std::fs::write(&broken, "this is not sound").unwrap();
    let clips = |stream| {
        let mut clip = clip(1, A1, Time::ZERO, secs(1.0), Time::ZERO);
        if let ClipContent::Audio { stream: s, .. } = &mut clip.content {
            *s = stream;
        }
        project(vec![clip])
    };
    let run = |project: &Project, paths| {
        let mut sources = AudioSources::new(paths);
        let mut out = vec![9.0; 1000];
        for start in 0..20 {
            let part = range(samples(start * 500), samples(start * 500 + 500));
            mix_range(project, part, &mut sources, &mut out);
            assert!(is_silent(&out));
        }
        sources.take_warnings()
    };
    let missing = AudioWarning::MissingFile { media: MEDIA };
    for paths in [Arc::default(), paths(Path::new("/nonexistent/clip.mp4"))] {
        assert_eq!(run(&clips(0), paths), std::slice::from_ref(&missing));
    }
    let no_stream = AudioWarning::MissingStream {
        media: MEDIA,
        stream: 7,
    };
    assert_eq!(run(&clips(7), paths(&path)), [no_stream]);
    let warnings = run(&clips(0), paths(&broken));
    assert!(matches!(&warnings[..], [AudioWarning::Unreadable { .. }]));
    // A clip that reaches before or past its source is silent there, without a warning.
    let outside = project(vec![clip(1, A1, Time::ZERO, secs(9.0), secs(-1.0))]);
    assert!(is_silent(&mix(
        &outside,
        &path,
        range(Time::ZERO, secs(1.0))
    )));
    let beyond = project(vec![clip(1, A1, Time::ZERO, secs(9.0), secs(19.0))]);
    assert!(is_silent(&mix(&beyond, &path, range(secs(1.0), secs(9.0)))));
}

// ---------------------------------------------------------------------------------------------------------
// The engine
// ---------------------------------------------------------------------------------------------------------

const BUFFER: usize = 1024;
const LATENCY: Duration = Duration::from_millis(85);

type Buffer = (Instant, Vec<f32>);

/// Everything the "device" got: the samples of each buffer and when its first one is heard.
#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<Buffer>>>);

impl Heard {
    fn output(&self) -> Box<NullOutput> {
        let heard = self.clone();
        Box::new(NullOutput::new(BUFFER, LATENCY).with_tap(move |sound, at| {
            heard.0.lock().unwrap().push((at, sound.to_vec()));
        }))
    }

    fn take(&self) -> Vec<Buffer> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

/// Left channel of all buffers in a row.
fn left(buffers: &[Buffer]) -> Vec<f32> {
    buffers
        .iter()
        .flat_map(|(_, sound)| sound.iter().step_by(2).copied())
        .collect()
}

/// Fails if two neighbouring samples are further apart than a tone of the test files can make them.
fn assert_no_clicks(buffers: &[Buffer]) {
    // The chirp reaches 600 Hz at 20 s: 0.5 * 2 pi * 600 / 48000 = 0.04 per sample.
    let sound = left(buffers);
    for (n, pair) in sound.windows(2).enumerate() {
        let jump = (pair[1] - pair[0]).abs();
        assert!(jump < 0.045, "click of {jump} at sample {n}");
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        sleep(Duration::from_millis(1));
    }
}

fn no_events(event: AudioEvent) {
    panic!("unexpected event {event:?}");
}

fn chirp_timeline() -> Timeline {
    timeline(
        project(vec![clip(1, A1, Time::ZERO, secs(20.0), Time::ZERO)]),
        &chirp(),
    )
}

/// Compares the buffers with what the project sounds like at the position the clock gives for them. Buffers
/// that contain a fade or silence are left out; returns how many were compared.
fn assert_sound_matches_clock(
    buffers: &[Buffer],
    reader: &dyn ClockReader,
    timeline: &Timeline,
) -> usize {
    let mut sources = AudioSources::new(Arc::clone(&timeline.media_paths));
    let mut expected = vec![0.0; BUFFER * 2];
    let mut compared = 0;
    for (at, sound) in buffers {
        let ticks = reader.position_at(*at).ticks();
        let first = (ticks + samples(1).ticks() / 2).div_euclid(samples(1).ticks());
        let part = range(samples(first), samples(first + BUFFER as i64));
        mix_range(&timeline.project, part, &mut sources, &mut expected);
        assert!(*sound == expected, "wrong sound at sample {first}");
        compared += 1;
    }
    compared
}

#[test]
fn the_clock_matches_the_sound_and_nothing_breaks_off() {
    require_tools!();
    let (heard, timeline) = (Heard::default(), chirp_timeline());
    let mut engine = AudioEngine::new(heard.output(), timeline.clone(), no_events).unwrap();
    let reader = engine.reader();
    engine.seek(secs(2.0), 5);
    assert_eq!(
        (reader.position_at(Instant::now()), reader.generation()),
        (secs(2.0), 5)
    );
    assert!(!reader.is_playing());
    wait_until("ready", || engine.is_ready());
    engine.play();
    assert!(reader.is_playing());
    let started = Instant::now();
    let mut last = secs(2.0);
    let mut compared = 0;
    for _ in 0..100 {
        sleep(Duration::from_millis(10));
        let now = reader.position_at(Instant::now());
        assert!(now >= last, "the clock went backwards");
        last = now;
        // The newest buffers, while the clock's anchor is close by. The first 5 ms fade in.
        let mut buffers = heard.take();
        buffers.retain(|(at, _)| reader.position_at(*at) > secs(2.1));
        compared += assert_sound_matches_clock(&buffers, &*reader, &timeline);
    }
    assert!(compared > 20, "only {compared} buffers compared");
    let heard_for = last.checked_sub(secs(2.0)).unwrap().as_seconds_f64();
    let behind = started.elapsed().as_secs_f64() - heard_for;
    // Two device latencies at most: waiting for the first callback, then for its sound.
    assert!((0.0..0.25).contains(&behind), "{behind} s behind");
    assert_eq!(engine.stats().underruns, 0);
    assert!(engine.stats().latency > Duration::from_millis(40));
}

#[test]
fn pause_fades_out_and_resume_goes_on_at_the_same_sample() {
    require_tools!();
    let (heard, timeline) = (Heard::default(), chirp_timeline());
    let mut engine = AudioEngine::new(heard.output(), timeline.clone(), no_events).unwrap();
    let reader = engine.reader();
    engine.seek(secs(1.0), 1);
    engine.play();
    // Longer than the linger time in the second round, so the stream really stops.
    for pause in [200, 900] {
        sleep(Duration::from_millis(400));
        engine.pause();
        // The clock runs until the fade-out has been heard, then stands still.
        wait_until("the end of the fade", || !reader.is_playing());
        let frozen = reader.position_at(Instant::now());
        sleep(Duration::from_millis(pause));
        assert_eq!(reader.position_at(Instant::now()), frozen);
        engine.play();
    }
    sleep(Duration::from_millis(400));
    engine.pause();
    wait_until("the end of the fade", || !reader.is_playing());
    let end = reader.position_at(Instant::now());
    drop(engine);

    let buffers = heard.take();
    assert_no_clicks(&buffers);
    // Without the silence, the sound is the chirp from 1 s on, unbroken: nothing lost, nothing twice.
    let sound = left(&buffers);
    let expected = mix(&timeline.project, &chirp(), range(secs(1.0), end));
    let mut position = 0;
    let mut n = 0;
    let mut checked = 0;
    while n < sound.len() {
        if sound[n] == 0.0 {
            n += 1;
            continue;
        }
        // One stretch between two pauses.
        let from = n;
        while n < sound.len() && !sound[n..].iter().take(64).all(|v| *v == 0.0) {
            n += 1;
        }
        // The chirp starts a stretch with a faded sample that can be 0: allow for a few samples.
        let length = (n - from) as i64;
        let matches = |shift: i64| {
            (400..length - 400).all(|i| {
                expected.get(2 * (position + shift + i) as usize) == Some(&sound[from + i as usize])
            })
        };
        let shift = (0..8).find(|shift| matches(*shift));
        let shift = shift.unwrap_or_else(|| panic!("other sound at chirp sample {position}"));
        position += shift + length;
        checked += 1;
    }
    assert_eq!(checked, 3);
    assert!((expected.len() as i64 / 2 - position).abs() < 8);
}

#[test]
fn seeking_during_playback_has_no_clicks_and_no_old_sound() {
    require_tools!();
    let (heard, timeline) = (Heard::default(), chirp_timeline());
    let mut engine = AudioEngine::new(heard.output(), timeline.clone(), no_events).unwrap();
    let reader = engine.reader();
    engine.play();
    sleep(Duration::from_millis(400));
    // A frame time between two samples: the clock must not show less, or the frame before would be drawn.
    let ntsc = FrameRate::from_fraction(30_000, 1001).unwrap();
    let target = Time::from_frame(301, ntsc).unwrap();
    for i in 0..50u32 {
        engine.seek(secs(f64::from(i) / 10.0), u64::from(i));
    }
    engine.seek(target, 99);
    assert_eq!(reader.position_at(Instant::now()), target);
    assert_eq!(reader.generation(), 99);
    assert!(!reader.is_playing());
    wait_until("ready", || engine.is_ready());
    assert_eq!(
        reader.position_at(Instant::now() + Duration::from_secs(1)),
        target
    );
    engine.play();
    assert_eq!(reader.position_at(Instant::now()), target);
    wait_until("motion", || reader.position_at(Instant::now()) > target);
    let mut all = heard.take();
    sleep(Duration::from_millis(300));
    let new = heard.take();
    assert!(assert_sound_matches_clock(&new, &*reader, &timeline) > 5);
    all.extend(new);
    assert_no_clicks(&all);
    assert_eq!(engine.stats().underruns, 0);
}

#[test]
fn edits_are_heard_soon_without_a_click_or_a_stop() {
    require_tools!();
    let (heard, plain) = (Heard::default(), chirp_timeline());
    let with_volume = |volume: f32, revision: u64| {
        let mut project = (*plain.project).clone();
        for clip in project
            .sequences
            .values_mut()
            .flat_map(|s| s.clips.values_mut())
        {
            mix_of(clip).volume = volume;
        }
        Timeline {
            project: Arc::new(project),
            revision,
            ..plain.clone()
        }
    };
    let mut engine = AudioEngine::new(heard.output(), plain.clone(), no_events).unwrap();
    let reader = engine.reader();
    engine.play();
    sleep(Duration::from_millis(500));
    let mut all = heard.take();

    let edited = Instant::now();
    engine.set_timeline(with_volume(0.0, 1));
    sleep(Duration::from_millis(400));
    let after = heard.take();
    let silent_from = after.iter().find(|(_, sound)| is_silent(sound)).unwrap().0;
    let delay = silent_from.saturating_duration_since(edited);
    println!("edit heard after {delay:?} (device latency {LATENCY:?})");
    assert!(delay < Duration::from_millis(250), "took {delay:?}");
    all.extend(after);

    // A dragged slider: every step replaces the one before, but they must not hold each other up.
    for step in 1..=30 {
        engine.set_timeline(with_volume(step as f32 / 30.0, 1 + step));
        sleep(Duration::from_millis(16));
    }
    let during = heard.take();
    assert!(!is_silent(&during.last().unwrap().1));
    all.extend(during);
    sleep(Duration::from_millis(300));
    all.extend(heard.take());
    sleep(Duration::from_millis(200));
    let last = heard.take();
    assert!(assert_sound_matches_clock(&last, &*reader, &plain) > 3);
    all.extend(last);
    assert_no_clicks(&all);
    assert_eq!(engine.stats().underruns, 0);

    // An edit while paused: not a moment of the old sound after playing on.
    engine.pause();
    wait_until("the end of the fade", || !reader.is_playing());
    engine.set_timeline(with_volume(0.0, 99));
    engine.play();
    heard.take();
    sleep(Duration::from_millis(300));
    assert!(is_silent(&left(&heard.take())));
    assert!(reader.is_playing());
}

/// Counts what `Renderer::render` allocates and frees. Runs as fast as asked, in real time otherwise.
struct WatchedOutput;

struct WatchedStream(mpsc::Sender<bool>);

impl AudioOutput for WatchedOutput {
    fn open(
        &mut self,
        connect: &mut dyn FnMut() -> Connection,
    ) -> Result<Box<dyn OutputStream>, AudioError> {
        let mut renderer = connect().renderer;
        let (sender, inbox) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0.0; 512];
            let mut running = false;
            loop {
                match inbox.recv_timeout(Duration::from_millis(5)) {
                    Ok(run) => running = run,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                if running {
                    IN_CALLBACK.set(true);
                    renderer.render(&mut buffer, Instant::now());
                    IN_CALLBACK.set(false);
                }
            }
        });
        Ok(Box::new(WatchedStream(sender)))
    }
}

impl OutputStream for WatchedStream {
    fn start(&mut self) -> Result<(), AudioError> {
        self.0
            .send(true)
            .map_err(|e| AudioError::Stream(e.to_string()))
    }
    fn stop(&mut self) -> Result<(), AudioError> {
        self.0
            .send(false)
            .map_err(|e| AudioError::Stream(e.to_string()))
    }
}

#[test]
fn the_callback_never_allocates_or_frees() {
    require_tools!();
    let timeline = chirp_timeline();
    let mut engine =
        AudioEngine::new(Box::new(WatchedOutput), timeline.clone(), no_events).unwrap();
    let reader = engine.reader();
    for round in 0..10 {
        engine.seek(secs(f64::from(round)), 0);
        engine.play();
        wait_until("motion", || {
            reader.position_at(Instant::now()) > secs(f64::from(round) + 0.02)
        });
        engine.set_timeline(timeline.clone());
        sleep(Duration::from_millis(100));
        engine.pause();
        engine.play();
        sleep(Duration::from_millis(50));
    }
    assert_eq!(CALLBACK_ALLOCATIONS.load(Ordering::Relaxed), 0);
}

/// Opens as often as `streams` says. Its streams report their death `after` the start, if that is given;
/// otherwise they never ask for sound.
struct FailingOutput {
    streams: u32,
    after: Option<Duration>,
}

struct FailingStream(Option<Box<dyn OutputStream>>, Option<Duration>, Connection);

impl AudioOutput for FailingOutput {
    fn open(
        &mut self,
        connect: &mut dyn FnMut() -> Connection,
    ) -> Result<Box<dyn OutputStream>, AudioError> {
        if self.streams == 0 {
            return Err(AudioError::NoOutput("none left".into()));
        }
        self.streams -= 1;
        let connection = connect();
        if self.streams == 0 && self.after.is_some() {
            // The last one works.
            let mut working = Some(connection);
            let stream = NullOutput::new(BUFFER, LATENCY).open(&mut || working.take().unwrap())?;
            return Ok(stream);
        }
        Ok(Box::new(FailingStream(None, self.after, connection)))
    }
}

impl OutputStream for FailingStream {
    fn start(&mut self) -> Result<(), AudioError> {
        if let Some(after) = self.1 {
            let errors = self.2.errors.clone();
            std::thread::spawn(move || {
                sleep(after);
                errors.stream_lost("unplugged".into());
            });
        }
        assert!(self.0.is_none());
        Ok(())
    }
    fn stop(&mut self) -> Result<(), AudioError> {
        Ok(())
    }
}

#[test]
fn without_a_device_creating_the_engine_fails() {
    let nothing = timeline(project(Vec::new()), Path::new("/nonexistent"));
    let output = FailingOutput {
        streams: 0,
        after: None,
    };
    let result = AudioEngine::new(Box::new(output), nothing, no_events);
    assert!(matches!(result.err(), Some(AudioError::NoOutput(_))));
}

#[test]
fn a_lost_device_is_reopened() {
    let nothing = timeline(project(Vec::new()), Path::new("/nonexistent"));
    let output = FailingOutput {
        streams: 2,
        after: Some(Duration::from_millis(100)),
    };
    let mut engine = AudioEngine::new(Box::new(output), nothing, no_events).unwrap();
    let reader = engine.reader();
    engine.seek(secs(3.0), 1);
    engine.play();
    wait_until("motion on the second stream", || {
        reader.position_at(Instant::now()) > secs(3.1)
    });
}

#[test]
#[ignore = "waits 6 s for the watchdog"]
fn a_device_that_never_asks_for_sound_is_reported() {
    let nothing = timeline(project(Vec::new()), Path::new("/nonexistent"));
    let output = FailingOutput {
        streams: 2,
        after: None,
    };
    let (events, inbox) = mpsc::channel();
    let mut engine = AudioEngine::new(Box::new(output), nothing, move |event| {
        events.send(event).unwrap();
    })
    .unwrap();
    engine.seek(secs(3.0), 1);
    engine.play();
    let event = inbox.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(event, AudioEvent::OutputFailed(_)));
    let reader = engine.reader();
    assert!(!reader.is_playing());
    assert_eq!(reader.position_at(Instant::now()), secs(3.0));
}

#[test]
fn a_missing_file_is_reported_and_time_goes_on() {
    let missing = timeline(
        project(vec![clip(1, A1, Time::ZERO, secs(5.0), Time::ZERO)]),
        Path::new("/nonexistent"),
    );
    let (events, inbox) = mpsc::channel();
    let mut engine = AudioEngine::new(Heard::default().output(), missing, move |event| {
        events.send(event).unwrap();
    })
    .unwrap();
    let reader = engine.reader();
    engine.play();
    wait_until("motion", || reader.position_at(Instant::now()) > secs(0.2));
    let events: Vec<AudioEvent> = inbox.try_iter().collect();
    let missing = AudioWarning::MissingFile { media: MEDIA };
    assert_eq!(events, [AudioEvent::Warning(missing)]);
}

/// The flash+beep test of spike S3: a "screen" with 60 Hz picks frames by the clock while the null output
/// says when each beep is heard. Returns the offset of every flash from its beep in milliseconds (positive =
/// picture late).
fn flash_beep_offsets(seconds: u32) -> Vec<f64> {
    let path = flash_beep(seconds);
    let index = FrameIndex::build(&path, 0).unwrap();
    let project = project(vec![clip(
        1,
        A1,
        Time::ZERO,
        secs(f64::from(seconds)),
        Time::ZERO,
    )]);
    let heard = Heard::default();
    let mut engine = AudioEngine::new(heard.output(), timeline(project, &path), no_events).unwrap();
    let reader = engine.reader();
    engine.seek(Time::ZERO, 1);
    wait_until("ready", || engine.is_ready());
    engine.play();

    let mut flashes: Vec<Instant> = Vec::new();
    let mut shown = None;
    let mut tick = Instant::now();
    loop {
        tick += Duration::from_nanos(16_666_667);
        sleep(tick.saturating_duration_since(Instant::now()));
        // What a 60 Hz screen shows from `tick` on.
        let position = reader.position_at(tick);
        if position >= secs(f64::from(seconds) - 0.1) {
            break;
        }
        let frame = index.frame_at(position).unwrap();
        if shown != Some(frame) && frame.is_multiple_of(30) {
            flashes.push(tick);
        }
        shown = Some(frame);
    }
    assert_eq!(engine.stats().underruns, 0);
    drop(engine);

    let mut beeps: Vec<Instant> = Vec::new();
    let mut quiet = 48_000;
    for (at, sound) in heard.take() {
        for (n, frame) in sound.chunks_exact(2).enumerate() {
            if frame[0].abs() > 0.02 {
                if quiet > 4_800 {
                    beeps.push(at + Duration::from_nanos(n as u64 * 1_000_000_000 / 48_000));
                }
                quiet = 0;
            } else {
                quiet += 1;
            }
        }
    }
    assert_eq!(beeps.len(), seconds as usize, "beeps heard");
    assert_eq!(flashes.len(), seconds as usize, "flashes shown");
    // The first frame stands on screen before the sound begins; that is no offset (spike S3).
    let offsets = flashes.iter().zip(&beeps).skip(1).map(|(flash, beep)| {
        let late = flash.saturating_duration_since(*beep).as_secs_f64();
        let early = beep.saturating_duration_since(*flash).as_secs_f64();
        (late - early) * 1000.0
    });
    offsets.collect()
}

fn check_sync(seconds: u32) {
    let offsets = flash_beep_offsets(seconds);
    let min = offsets.iter().copied().fold(f64::INFINITY, f64::min);
    let max = offsets.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    println!(
        "{} beeps, picture late by {min:.2} to {max:.2} ms",
        offsets.len()
    );
    assert!(min > -40.0 && max < 40.0, "{offsets:?}");
}

#[test]
fn flash_and_beep_stay_together_for_5_s() {
    require_tools!();
    check_sync(5);
}

#[test]
#[ignore = "takes a minute; the 5 s version runs always"]
fn flash_and_beep_stay_together_for_60_s() {
    require_tools!();
    check_sync(60);
}

/// The real output code against a PipeWire server without any device. Runs only when the environment points
/// to such a private server, so it can never reach the speakers.
#[test]
#[ignore = "needs a private PipeWire server, see the guard below"]
fn cpal_output_on_a_private_pipewire_server() {
    let dir = |name| std::env::var(name).unwrap_or_default();
    let (runtime, pipewire) = (dir("XDG_RUNTIME_DIR"), dir("PIPEWIRE_RUNTIME_DIR"));
    if std::env::var_os("CTS_PRIVATE_PIPEWIRE").is_none()
        || runtime.is_empty()
        || runtime != pipewire
        || runtime.starts_with("/run/")
        || dir("ALSA_CONFIG_PATH") != "/dev/null"
        || !Path::new(&pipewire).join("pipewire-0").exists()
    {
        eprintln!("SKIPPED: no private PipeWire server");
        return;
    }
    let timeline = chirp_timeline();
    let output = Box::new(cts_engine::audio::output::CpalOutput::new());
    let mut engine = AudioEngine::new(output, timeline, |event| println!("{event:?}")).unwrap();
    let reader = engine.reader();
    engine.seek(secs(2.0), 1);
    engine.play();
    for pause in [100, 1500] {
        let begun = Instant::now();
        let from = reader.position_at(begun);
        wait_until("motion", || {
            reader.position_at(Instant::now()) > from.checked_add(secs(0.5)).unwrap()
        });
        println!("0.5 s played after {:?}", begun.elapsed());
        let mut largest: f64 = 0.0;
        let (t0, p0) = (Instant::now(), reader.position_at(Instant::now()));
        for _ in 0..200 {
            sleep(Duration::from_millis(5));
            let now = Instant::now();
            let moved = reader.position_at(now).checked_sub(p0).unwrap();
            let error = moved.as_seconds_f64() - (now - t0).as_secs_f64();
            largest = largest.max(error.abs());
        }
        println!(
            "clock within {:.3} ms, {:?}",
            largest * 1000.0,
            engine.stats()
        );
        assert!(largest < 0.005);
        engine.pause();
        wait_until("the end of the fade", || !reader.is_playing());
        sleep(Duration::from_millis(pause));
        engine.play();
    }
    assert_eq!(engine.stats().underruns, 0);
}
