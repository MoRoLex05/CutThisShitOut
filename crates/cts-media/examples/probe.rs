//! Prints what `cts-media` knows about a media file: the probe, then the frame index.
//!
//! ```sh
//! cargo run -p cts-media --example probe -- <file>
//! cargo run -p cts-media --example probe -- --frames <file>   # only every frame's PTS, one per line
//! ```
//!
//! The `--frames` output has the same format as
//! `ffprobe -v error -select_streams v:0 -show_entries frame=pts -of csv=p=0 <file>`, so the two can be
//! compared with `diff`:
//!
//! ```sh
//! diff <(cargo run -q -p cts-media --example probe -- --frames clip.mp4) \
//!      <(ffprobe -v error -select_streams v:0 -show_entries frame=pts -of csv=p=0 clip.mp4) && echo identical
//! ```
//!
//! Exits with status 1 on errors.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use cts_core::time::{Time, format_rational};
use cts_media::probe::{CicpValue, ColourRange};
use cts_media::{FrameIndex, MediaInfo, probe};

fn main() -> ExitCode {
    let mut print_frames = false;
    let mut file = None;
    for arg in std::env::args().skip(1) {
        if arg == "--frames" {
            print_frames = true;
        } else if file.is_none() {
            file = Some(PathBuf::from(arg));
        } else {
            eprintln!("usage: probe [--frames] <file>");
            return ExitCode::FAILURE;
        }
    }
    let Some(file) = file else {
        eprintln!("usage: probe [--frames] <file>");
        return ExitCode::FAILURE;
    };

    let started = Instant::now();
    let info = match probe(&file) {
        Ok(info) => info,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let probe_ms = started.elapsed().as_secs_f64() * 1000.0;
    if !print_frames {
        print_info(&info, probe_ms);
    }

    let Some(video) = &info.video else {
        return ExitCode::SUCCESS;
    };
    let started = Instant::now();
    let index = match FrameIndex::build(&file, video.stream_index) {
        Ok(index) => index,
        Err(err) => {
            eprintln!("error building the frame index: {err}");
            return ExitCode::FAILURE;
        }
    };
    let index_ms = started.elapsed().as_secs_f64() * 1000.0;

    if print_frames {
        for frame in index.frames() {
            println!("{}", frame.pts);
        }
    } else {
        print_index(&index, index_ms);
    }
    ExitCode::SUCCESS
}

fn print_info(info: &MediaInfo, probe_ms: f64) {
    println!("{}", info.path.display());
    println!("  probed in       {probe_ms:.1} ms");
    println!("  kind            {:?}", info.kind);
    println!("  container       {}", info.container);
    println!("  file size       {} bytes", info.file_size);
    println!("  duration        {}", seconds(info.duration));
    println!("  streams         {}", info.stream_count);

    if let Some(video) = &info.video {
        let (shown_w, shown_h) = video.display_size();
        println!("  video (stream {})", video.stream_index);
        println!(
            "    codec         {}{}",
            video.codec,
            decodable_note(video.decodable)
        );
        println!("    stored size   {}x{}", video.width, video.height);
        println!(
            "    orientation   turn {}° clockwise{}, shown as {shown_w}x{shown_h}",
            video.rotation,
            if video.mirrored {
                " after mirroring"
            } else {
                ""
            }
        );
        println!("    time base     {}", format_rational(video.time_base));
        println!("    start         {}", seconds(video.start_time));
        println!("    duration      {}", seconds(video.duration));
        println!("    frames        {}", optional(video.frame_count));
        println!("    average rate  {} fps", optional(video.nominal_rate));
        println!(
            "    base rate     {} fps (r_frame_rate)",
            optional(video.base_rate)
        );
        println!(
            "    variable rate {} (probe estimate)",
            yes_no(video.variable_rate)
        );
        println!(
            "    pixel format  {} as probed, {} bit",
            video.pixel_format.as_deref().unwrap_or("?"),
            optional(video.bit_depth)
        );
        let colour = &video.colour;
        println!(
            "    colour        primaries {}, transfer {}, matrix {}, {} range",
            cicp(colour.primaries),
            cicp(colour.transfer),
            cicp(colour.matrix),
            match colour.range {
                ColourRange::Limited => "limited",
                ColourRange::Full => "full",
                ColourRange::Unspecified => "unspecified",
            }
        );
        println!("    HDR           {}", yes_no(video.hdr));
    }
    for audio in &info.audio {
        println!("  audio (stream {})", audio.stream_index);
        println!(
            "    codec         {}{}",
            audio.codec,
            decodable_note(audio.decodable)
        );
        println!(
            "    format        {} Hz, {} channels, {}",
            audio.sample_rate,
            audio.channels,
            audio.sample_format.as_deref().unwrap_or("?")
        );
        println!("    time base     {}", format_rational(audio.time_base));
        println!("    start         {}", seconds(audio.start_time));
        println!("    duration      {}", seconds(audio.duration));
    }
}

fn print_index(index: &FrameIndex, index_ms: f64) {
    println!("  frame index (stream {})", index.stream_index());
    println!("    built in      {index_ms:.1} ms");
    println!("    frames        {}", index.len());
    let keyframes = index.keyframes();
    let hidden = keyframes.iter().filter(|key| key.hidden).count();
    println!("    keyframes     {} ({hidden} hidden)", keyframes.len());
    println!("    longest GOP   {} frames", index.longest_gop_frames());
    println!(
        "    keyframe gap  {} at most",
        seconds(index.longest_keyframe_interval())
    );
    println!(
        "    variable rate {} (exact)",
        yes_no(index.is_variable_rate())
    );
    println!("    duplicate PTS {}", index.duplicate_timestamps());
    println!("    discarded     {} packets", index.discarded_packets());
    if let (Some(first), Some(last)) = (index.frames().first(), index.frames().last()) {
        println!(
            "    first / last  PTS {} ({}) / PTS {} ({})",
            first.pts,
            seconds(Some(first.time)),
            last.pts,
            seconds(Some(last.time))
        );
    }
}

/// `"3.026656 s"`, exact (a fraction if there is no short decimal), or `"unknown"`.
fn seconds(time: Option<Time>) -> String {
    match time {
        Some(time) => format!("{} s", time.to_seconds_string()),
        None => "unknown".to_owned(),
    }
}

fn optional<T: std::fmt::Display>(value: Option<T>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => "?".to_owned(),
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn decodable_note(decodable: bool) -> &'static str {
    if decodable {
        ""
    } else {
        " (no decoder in this FFmpeg!)"
    }
}

fn cicp(value: CicpValue) -> String {
    match value.name {
        Some(name) => format!("{name} ({})", value.code),
        None => format!("unspecified ({})", value.code),
    }
}
