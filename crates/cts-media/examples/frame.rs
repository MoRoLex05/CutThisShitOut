//! Decodes the frame showing at a given time and writes it as a PNG, upright and scaled like the preview.
//!
//! ```sh
//! cargo run -p cts-media --example frame -- <file> <seconds> <out.png> [--sw] [--max WxH] [--bench N]
//!     [--seeks N]
//! cargo run -p cts-media --example frame -- clip.mp4 12.5 /tmp/frame.png
//! ```
//!
//! - `--sw`: don't try VAAPI (same as setting `CTS_DISABLE_VAAPI=1`).
//! - `--max WxH`: scale the frame down to fit, like the preview does (default: full size).
//! - `--bench N`: after the seek, also decode the next N frames and print the decoding speed.
//! - `--seeks N`: at the end, seek to N pseudo-random times and print how long seeks take.
//!
//! The PNG is written by the `ffmpeg` command-line tool, which must be on `PATH`. The program prints which
//! frame it found (timestamp, time, size, format, hardware or software) and how long the seek took.
//! Exits with status 1 on errors.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use cts_core::time::Time;
use cts_media::probe::ColourRange;
use cts_media::video::DecodePath;
use cts_media::{DecodedFrame, FrameFormat, VideoDecoder, VideoOptions};

const USAGE: &str =
    "usage: frame <file> <seconds> <out.png> [--sw] [--max WxH] [--bench N] [--seeks N]";

struct Arguments {
    file: PathBuf,
    time: Time,
    output: PathBuf,
    options: VideoOptions,
    bench_frames: Option<usize>,
    random_seeks: Option<usize>,
}

fn main() -> ExitCode {
    let arguments = match parse_arguments() {
        Ok(arguments) => arguments,
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn parse_arguments() -> Result<Arguments, String> {
    let mut positional = Vec::new();
    let mut options = VideoOptions::default();
    let mut bench_frames = None;
    let mut random_seeks = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sw" => options.hardware = false,
            "--max" => {
                let value = args.next().ok_or("--max needs a size like 960x540")?;
                let (width, height) = value
                    .split_once('x')
                    .ok_or_else(|| format!("bad size {value}"))?;
                let width = width.parse().map_err(|_| format!("bad width in {value}"))?;
                let height = height
                    .parse()
                    .map_err(|_| format!("bad height in {value}"))?;
                options.max_size = (width, height);
            }
            "--bench" => {
                let value = args.next().ok_or("--bench needs a frame count")?;
                let count = value.parse().map_err(|_| format!("bad count {value}"))?;
                bench_frames = Some(count);
            }
            "--seeks" => {
                let value = args.next().ok_or("--seeks needs a count")?;
                let count = value.parse().map_err(|_| format!("bad count {value}"))?;
                random_seeks = Some(count);
            }
            _ => positional.push(arg),
        }
    }
    let [file, seconds, output] = <[String; 3]>::try_from(positional)
        .map_err(|_| "expected a file, a time in seconds and an output file".to_owned())?;
    let (time, rounding) =
        Time::parse_seconds(&seconds).map_err(|err| format!("bad time {seconds}: {err}"))?;
    if let Some(rounding) = rounding {
        eprintln!("note: {rounding:?}");
    }
    Ok(Arguments {
        file: PathBuf::from(file),
        time,
        output: PathBuf::from(output),
        options,
        bench_frames,
        random_seeks,
    })
}

fn run(arguments: &Arguments) -> Result<(), String> {
    let started = Instant::now();
    let mut decoder =
        VideoDecoder::open(&arguments.file, arguments.options).map_err(|err| err.to_string())?;
    let open_ms = started.elapsed().as_secs_f64() * 1000.0;

    let started = Instant::now();
    let frame = decoder
        .seek_to(arguments.time)
        .map_err(|err| err.to_string())?;
    let seek_ms = started.elapsed().as_secs_f64() * 1000.0;

    let video = decoder.video_info();
    let index_position = decoder.index().frame_at(frame.time).unwrap_or(0);
    println!("{}", arguments.file.display());
    println!(
        "  stored        {}x{}, turn {}° clockwise{}",
        video.width,
        video.height,
        video.rotation,
        if video.mirrored {
            " after mirroring"
        } else {
            ""
        }
    );
    println!(
        "  frame         #{index_position} of {}, pts {}, time {} s",
        decoder.index().len(),
        frame.pts,
        frame.time.to_seconds_string()
    );
    println!(
        "  output        {}x{} {:?}, {} range",
        frame.width,
        frame.height,
        frame.format,
        match frame.colour.range {
            ColourRange::Full => "full",
            _ => "limited",
        }
    );
    println!(
        "  decoded by    {}",
        describe_path(decoder.decode_path(), frame.was_hw)
    );
    println!("  open          {open_ms:.1} ms (probe + frame index + decoder)");
    let stats = decoder.stats();
    println!(
        "  seek          {seek_ms:.1} ms ({} frames decoded, {} keyframe retries, {} reopens)",
        stats.frames_decoded, stats.keyframe_retries, stats.reopens
    );

    write_png(&frame, &arguments.output)?;
    println!("  written to    {}", arguments.output.display());

    if let Some(count) = arguments.bench_frames {
        let before = decoder.stats().frames_decoded;
        let started = Instant::now();
        let mut returned = 0;
        let mut from_gpu = 0;
        while returned < count {
            match decoder.next_frame().map_err(|err| err.to_string())? {
                Some(frame) => {
                    returned += 1;
                    if frame.was_hw {
                        from_gpu += 1;
                    }
                }
                None => break,
            }
        }
        let seconds = started.elapsed().as_secs_f64();
        let decoded = decoder.stats().frames_decoded - before;
        println!(
            "  bench         {returned} frames ({from_gpu} from the GPU, {decoded} decoded) in {:.0} ms: {:.1} frames/s, {:.2} ms per frame",
            seconds * 1000.0,
            returned as f64 / seconds,
            seconds * 1000.0 / returned.max(1) as f64
        );
    }

    if let Some(count) = arguments.random_seeks {
        bench_seeks(&mut decoder, count)?;
    }
    Ok(())
}

/// Seeks to `count` pseudo-random times between the first and the last frame and prints the time per seek.
fn bench_seeks(decoder: &mut VideoDecoder, count: usize) -> Result<(), String> {
    let frames = decoder.index().frames();
    let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
        return Ok(());
    };
    let (start, span) = (
        first.time.ticks(),
        (last.time.ticks() - first.time.ticks()).max(1),
    );
    // A simple linear congruential generator: the same times on every run.
    let mut state: u64 = 12345;
    let mut times_ms = Vec::with_capacity(count);
    let decoded_before = decoder.stats().frames_decoded;
    for _ in 0..count {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let t = Time::from_ticks(start + ((state >> 11) % span as u64) as i64);
        let started = Instant::now();
        decoder.seek_to(t).map_err(|err| err.to_string())?;
        times_ms.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    times_ms.sort_by(f64::total_cmp);
    let percentile = |p: f64| times_ms[((times_ms.len() - 1) as f64 * p).round() as usize];
    let decoded = decoder.stats().frames_decoded - decoded_before;
    println!(
        "  seeks         {count} random: p50 {:.1} ms, p90 {:.1} ms, max {:.1} ms; {:.1} frames decoded per seek",
        percentile(0.5),
        percentile(0.9),
        percentile(1.0),
        decoded as f64 / count.max(1) as f64
    );
    Ok(())
}

fn describe_path(path: &DecodePath, was_hw: bool) -> String {
    match path {
        DecodePath::Hardware if was_hw => "VAAPI (hardware)".to_owned(),
        DecodePath::Hardware => {
            "software (VAAPI attached, but this frame came from the CPU)".to_owned()
        }
        DecodePath::Software(reason) => format!("software: {reason}"),
    }
}

/// Hands the raw frame to `ffmpeg`, which converts it to RGB with the frame's colour description and
/// writes the PNG.
fn write_png(frame: &DecodedFrame, output: &Path) -> Result<(), String> {
    let size = format!("{}x{}", frame.width, frame.height);
    let mut command = Command::new("ffmpeg");
    command.args(["-v", "error", "-y", "-f", "rawvideo"]);
    match frame.format {
        FrameFormat::Nv12 => {
            let colour = &frame.colour;
            let range = match colour.range {
                ColourRange::Full => "pc",
                _ => "tv",
            };
            command.args(["-pix_fmt", "nv12", "-color_range", range]);
            if let Some(matrix) = colour.matrix.name {
                command.args(["-colorspace", matrix]);
            }
        }
        FrameFormat::Rgba => {
            command.args(["-pix_fmt", "rgba"]);
        }
    }
    command.args(["-s", &size, "-i", "-", "-frames:v", "1"]);
    command.arg(output);
    command.stdin(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|err| format!("cannot run ffmpeg to write the PNG: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&frame.data)
            .map_err(|err| format!("cannot pass the frame to ffmpeg: {err}"))?;
    }
    let status = child.wait().map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg could not write {}", output.display()))
    }
}
