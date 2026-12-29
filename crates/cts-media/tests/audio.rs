//! Tests of the audio decoder (plan task M3) against generated files.
//!
//! The files are generated with the `ffmpeg` command-line tool on first use, into Cargo's temporary folder
//! for integration tests (`target/tmp/`, never committed). The helpers at the top mirror those of
//! `tests/media.rs`; every test is skipped, with a message, when `ffmpeg` is not on `PATH`.
//!
//! All checks are numeric. Nothing is played or recorded.

use std::f64::consts::PI;
use std::ffi::{OsStr, OsString};
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use cts_core::time::Time;
use cts_media::audio::{OUTPUT_CHANNELS, OUTPUT_RATE};
use cts_media::{AudioDecoder, MediaError, probe};

// ---------------------------------------------------------------------------------------------------------
// Helpers: tools and fixtures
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

/// Returns early from a test (as a skip) when `ffmpeg` is missing.
macro_rules! require_tools {
    () => {
        if !tools_available() {
            eprintln!("SKIPPED: this test needs `ffmpeg` on PATH to generate media");
            return;
        }
    };
}

fn run<S: AsRef<OsStr> + Debug>(program: &str, args: &[S]) {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|err| panic!("cannot run {program}: {err}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Folder for generated media. Bump the version when a recipe changes, so old files aren't reused.
fn fixture_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cts-media-audio-fixtures-v1");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The file `name` in the fixture folder, generated with `ffmpeg <args> <output>` if it doesn't exist yet.
/// `args` is split at spaces (no shell, so no quoting). Written under a temporary name and renamed, so an
/// interrupted run never leaves half a file.
fn fixture(name: &str, args: &str) -> PathBuf {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = fixture_dir().join(name);
    if !path.exists() {
        let partial = fixture_dir().join(format!("partial-{name}"));
        let mut all_args: Vec<OsString> = "-hide_banner -loglevel error -y"
            .split_whitespace()
            .map(OsString::from)
            .collect();
        all_args.extend(args.split_whitespace().map(OsString::from));
        all_args.push(partial.clone().into_os_string());
        run("ffmpeg", &all_args);
        std::fs::rename(&partial, &path).unwrap();
    }
    path
}

/// Left channel amplitude of the test tones; the right channel is half as loud, to catch swapped channels.
const AMPLITUDE: f64 = 0.5;
const TONE_HZ: f64 = 1000.0;

/// `ffmpeg` input arguments for 3 s of a stereo 1 kHz tone at `rate`, computed per sample (exact phase).
fn tone_source(rate: u32) -> String {
    format!("-f lavfi -i aevalsrc=0.5*sin(2*PI*1000*t)|0.25*sin(2*PI*1000*t):s={rate}:d=3:c=stereo")
}

/// The tone's left channel at output sample `n` (48 kHz) of a source that starts `delay` output samples
/// late, as it should come out of the decoder.
fn ideal_tone(n: i64, delay: f64) -> f64 {
    AMPLITUDE * (2.0 * PI * TONE_HZ * (n as f64 - delay) / f64::from(OUTPUT_RATE)).sin()
}

/// `ffmpeg` input arguments for 3 s of a mono chirp (200 Hz rising by 800 Hz per second). Unlike a steady
/// tone it never repeats, so comparing it with the ideal signal shows any time offset unambiguously.
fn chirp_source(rate: u32) -> String {
    format!("-f lavfi -i aevalsrc=0.5*sin(2*PI*(200*t+400*t*t)):s={rate}:d=3")
}

fn ideal_chirp(n: i64) -> f64 {
    let t = n as f64 / f64::from(OUTPUT_RATE);
    0.5 * (2.0 * PI * (200.0 * t + 400.0 * t * t)).sin()
}

/// One encoded format under test, with the accuracy it must reach.
struct Format {
    name: &'static str,
    /// File extension, which also selects the container.
    extension: &'static str,
    /// Source sample rate (44.1 kHz sources are resampled by the decoder).
    rate: u32,
    /// Encoder arguments.
    codec: &'static str,
    /// Largest allowed difference from the ideal tone right after a seek.
    tone_tolerance: f64,
    /// Largest allowed difference between audio read after a seek and the same audio read from the start.
    /// 0 (bit for bit) except for Opus, whose decoder state differs slightly after a jump.
    seek_tolerance: f32,
    /// Largest allowed difference (in output samples) between the total length and 3 s × 48000.
    length_tolerance: i64,
}

const FORMATS: &[Format] = &[
    Format {
        name: "wav-48k",
        extension: "wav",
        rate: 48_000,
        codec: "-c:a pcm_s16le",
        tone_tolerance: 1e-4,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
    Format {
        name: "wav-44k1",
        extension: "wav",
        rate: 44_100,
        codec: "-c:a pcm_s16le",
        tone_tolerance: 1e-4,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
    Format {
        name: "aac-mp4-48k",
        extension: "mp4",
        rate: 48_000,
        codec: "-c:a aac -b:a 192k",
        tone_tolerance: 2e-3,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
    Format {
        name: "aac-m4a-44k1",
        extension: "m4a",
        rate: 44_100,
        codec: "-c:a aac -b:a 192k",
        tone_tolerance: 2e-3,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
    Format {
        name: "mp3-44k1",
        extension: "mp3",
        rate: 44_100,
        codec: "-c:a libmp3lame -b:a 192k",
        tone_tolerance: 3e-2,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
    Format {
        name: "opus-ogg-48k",
        extension: "ogg",
        rate: 48_000,
        codec: "-c:a libopus -b:a 128k",
        tone_tolerance: 1e-2,
        seek_tolerance: 1e-6,
        length_tolerance: 0,
    },
    Format {
        name: "vorbis-ogg-44k1",
        extension: "ogg",
        rate: 44_100,
        codec: "-c:a libvorbis -q:a 6",
        tone_tolerance: 1e-2,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
    // Matroska and WebM store millisecond timestamps, which don't name a sample (see the decoder's
    // "coarse timestamps" note).
    Format {
        name: "aac-mkv-44k1",
        extension: "mkv",
        rate: 44_100,
        codec: "-c:a aac -b:a 192k",
        tone_tolerance: 2e-3,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
    Format {
        name: "opus-webm-48k",
        extension: "webm",
        rate: 48_000,
        codec: "-c:a libopus -b:a 128k",
        tone_tolerance: 1e-2,
        seek_tolerance: 2e-6,
        length_tolerance: 0,
    },
    Format {
        name: "vorbis-webm-44k1",
        extension: "webm",
        rate: 44_100,
        codec: "-c:a libvorbis -q:a 6",
        tone_tolerance: 1e-2,
        seek_tolerance: 0.0,
        length_tolerance: 0,
    },
];

fn tone_file(format: &Format) -> PathBuf {
    let name = format!("tone-{}.{}", format.name, format.extension);
    let args = format!(
        "{} -ar {} {}",
        tone_source(format.rate),
        format.rate,
        format.codec
    );
    fixture(&name, &args)
}

fn chirp_file(format: &Format) -> PathBuf {
    let name = format!("chirp-{}.{}", format.name, format.extension);
    let args = format!(
        "{} -ar {} {}",
        chirp_source(format.rate),
        format.rate,
        format.codec
    );
    fixture(&name, &args)
}

/// 3 s of H.264 video with B-frames plus the chirp as 48 kHz AAC: the audio is stream 1.
fn video_with_audio() -> PathBuf {
    let args = format!(
        "-f lavfi -i testsrc=s=160x96:r=30:d=3 {} -c:v libx264 -bf 2 -g 15 -pix_fmt yuv420p -c:a aac -b:a 192k",
        chirp_source(48_000)
    );
    fixture("video-chirp.mp4", &args)
}

/// The first (and only) audio stream of a file, found with the probe.
fn audio_stream(path: &Path) -> usize {
    probe(path).unwrap().audio[0].stream_index
}

/// Everything a decoder returns from its current position to the end, plus the output sample number of
/// the first frame.
struct Decoded {
    start: i64,
    /// Interleaved stereo.
    samples: Vec<f32>,
}

impl Decoded {
    fn frames(&self) -> i64 {
        (self.samples.len() / OUTPUT_CHANNELS) as i64
    }

    fn left(&self, frame: usize) -> f32 {
        self.samples[frame * OUTPUT_CHANNELS]
    }

    fn right(&self, frame: usize) -> f32 {
        self.samples[frame * OUTPUT_CHANNELS + 1]
    }
}

fn sample_number(time: Time) -> i64 {
    time.to_samples(OUTPUT_RATE).unwrap() as i64
}

fn read_to_end(decoder: &mut AudioDecoder) -> Decoded {
    read_at_most(decoder, usize::MAX)
}

fn read_at_most(decoder: &mut AudioDecoder, max_frames: usize) -> Decoded {
    let start = sample_number(decoder.position());
    let mut samples = Vec::new();
    let mut buffer = vec![0.0_f32; 4096];
    while samples.len() < max_frames.saturating_mul(OUTPUT_CHANNELS) {
        let count = decoder.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        samples.extend_from_slice(&buffer[..count]);
    }
    samples.truncate(max_frames.saturating_mul(OUTPUT_CHANNELS));
    Decoded { start, samples }
}

fn decode_file(path: &Path) -> Decoded {
    let mut decoder = AudioDecoder::open(path, audio_stream(path)).unwrap();
    read_to_end(&mut decoder)
}

fn millis(ms: i64) -> Time {
    Time::from_ticks(ms * (Time::TICKS_PER_SECOND / 1000))
}

/// Largest difference between the left channel and the ideal tone, and the largest jump between two
/// neighbouring left samples.
fn tone_error_and_largest_step(decoded: &Decoded, delay: f64) -> (f64, f64) {
    let mut error: f64 = 0.0;
    let mut step: f64 = 0.0;
    for frame in 0..decoded.frames() as usize {
        let expected = ideal_tone(decoded.start + frame as i64, delay);
        error = error.max((f64::from(decoded.left(frame)) - expected).abs());
        if frame > 0 {
            step = step.max(f64::from(decoded.left(frame) - decoded.left(frame - 1)).abs());
        }
    }
    (error, step)
}

/// The time offset, in output samples (with fractions), that best lines the decoded left channel up with
/// the ideal chirp, searched within `around ± max_lag`. Positive means the decoded audio is late.
fn chirp_offset(
    decoded: &Decoded,
    from_frame: usize,
    length: usize,
    around: i64,
    max_lag: i64,
) -> f64 {
    let score = |lag: i64| -> f64 {
        (from_frame..from_frame + length)
            .map(|frame| {
                f64::from(decoded.left(frame)) * ideal_chirp(decoded.start + frame as i64 - lag)
            })
            .sum()
    };
    let (best_lag, best) = (around - max_lag..=around + max_lag)
        .map(|lag| (lag, score(lag)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    // A parabola through the best score and its neighbours gives the fraction of a sample.
    let before = score(best_lag - 1);
    let after = score(best_lag + 1);
    let curvature = before - 2.0 * best + after;
    let fraction = if curvature == 0.0 {
        0.0
    } else {
        0.5 * (before - after) / curvature
    };
    best_lag as f64 + fraction
}

// ---------------------------------------------------------------------------------------------------------
// Done criteria: tone after a seek, total length, alignment per format
// ---------------------------------------------------------------------------------------------------------

/// The done criterion of M3: a 1 kHz tone read from 1.5 s continues the sine exactly (no click), for every
/// format. Also at output sample 59257 (1.23452 s), where the sine is not at a zero crossing and the time is
/// not a whole millisecond.
#[test]
fn tone_read_after_seek_continues_the_sine() {
    require_tools!();
    // The steepest a 0.5-amplitude 1 kHz sine gets between two 48 kHz samples.
    let largest_sine_step = AMPLITUDE * 2.0 * PI * TONE_HZ / f64::from(OUTPUT_RATE);
    for format in FORMATS {
        let path = tone_file(format);
        let mut decoder = AudioDecoder::open(&path, audio_stream(&path)).unwrap();
        for target in [
            millis(1_500),
            Time::from_samples(59_257, OUTPUT_RATE).unwrap(),
        ] {
            decoder.seek(target).unwrap();
            assert_eq!(decoder.position(), target, "{}", format.name);
            let decoded = read_at_most(&mut decoder, 960);
            assert_eq!(decoded.start, sample_number(target));
            assert_eq!(decoded.frames(), 960, "{}", format.name);
            let (error, step) = tone_error_and_largest_step(&decoded, 0.0);
            eprintln!(
                "{:16} seek {target}: first sample {:+.5} (ideal {:+.5}), max error {error:.2e}, max step {step:.4}",
                format.name,
                decoded.left(0),
                ideal_tone(decoded.start, 0.0)
            );
            assert!(
                error <= format.tone_tolerance,
                "{}: error {error} after seeking to {target}",
                format.name
            );
            assert!(
                step <= largest_sine_step + format.tone_tolerance,
                "{}: click (step {step}) after seeking to {target}",
                format.name
            );
            // The right channel is the same tone at half the level: channels are not swapped.
            let ratio = decoded.right(12) / decoded.left(12);
            assert!((ratio - 0.5).abs() < 0.05, "{}: ratio {ratio}", format.name);
        }
    }
}

/// Reading a whole file gives 3 s × 48000 frames, starting at the stream's first sample.
#[test]
fn total_length_is_duration_times_48000() {
    require_tools!();
    for format in FORMATS {
        let path = tone_file(format);
        let mut decoder = AudioDecoder::open(&path, audio_stream(&path)).unwrap();
        let start = sample_number(decoder.start());
        let decoded = read_to_end(&mut decoder);
        eprintln!(
            "{:16} starts at sample {start} ({}), {} frames (expected 144000)",
            format.name,
            decoder.start(),
            decoded.frames()
        );
        assert_eq!(decoded.start, start, "{}", format.name);
        assert!(
            (decoded.frames() - 144_000).abs() <= format.length_tolerance,
            "{}: {} frames",
            format.name,
            decoded.frames()
        );
        assert_eq!(decoder.read(&mut [0.0; 64]).unwrap(), 0, "stays at the end");
    }
}

/// The decoded audio sits at the right time: priming samples (AAC encoder delay, MP3 LAME delay, Opus
/// pre-skip) are removed and nothing is shifted. Measured against an ideal chirp, to a fraction of a
/// sample.
///
/// FFmpeg lets an MP3 stream start at 1105 / 44100 s (the LAME delay); that is source time 0 like any other
/// start of a file.
#[test]
fn decoded_audio_is_aligned_with_the_source() {
    require_tools!();
    for format in FORMATS {
        let path = chirp_file(format);
        let decoded = decode_file(&path);
        // A window in the middle of the file: from 1 s after its start, 0.1 s long.
        let offset = chirp_offset(&decoded, 48_000, 4_800, 0, 1_500);
        eprintln!("{:16} chirp offset {offset:+.3} samples", format.name);
        assert!(offset.abs() < 0.25, "{}: offset {offset}", format.name);
    }
}

// ---------------------------------------------------------------------------------------------------------
// Seeking
// ---------------------------------------------------------------------------------------------------------

/// After a seek, the audio is the same as when reading from the start up to that point (bit for bit, except
/// Opus).
///
/// Before the stream's first sample there is silence, except for the resampler's faint ringing just before
/// a 44.1 kHz stream starts: reading from the start begins after it.
#[test]
fn seek_gives_the_same_samples_as_reading_from_the_start() {
    require_tools!();
    for format in FORMATS {
        let path = tone_file(format);
        let reference = decode_file(&path);
        let mut decoder = AudioDecoder::open(&path, audio_stream(&path)).unwrap();
        let mut worst: f32 = 0.0;
        let mut loudest_before_start: f32 = 0.0;
        for at_ms in [2_999, 1_500, 30, 0, 250, 777, 2_200, 120, 1_000] {
            let target = millis(at_ms);
            decoder.seek(target).unwrap();
            let decoded = read_at_most(&mut decoder, 2_400);
            let target_sample = sample_number(target);
            let reference_end = reference.start + reference.frames();
            let expected_frames = (reference_end - target_sample).min(2_400);
            assert_eq!(
                decoded.frames(),
                expected_frames,
                "{} at {at_ms} ms",
                format.name
            );
            for (index, got) in decoded.samples.iter().enumerate() {
                let frame = target_sample + (index / OUTPUT_CHANNELS) as i64;
                if frame < reference.start {
                    loudest_before_start = loudest_before_start.max(got.abs());
                } else {
                    let in_reference = (frame - reference.start) as usize * OUTPUT_CHANNELS;
                    let want = reference.samples[in_reference + index % OUTPUT_CHANNELS];
                    worst = worst.max((got - want).abs());
                }
            }
        }
        eprintln!(
            "{:16} largest difference after seeks: {worst:.2e}, loudest before the start: {loudest_before_start:.2e}",
            format.name
        );
        assert!(
            worst <= format.seek_tolerance,
            "{}: difference {worst}",
            format.name
        );
        assert!(loudest_before_start < 1e-3, "{}", format.name);
    }
}

/// Seeking 10 ms before the end returns exactly the last 480 frames, then 0.
#[test]
fn seek_near_the_end() {
    require_tools!();
    for format in FORMATS {
        let path = tone_file(format);
        let mut decoder = AudioDecoder::open(&path, audio_stream(&path)).unwrap();
        let end = sample_number(decoder.start()) + 144_000;
        decoder.seek(millis(2_990)).unwrap();
        let decoded = read_to_end(&mut decoder);
        assert_eq!(decoded.start + decoded.frames(), end, "{}", format.name);
        assert_eq!(decoder.read(&mut [0.0; 16]).unwrap(), 0);
        // Past the end: nothing at all.
        decoder.seek(millis(5_000)).unwrap();
        assert_eq!(decoder.read(&mut [0.0; 16]).unwrap(), 0, "{}", format.name);
        assert_eq!(decoder.position(), millis(5_000));
    }
}

/// Seeking to 0 twice gives exactly what opening gives, including for AAC in MP4, whose first packet
/// carries the encoder's priming samples that the edit list hides.
#[test]
fn seek_to_zero_twice_matches_opening() {
    require_tools!();
    for format in FORMATS {
        let path = tone_file(format);
        let stream = audio_stream(&path);
        let mut fresh = AudioDecoder::open(&path, stream).unwrap();
        let start = fresh.start();
        let expected = read_at_most(&mut fresh, 4_800);
        let mut decoder = AudioDecoder::open(&path, stream).unwrap();
        read_at_most(&mut decoder, 30_000);
        for round in 0..2 {
            decoder.seek(start).unwrap();
            let decoded = read_at_most(&mut decoder, 4_800);
            assert_eq!(
                decoded.start, expected.start,
                "{} round {round}",
                format.name
            );
            assert_eq!(
                decoded.samples, expected.samples,
                "{} round {round}",
                format.name
            );
        }
    }
}

/// Reading with tiny or odd-sized buffers gives the same samples as reading with big ones.
#[test]
fn buffer_size_does_not_matter() {
    require_tools!();
    let path = tone_file(&FORMATS[3]); // AAC 44.1 kHz: decoder and resampler both in use
    let reference = decode_file(&path);
    let mut decoder = AudioDecoder::open(&path, audio_stream(&path)).unwrap();
    let mut samples = Vec::new();
    let sizes = [1, 2, 7, 64, 333, 2];
    let mut buffer = vec![0.0_f32; 333];
    for round in 0.. {
        let size = sizes[round % sizes.len()];
        let count = decoder.read(&mut buffer[..size]).unwrap();
        assert_eq!(count % 2, 0);
        assert!(count <= size);
        if count == 0 && size >= 2 {
            break;
        }
        samples.extend_from_slice(&buffer[..count]);
    }
    assert_eq!(samples, reference.samples);
}

#[test]
fn negative_time_is_an_error() {
    require_tools!();
    let path = tone_file(&FORMATS[0]);
    let mut decoder = AudioDecoder::open(&path, 0).unwrap();
    let err = decoder.seek(millis(-1)).unwrap_err();
    assert!(matches!(err, MediaError::Time(_)), "{err}");
}

// ---------------------------------------------------------------------------------------------------------
// Streams, channels, holes
// ---------------------------------------------------------------------------------------------------------

/// The audio stream of a video file (stream 1, after the H.264 stream) decodes and lines up.
#[test]
fn audio_of_a_video_file() {
    require_tools!();
    let path = video_with_audio();
    let stream = audio_stream(&path);
    assert_eq!(stream, 1);
    let decoded = decode_file(&path);
    assert_eq!(decoded.start, 0);
    assert_eq!(decoded.frames(), 144_000);
    let offset = chirp_offset(&decoded, 48_000, 4_800, 0, 1_500);
    assert!(offset.abs() < 0.25, "offset {offset}");

    let mut decoder = AudioDecoder::open(&path, stream).unwrap();
    decoder.seek(millis(2_000)).unwrap();
    let after_seek = read_at_most(&mut decoder, 4_800);
    let reference = &decoded.samples[96_000 * 2..(96_000 + 4_800) * 2];
    assert_eq!(after_seek.samples, reference);

    // The video stream is not audio.
    let err = AudioDecoder::open(&path, 0).err().unwrap();
    assert!(
        matches!(err, MediaError::NotAudio { stream: 0, .. }),
        "{err}"
    );
}

/// Mono is copied to both channels at the same level (44.1 kHz, so it is resampled too).
#[test]
fn mono_is_copied_to_both_channels() {
    require_tools!();
    let path = fixture(
        "mono-44k1.wav",
        "-f lavfi -i aevalsrc=0.5*sin(2*PI*1000*t):s=44100:d=2:c=mono -c:a pcm_s16le",
    );
    let decoded = decode_file(&path);
    assert_eq!(decoded.frames(), 96_000);
    for frame in 0..decoded.frames() as usize {
        assert_eq!(decoded.left(frame), decoded.right(frame));
    }
    let middle = Decoded {
        start: decoded.start + 24_000,
        samples: decoded.samples[24_000 * 2..48_000 * 2].to_vec(),
    };
    let (error, _) = tone_error_and_largest_step(&middle, 0.0);
    assert!(error < 2e-3, "error {error}");
}

/// 5.1 is downmixed: front left goes to the left channel only.
#[test]
fn surround_is_downmixed_to_stereo() {
    require_tools!();
    let path = fixture(
        "surround-5.1.wav",
        "-f lavfi -i aevalsrc=0.5*sin(2*PI*1000*t)|0|0|0|0|0:s=48000:d=2:c=5.1 -c:a pcm_s16le",
    );
    let decoded = decode_file(&path);
    assert_eq!(decoded.frames(), 96_000);
    let mut left: f32 = 0.0;
    let mut right: f32 = 0.0;
    for frame in 0..decoded.frames() as usize {
        left = left.max(decoded.left(frame).abs());
        right = right.max(decoded.right(frame).abs());
    }
    assert!((left - 0.5).abs() < 1e-3, "left peak {left}");
    assert!(right < 1e-4, "right peak {right}");
}

/// A stream whose timestamps jump forward by 0.5 s after the 47th packet: the hole becomes silence of
/// exactly that length, and the audio after it is at its timestamps.
#[test]
fn hole_in_the_stream_becomes_silence() {
    require_tools!();
    let path = fixture(
        "hole.nut",
        "-f lavfi -i aevalsrc=0.5*sin(2*PI*1000*t):s=48000:d=3 \
         -af asetpts=PTS+gte(T\\,1)*0.5/TB -c:a pcm_s16le",
    );
    let decoded = decode_file(&path);
    let hole_start = 47 * 1024;
    let hole_end = hole_start + 24_000;
    assert_eq!(decoded.frames(), 144_000 + 24_000);
    assert!(decoded.left(hole_start - 12).abs() > 0.1);
    for frame in hole_start..hole_end {
        assert_eq!(decoded.left(frame), 0.0, "frame {frame}");
    }
    // After the hole, the source continues where it stopped.
    for frame in hole_end..hole_end + 480 {
        let expected = ideal_tone(frame as i64 - 24_000, 0.0);
        assert!((f64::from(decoded.left(frame)) - expected).abs() < 1e-4);
    }

    // Seeking into the hole gives the rest of the silence, then the audio.
    let mut decoder = AudioDecoder::open(&path, 0).unwrap();
    decoder.seek(millis(1_200)).unwrap();
    let after_seek = read_at_most(&mut decoder, 48_000);
    let first = 57_600 - hole_start;
    let reference = &decoded.samples[(hole_start + first) * 2..(hole_start + first + 48_000) * 2];
    assert_eq!(after_seek.samples, reference);
}

/// Sound that starts 0.5 s after the picture: opening starts there; seeking to 0 gives 0.5 s of silence first.
#[test]
fn stream_starting_late_is_preceded_by_silence() {
    require_tools!();
    let path = fixture(
        "late-sound.nut",
        "-f lavfi -i color=s=32x32:r=30:d=3 -f lavfi -i aevalsrc=0.5*sin(2*PI*1000*t):s=48000:d=2 \
         -af asetpts=PTS+0.5/TB -c:v ffv1 -c:a pcm_s16le",
    );
    let mut decoder = AudioDecoder::open(&path, audio_stream(&path)).unwrap();
    assert_eq!(decoder.start(), millis(500));
    assert_eq!(decoder.position(), millis(500));
    let from_open = read_to_end(&mut decoder);
    assert_eq!(from_open.frames(), 96_000);

    decoder.seek(Time::ZERO).unwrap();
    let from_zero = read_to_end(&mut decoder);
    assert_eq!(from_zero.frames(), 24_000 + 96_000);
    assert!(from_zero.samples[..24_000 * 2].iter().all(|&s| s == 0.0));
    assert_eq!(from_zero.samples[24_000 * 2..], from_open.samples[..]);
}

#[test]
fn missing_file_and_stream_are_errors() {
    require_tools!();
    let missing = fixture_dir().join("does-not-exist.wav");
    let err = AudioDecoder::open(&missing, 0).err().unwrap();
    assert!(matches!(err, MediaError::Io { .. }), "{err}");

    let path = tone_file(&FORMATS[0]);
    let err = AudioDecoder::open(&path, 7).err().unwrap();
    assert!(
        matches!(err, MediaError::NoSuchStream { stream: 7, .. }),
        "{err}"
    );
}

// ---------------------------------------------------------------------------------------------------------
// Speed (run with `cargo test --release -p cts-media --test audio -- --ignored --nocapture`)
// ---------------------------------------------------------------------------------------------------------

/// Prints decode speed and seek latency for 10 minutes of AAC (48 kHz and 44.1 kHz) and for a 10-minute
/// video with audio. Not a pass/fail test.
#[test]
#[ignore = "timing report; run in release mode"]
fn speed_report() {
    require_tools!();
    let tone = "aevalsrc=0.5*sin(2*PI*1000*t)|0.25*sin(2*PI*1000*t):d=600:c=stereo";
    let files = [
        (
            "long-aac-48k.m4a",
            format!("-f lavfi -i {tone}:s=48000 -c:a aac -b:a 192k"),
        ),
        (
            "long-aac-44k1.m4a",
            format!("-f lavfi -i {tone}:s=44100 -c:a aac -b:a 192k"),
        ),
        (
            "long-video-aac.mp4",
            format!(
                "-f lavfi -i testsrc=s=160x96:r=30:d=600 -f lavfi -i {tone}:s=48000 \
                 -c:v libx264 -preset ultrafast -g 30 -pix_fmt yuv420p -c:a aac -b:a 192k"
            ),
        ),
    ];
    for (name, args) in files {
        let path = fixture(name, &args);
        let started = Instant::now();
        let decoded = decode_file(&path);
        let elapsed = started.elapsed();
        println!(
            "{name}: decoded {} s of audio in {:.0} ms ({:.0}x real time)",
            decoded.frames() / 48_000,
            elapsed.as_secs_f64() * 1000.0,
            decoded.frames() as f64 / 48_000.0 / elapsed.as_secs_f64()
        );
        let mut decoder = AudioDecoder::open(&path, audio_stream(&path)).unwrap();
        let mut buffer = vec![0.0_f32; 2 * 1024];
        let targets = [301_250, 17_500, 599_000, 120, 455_555, 3_000, 250_000];
        let started = Instant::now();
        for &ms in &targets {
            decoder.seek(millis(ms)).unwrap();
            decoder.read(&mut buffer).unwrap();
        }
        let per_seek = started.elapsed().as_secs_f64() * 1000.0 / targets.len() as f64;
        println!("{name}: seek + first 1024 frames: {per_seek:.2} ms on average");
        // Targets in the first 0.4 s open the file again (see `AudioDecoder::seek`).
        let started = Instant::now();
        for _ in 0..5 {
            decoder.seek(Time::ZERO).unwrap();
            decoder.read(&mut buffer).unwrap();
        }
        let per_seek = started.elapsed().as_secs_f64() * 1000.0 / 5.0;
        println!("{name}: seek to 0 (opens the file again): {per_seek:.2} ms on average");
    }
}

/// AAC in MPEG-TS: the timestamps start at 1.4 s (FFmpeg's default offset for TS) or hours in; that is source
/// time 0. The container has no way to
/// say how many priming samples the encoder put first, so they are **not** removed: the audio comes 1024
/// samples (21 ms) late and the stream is 1024 + 384 (end padding) samples longer. FFmpeg's own tools do
/// the same. Seeking is still consistent with reading from the start.
#[test]
fn aac_in_mpeg_ts_keeps_its_priming() {
    require_tools!();
    let args = format!("{} -c:a aac -b:a 192k", chirp_source(48_000));
    check_ts_audio(&fixture("chirp-aac.ts", &args));
    let hours = format!("{args} -output_ts_offset 36000");
    check_ts_audio(&fixture("chirp-aac-hours.ts", &hours));
}

fn check_ts_audio(path: &Path) {
    let mut decoder = AudioDecoder::open(path, 0).unwrap();
    assert_eq!(decoder.start(), Time::ZERO);
    let decoded = read_to_end(&mut decoder);
    assert_eq!(decoded.start, 0);
    assert_eq!(decoded.frames(), 144_000 + 1_024 + 384);
    let offset = chirp_offset(&decoded, 48_000, 4_800, 1_024, 100);
    assert!((offset - 1_024.0).abs() < 0.25, "offset {offset}");

    for at_ms in [600, 50, 1_600, 0, 2_500] {
        decoder.seek(millis(at_ms)).unwrap();
        let after_seek = read_at_most(&mut decoder, 4_800);
        let first = (sample_number(millis(at_ms)) - decoded.start) as usize * OUTPUT_CHANNELS;
        let reference = &decoded.samples[first..first + after_seek.samples.len()];
        assert_eq!(after_seek.samples, reference, "at {at_ms} ms");
    }
}
