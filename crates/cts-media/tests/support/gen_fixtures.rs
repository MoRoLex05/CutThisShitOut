//! Test clips generated with the `ffmpeg` CLI (plan task Q1), shared by the tests of several crates.
//!
//! From another crate's integration test (needs only `std`):
//!
//! ```ignore
//! #[path = "../../cts-media/tests/support/gen_fixtures.rs"]
//! mod gen_fixtures;
//! ```
//!
//! Files are cached in `target/tmp/cts-gen-fixtures/`. The name carries a hash of the recipe, so a changed
//! recipe never reuses an old file. Within a process a lock lets one file be made at a time. Each file is
//! written under a name unique to this process and call, then renamed, so test binaries running in parallel
//! never see half a file.
//!
//! The generators panic if `ffmpeg` fails; call [`tools_available`] first to skip instead. Nothing is played
//! or recorded.
#![allow(dead_code)] // each test binary uses only some of the clips

use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

/// Frame rate of [`cfr`], [`cfr_video_only`], [`portrait_rotated`] and [`flash_beep`].
pub const FPS: u32 = 30;
/// Sample rate of all generated audio.
pub const SAMPLE_RATE: u32 = 48_000;
/// Length of the tone in [`cfr`] and [`tone_audio`], and of the picture in [`cfr`].
pub const CLIP_SECONDS: u32 = 2;

/// Frames in [`vfr`].
pub const VFR_FRAMES: u32 = 60;
/// The time base of [`vfr`] is `1 / VFR_TICKS_PER_SECOND`.
pub const VFR_TICKS_PER_SECOND: i64 = 90_000;

/// Timestamp of frame `n` of [`vfr`], in 1/90000 s. Gaps are 46.7, 46.7 and 6.7 ms.
pub fn vfr_pts(n: u32) -> i64 {
    i64::from(n) * 3000 + i64::from(n % 3) * 1200
}

/// First video frame of each flash in [`flash_beep`] (at 0.5 s, 2 s and 4 s). The gaps differ, so a sync
/// error of a whole flash interval cannot go unnoticed.
pub const FLASH_FRAMES: [u32; 3] = [15, 60, 120];
/// White frames per flash (100 ms).
pub const FLASH_LENGTH_FRAMES: u32 = 3;
/// First audio sample of each beep; the same instants as [`FLASH_FRAMES`].
pub const BEEP_SAMPLES: [u32; 3] = [24_000, 96_000, 192_000];
/// Samples per beep (100 ms).
pub const BEEP_LENGTH_SAMPLES: u32 = 4_800;
/// Video frames in [`flash_beep`] (5 s).
pub const FLASH_BEEP_FRAMES: u32 = 150;

/// True if `ffmpeg` and `ffprobe` can be run.
pub fn tools_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        ["ffmpeg", "ffprobe"].iter().all(|tool| {
            Command::new(tool)
                .arg("-version")
                .output()
                .is_ok_and(|out| out.status.success())
        })
    })
}

/// `ffmpeg` arguments in one text, split at spaces (no shell, so no quoting).
pub fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

/// 2 s, 320x240, constant 30 fps H.264 (B-frames, keyframe every 15) with a 48 kHz AAC tone.
pub fn cfr() -> PathBuf {
    fixture(
        "cfr.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x240:r=30:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=48000:d=2",
            "-c:v",
            "libx264",
            "-bf",
            "2",
            "-g",
            "15",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ],
    )
}

/// The picture of [`cfr`] without any audio stream.
pub fn cfr_video_only() -> PathBuf {
    fixture_from("cfr-video-only.mp4", &[], &cfr(), &["-an", "-c", "copy"])
}

/// [`VFR_FRAMES`] frames of 160x96 H.264 with B-frames, variable frame rate: frame `n` is at exactly
/// [`vfr_pts`]`(n)`. Video only.
pub fn vfr() -> PathBuf {
    fixture(
        "vfr.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=160x96:r=30:d=2",
            "-vf",
            "settb=1/90000,setpts='N*3000+mod(N,3)*1200'",
            "-fps_mode",
            "passthrough",
            "-enc_time_base:v",
            "1/90000",
            "-c:v",
            "libx264",
            "-bf",
            "2",
            "-g",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-video_track_timescale",
            "90000",
        ],
    )
}

/// 1 s of video stored as 320x180 with a display matrix that turns it 90 degrees clockwise, like a portrait
/// phone recording: it is shown as 180x320. Video only.
pub fn portrait_rotated() -> PathBuf {
    let stored = fixture(
        "landscape.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ],
    );
    // `-display_rotation` counts counter-clockwise.
    fixture_from(
        "portrait.mp4",
        &["-display_rotation", "-90"],
        &stored,
        &["-c", "copy"],
    )
}

/// Animated GIF: 96x64, 15 frames at 10 fps (1.5 s).
pub fn gif() -> PathBuf {
    fixture(
        "anim.gif",
        &["-f", "lavfi", "-i", "testsrc=s=96x64:r=10:d=1.5"],
    )
}

/// Audio only: 2 s of a 1 kHz tone, 48 kHz stereo 16-bit WAV. Left amplitude 0.5, right 0.25.
pub fn tone_audio() -> PathBuf {
    fixture(
        "tone.wav",
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc='0.5*sin(2*PI*1000*t)|0.25*sin(2*PI*1000*t)':s=48000:d=2",
            "-c:a",
            "pcm_s16le",
        ],
    )
}

/// 5 s of black 160x96 video at 30 fps with white flashes ([`FLASH_FRAMES`]), and silent 48 kHz mono audio
/// with 1 kHz beeps ([`BEEP_SAMPLES`]). PCM audio in MOV and no B-frames, so both are exact: there is no
/// encoder delay or edit list to compensate.
pub fn flash_beep() -> PathBuf {
    let flashes = FLASH_FRAMES
        .map(|first| format!("between(n,{first},{})", first + FLASH_LENGTH_FRAMES - 1))
        .join("+");
    let beeps = BEEP_SAMPLES
        .map(|first| format!("between(n,{first},{})", first + BEEP_LENGTH_SAMPLES - 1))
        .join("+");
    let video = format!("drawbox=c=white:t=fill:enable='{flashes}'");
    // A cosine, so the very first sample of a beep is already loud.
    let audio = format!("aevalsrc='0.8*cos(2*PI*1000*t)*({beeps})':s=48000:d=5");
    fixture(
        "flash-beep.mov",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=160x96:r=30:d=5",
            "-f",
            "lavfi",
            "-i",
            &audio,
            "-vf",
            &video,
            "-c:v",
            "libx264",
            "-bf",
            "0",
            "-g",
            "15",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "pcm_s16le",
        ],
    )
}

/// The cached file `name`, made with `ffmpeg <args> <file>` if missing. The extension of `name` picks the
/// container. For clips that are not predefined above.
pub fn fixture(name: &str, args: &[&str]) -> PathBuf {
    cached(name, args.iter().map(OsString::from).collect())
}

/// Like [`fixture`], made from another file: `ffmpeg <before> -i <input> <after> <file>`.
pub fn fixture_from(name: &str, before: &[&str], input: &Path, after: &[&str]) -> PathBuf {
    let mut args: Vec<OsString> = before.iter().map(OsString::from).collect();
    args.push("-i".into());
    args.push(input.into());
    args.extend(after.iter().map(OsString::from));
    cached(name, args)
}

/// The cache folder, inside Cargo's `target/`.
pub fn cache_dir() -> PathBuf {
    // Cargo sets CARGO_TARGET_TMPDIR for integration tests only, not for unit tests.
    let tmp = match option_env!("CARGO_TARGET_TMPDIR") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"),
    };
    let dir = tmp.join("cts-gen-fixtures");
    std::fs::create_dir_all(&dir).expect("create the fixture folder");
    dir
}

fn cached(name: &str, args: Vec<OsString>) -> PathBuf {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    // One generator at a time within this binary, so parallel tests don't encode the same clip twice.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut hasher = DefaultHasher::new();
    args.hash(&mut hasher);
    let file = format!("{:016x}-{name}", hasher.finish());
    let dir = cache_dir();
    let path = dir.join(&file);
    if path.exists() {
        return path;
    }
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    // The name stays last: ffmpeg picks the output format from the extension.
    let partial = dir.join(format!("partial-{}-{call}-{file}", std::process::id()));
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(&args)
        .arg(&partial)
        .output()
        .expect("run ffmpeg");
    if !output.status.success() {
        let _ = std::fs::remove_file(&partial);
        panic!(
            "ffmpeg {args:?} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::rename(&partial, &path).expect("move the finished fixture into place");
    path
}
