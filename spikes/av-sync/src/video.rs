//! Video decoder thread: decodes ahead into a small bounded queue (ADR 0003: "about 4-8 frames").
//!
//! Late-frame handling happens in two places:
//! 1. **Presenter** (the ADR rule): on each display tick show the newest queued frame whose time
//!    is <= clock; older ones are skipped.
//! 2. **Decoder** (added by this spike, see RESULTS.md): the decoder holds each frame until the
//!    next one is decoded, because only then does it know when the frame *ends*. If the next
//!    frame is already due, the held frame can never be shown, so it is dropped *before* paying
//!    for conversion/upload. If the decoder falls far behind, it also stops decoding
//!    non-reference frames until it catches up. Without this, a slow decoder makes video lag
//!    further and further behind audio, because the presenter can only skip frames it has.

use crate::audio::Seek;
use crate::time::{TICKS_PER_SECOND, mono_ns, pts_to_ticks, ticks_to_us};
use ffmpeg_next as ffmpeg;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Duration;

/// What the presenter receives. In the real app this carries NV12 texture data.
#[derive(Clone, Copy, Debug)]
pub struct VideoFrame {
    pub generation: u32,
    pub pts_ticks: i64,
    /// Is this the white flash frame? (mean luma > 128)
    pub flash: bool,
}

/// The clock value the presenter used on its last tick, so the decoder can tell what is late.
#[derive(Default)]
pub struct ClockView {
    pub generation: AtomicU32,
    pub ticks: AtomicI64,
}

#[derive(Default, Debug)]
pub struct VideoDecStats {
    pub decoded: u64,
    pub sent: u64,
    /// Dropped at the decoder because the next frame was already due (never sent).
    pub dropped_late: u64,
    /// Dropped while decoding forward from the keyframe to a seek target.
    pub dropped_preroll: u64,
    /// How many times the decoder switched to skipping non-reference frames to catch up.
    pub catch_up_episodes: u64,
    /// Flash frame timestamps (ticks) seen in the first pass (before any seek).
    pub flash_pts: Vec<i64>,
}

pub struct VideoOptions {
    /// Simulated per-frame "prepare" cost (scale/convert/upload), in ms. 0 = none.
    pub prepare_ms: u64,
    /// Enable decoder-side dropping and non-reference skipping (see module docs).
    pub decoder_drops: bool,
}

fn is_flash(frame: &ffmpeg::frame::Video) -> bool {
    // Average of a 16 px grid over the luma plane. Black = 16, white = 235.
    let (w, h, stride) = (frame.width() as usize, frame.height() as usize, frame.stride(0));
    let y = frame.data(0);
    let (mut sum, mut n) = (0u64, 0u64);
    for row in (0..h).step_by(16) {
        for col in (0..w).step_by(16) {
            sum += y[row * stride + col] as u64;
            n += 1;
        }
    }
    sum / n.max(1) > 128
}

pub fn spawn_decoder(
    path: String,
    tx: SyncSender<VideoFrame>,
    seeks: Receiver<Seek>,
    view: Arc<ClockView>,
    quit: Arc<AtomicBool>,
    opts: VideoOptions,
) -> JoinHandle<VideoDecStats> {
    std::thread::Builder::new()
        .name("video-decode".into())
        .spawn(move || {
            let mut stats = VideoDecStats::default();
            let mut ictx = ffmpeg::format::input(&path).expect("open input");
            let stream = ictx.streams().best(ffmpeg::media::Type::Video).expect("no video stream");
            let idx = stream.index();
            let tb = stream.time_base();
            let mut ctx = ffmpeg::codec::context::Context::from_parameters(stream.parameters()).expect("ctx");
            // ADR 0003: cap FFmpeg's own decoder threads at 2 on this 4-thread laptop.
            ctx.set_threading(ffmpeg::codec::threading::Config {
                kind: ffmpeg::codec::threading::Type::Frame,
                count: 2,
                ..Default::default()
            });
            let mut dec = ctx.decoder().video().expect("video decoder");

            let mut generation = 0u32;
            let mut target: i64 = 0; // ticks; seek target of the current generation
            let mut held: Option<VideoFrame> = None; // newest decoded frame, end time unknown yet
            let mut pending: Option<VideoFrame> = None; // prepared, waiting for queue space
            let mut eof_sent = false;
            let mut drained = false;
            let mut skipping = false;
            let mut first_pass = true;
            // Running average of how long it takes from "decide to keep a frame" until it is
            // queued (convert/upload + waiting). A frame is only worth preparing if it is still
            // current when it is ready, so lateness is judged against `clock + lead`.
            let mut lead_ns: u64 = 0;
            let mut frame = ffmpeg::frame::Video::empty();

            while !quit.load(Ordering::Relaxed) {
                let mut seek = None;
                while let Ok(s) = seeks.try_recv() {
                    seek = Some(s); // newest wins
                }
                if let Some(s) = seek {
                    let us = ticks_to_us(s.target_ticks);
                    if let Err(e) = ictx.seek(us, ..us) {
                        eprintln!("video seek failed: {e}");
                    }
                    dec.flush();
                    dec.skip_frame(ffmpeg::codec::discard::Discard::Default);
                    skipping = false;
                    generation = s.generation;
                    target = s.target_ticks;
                    held = None;
                    pending = None;
                    eof_sent = false;
                    drained = false;
                    first_pass = false;
                }

                // 1. A prepared frame waits for queue space (bounded queue = natural back-pressure).
                if let Some(f) = pending.take() {
                    match tx.try_send(f) {
                        Ok(()) => stats.sent += 1,
                        Err(TrySendError::Full(f)) => {
                            pending = Some(f);
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                    continue;
                }

                // 2. Next decoded frame, feeding packets when the decoder wants more.
                match dec.receive_frame(&mut frame) {
                    Ok(()) => {}
                    Err(ffmpeg::Error::Eof) => {
                        if !drained {
                            drained = true;
                            if let Some(h) = held.take() {
                                pending = Some(h); // last frame of the file
                            }
                        } else {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        continue;
                    }
                    Err(_) => {
                        // EAGAIN: needs input.
                        if eof_sent {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        let mut pkt = ffmpeg::Packet::empty();
                        match pkt.read(&mut ictx) {
                            Ok(()) if pkt.stream() == idx => {
                                let _ = dec.send_packet(&pkt);
                            }
                            Ok(()) => {}
                            Err(_) => {
                                let _ = dec.send_eof();
                                eof_sent = true;
                            }
                        }
                        continue;
                    }
                }

                stats.decoded += 1;
                let pts = frame.timestamp().or(frame.pts()).unwrap_or(0);
                let f = VideoFrame {
                    generation,
                    pts_ticks: pts_to_ticks(pts, tb.numerator(), tb.denominator()),
                    flash: is_flash(&frame),
                };
                if first_pass && f.flash {
                    stats.flash_pts.push(f.pts_ticks);
                }

                // The time the presenter is at (if it is on our generation), never before the target.
                let clock = if view.generation.load(Ordering::Acquire) == generation {
                    view.ticks.load(Ordering::Acquire).max(target)
                } else {
                    target
                };

                if let Some(h) = held.take() {
                    // `h` lasts until `f` starts. If `f` is already due, `h` can never be shown.
                    if h.pts_ticks < target && f.pts_ticks <= target {
                        stats.dropped_preroll += 1;
                    } else if opts.decoder_drops
                        // i128: 45 ms in ns x 254e9 ticks/s overflows i64 (this bug happened here once)
                        && f.pts_ticks as i128 <= clock as i128 + lead_ns as i128 * TICKS_PER_SECOND as i128 / 1_000_000_000
                    {
                        stats.dropped_late += 1; // would already be replaced by `f` when ready
                    } else {
                        let t0 = mono_ns();
                        if opts.prepare_ms > 0 {
                            std::thread::sleep(Duration::from_millis(opts.prepare_ms)); // fake convert+upload
                        }
                        lead_ns = (lead_ns * 7 + (mono_ns() - t0)) / 8;
                        pending = Some(h);
                    }
                }
                held = Some(f);

                // Catch-up: far behind the clock -> stop decoding non-reference frames for a while.
                // Never during seek pre-roll (pts < target): the target frame itself may be a
                // non-reference B-frame, and skipping it would show the wrong frame.
                if opts.decoder_drops && f.pts_ticks >= target {
                    let lag = clock - f.pts_ticks;
                    if !skipping && lag > TICKS_PER_SECOND * 150 / 1000 {
                        dec.skip_frame(ffmpeg::codec::discard::Discard::NonReference);
                        skipping = true;
                        stats.catch_up_episodes += 1;
                    } else if skipping && lag < TICKS_PER_SECOND * 40 / 1000 {
                        dec.skip_frame(ffmpeg::codec::discard::Discard::Default);
                        skipping = false;
                    }
                }
            }
            stats
        })
        .expect("spawn video decoder")
}
