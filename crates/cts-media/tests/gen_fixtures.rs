//! Checks that the shared generated clips (`support/gen_fixtures.rs`) are what their documentation promises,
//! so tests in other crates can rely on the stated sizes, timestamps and flash/beep times.

#[path = "support/gen_fixtures.rs"]
mod gen_fixtures;

use std::path::Path;
use std::process::Command;

use cts_media::{FrameIndex, MediaKind, probe};
use gen_fixtures::*;

macro_rules! require_tools {
    () => {
        if !tools_available() {
            eprintln!("SKIPPED: this test needs `ffmpeg` and `ffprobe` on PATH");
            return;
        }
    };
}

fn stdout(program: &str, args: &[&str], input: &Path, output: &[&str]) -> Vec<u8> {
    let out = Command::new(program)
        .args(args)
        .arg(input)
        .args(output)
        .output()
        .expect("run the tool");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn frame_count(path: &Path) -> usize {
    let stream = probe(path).unwrap().video.unwrap().stream_index;
    FrameIndex::build(path, stream).unwrap().len()
}

#[test]
fn cfr_has_sixty_frames_of_320x240_and_one_audio_stream() {
    require_tools!();
    let path = cfr();
    let info = probe(&path).unwrap();
    let video = info.video.as_ref().unwrap();
    assert_eq!((video.width, video.height), (320, 240));
    assert_eq!(info.audio.len(), 1);
    assert_eq!(frame_count(&path), (FPS * CLIP_SECONDS) as usize);
}

#[test]
fn cfr_video_only_has_no_audio() {
    require_tools!();
    assert!(probe(&cfr_video_only()).unwrap().audio.is_empty());
}

#[test]
fn vfr_frames_sit_at_the_documented_timestamps() {
    require_tools!();
    let text = stdout(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=pts",
            "-of",
            "csv=p=0",
        ],
        &vfr(),
        &[],
    );
    let pts: Vec<i64> = String::from_utf8(text)
        .unwrap()
        .lines()
        .filter_map(|line| line.trim().trim_end_matches(',').parse().ok())
        .collect();
    let expected: Vec<i64> = (0..VFR_FRAMES).map(vfr_pts).collect();
    assert_eq!(pts, expected);
}

#[test]
fn portrait_clip_is_shown_as_180x320() {
    require_tools!();
    let info = probe(&portrait_rotated()).unwrap();
    let video = info.video.unwrap();
    assert_eq!((video.width, video.height, video.rotation), (320, 180, 90));
    assert_eq!(video.display_size(), (180, 320));
}

#[test]
fn gif_is_an_animation_of_fifteen_frames() {
    require_tools!();
    let path = gif();
    assert_eq!(probe(&path).unwrap().kind, MediaKind::AnimatedImage);
    assert_eq!(frame_count(&path), 15);
}

#[test]
fn tone_audio_is_audio_only() {
    require_tools!();
    let info = probe(&tone_audio()).unwrap();
    assert!(info.video.is_none());
    assert_eq!(info.audio.len(), 1);
}

#[test]
fn flashes_are_exactly_the_documented_frames() {
    require_tools!();
    let pixels = stdout(
        "ffmpeg",
        &["-v", "error", "-i"],
        &flash_beep(),
        &[
            "-map",
            "0:v",
            "-vf",
            "scale=1:1,format=gray",
            "-f",
            "rawvideo",
            "-",
        ],
    );
    assert_eq!(pixels.len(), FLASH_BEEP_FRAMES as usize);
    let bright: Vec<u32> = (0..FLASH_BEEP_FRAMES)
        .filter(|&n| pixels[n as usize] > 128)
        .collect();
    let expected: Vec<u32> = FLASH_FRAMES
        .iter()
        .flat_map(|&first| first..first + FLASH_LENGTH_FRAMES)
        .collect();
    assert_eq!(bright, expected);
}

#[test]
fn beeps_start_and_end_on_the_documented_samples() {
    require_tools!();
    let bytes = stdout(
        "ffmpeg",
        &["-v", "error", "-i"],
        &flash_beep(),
        &["-map", "0:a", "-f", "s16le", "-"],
    );
    // (first, one past last) of each loud stretch; the tone's zero crossings are bridged.
    let mut beeps: Vec<(u32, u32)> = Vec::new();
    for (n, pair) in (0u32..).zip(bytes.chunks_exact(2)) {
        if i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() < 1000 {
            continue;
        }
        match beeps.last_mut() {
            Some(last) if n - last.1 < 48 => last.1 = n + 1,
            _ => beeps.push((n, n + 1)),
        }
    }
    let expected: Vec<(u32, u32)> = BEEP_SAMPLES
        .iter()
        .map(|&first| (first, first + BEEP_LENGTH_SAMPLES))
        .collect();
    assert_eq!(beeps, expected);
}
