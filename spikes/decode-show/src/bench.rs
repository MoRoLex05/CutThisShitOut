//! `bench`: how fast can we decode (and prepare preview frames) when nothing waits for the clock?
//!
//! Stages:
//!   decode    VAAPI: frames stay on the GPU (pure decode). Software: same as `download`.
//!   download  + copy each VAAPI frame to RAM (NV12), into a fresh frame each time.
//!   download-reuse  same, but into one reused frame (no new allocation per frame).
//!   preview   + scale to <= max_side, rotate upright, pack into one buffer (what playback sends to GTK).

use crate::convert::PreviewConverter;
use crate::decoder::VideoDecoder;
use crate::index::pts_to_ticks;
use crate::probe;
use crate::stats::{cpu_line, process_cpu};
use std::time::{Duration, Instant};

/// `rotate: false` skips the CPU rotation (same pixel count), to measure what rotating costs.
pub fn run(path: &str, hw: bool, threads: usize, stage: &str, max_frames: usize, max_side: u32, rotate: bool) {
    let info = probe::probe(path).expect("probe");
    let mut dec = VideoDecoder::open(path, hw, threads).expect("open");
    let rotation = if rotate { info.rotation } else { crate::probe::Rotation::None };
    let mut conv = PreviewConverter::new(max_side, rotation);
    let (cpu0, t0) = (process_cpu(), Instant::now());
    let mut n = 0;
    let mut hw_frames = 0;
    let mut convert_time = Duration::ZERO;
    let mut out_size = (0, 0);
    let mut reused = ffmpeg_next::frame::Video::empty();
    while n < max_frames {
        let d = match stage {
            "decode" | "download-reuse" => dec.next_frame_no_download(),
            _ => dec.next_frame(),
        }
        .expect("decode");
        let Some(d) = d else { break };
        n += 1;
        hw_frames += d.was_hw as usize;
        if stage == "download-reuse" && d.was_hw {
            crate::vaapi::download_into(&d.frame, &mut reused).expect("download");
        }
        if stage == "preview" {
            let c0 = Instant::now();
            let p = conv
                .convert(&d.frame, d.pts, pts_to_ticks(d.pts, dec.time_base))
                .expect("convert");
            convert_time += c0.elapsed();
            out_size = (p.width, p.height);
        }
    }
    let (cpu, wall) = (process_cpu() - cpu0, t0.elapsed());
    println!(
        "bench {} [{}{}] stage={stage}{}: {n} frames ({hw_frames} via VAAPI) {:.1} fps; {}{}",
        path.rsplit('/').next().unwrap_or(path),
        if dec.hw_attached { "vaapi" } else { "sw" },
        if dec.hw_attached { String::new() } else { format!(", {threads} threads") },
        if rotate { "" } else { " (no rotation)" },
        n as f64 / wall.as_secs_f64(),
        cpu_line(cpu, wall),
        if stage == "preview" {
            format!(
                "; preview {}x{}, scale+rotate {:.2} ms/frame",
                out_size.0,
                out_size.1,
                convert_time.as_secs_f64() * 1000.0 / n.max(1) as f64
            )
        } else {
            String::new()
        }
    );
}
