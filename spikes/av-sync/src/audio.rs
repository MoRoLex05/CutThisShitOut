//! Audio: a decoder thread that fills an `rtrb` ring buffer, and the cpal output callback that
//! empties it and drives the audio-master clock.
//!
//! ```text
//!  audio decoder thread ──(rtrb ring of AudioFrame)──► cpal callback ──► device
//!        ▲ Seek{generation, target}                       │ publishes Anchor
//!        │                                                ▼
//!     control                                         AudioClock ◄── presenter, video decoder
//! ```
//!
//! Seeking without stale audio: every frame in the ring carries the seek **generation** it was
//! decoded for. When the control thread bumps `want_gen`, the callback fades the old audio out
//! over 5 ms, throws away the rest of the old generation still in the ring, and fades the new
//! audio in. Nothing old is played after the fade, and there is no hard cut, so no click.
//!
//! Soft pause: the callback fades out over 5 ms, then outputs silence *without consuming* the
//! ring. Resume fades back in from exactly where it stopped. The stream keeps running.

use crate::clock::{Anchor, AudioClock};
use crate::time::{RATE, TICKS_PER_SAMPLE, mono_ns, pts_to_samples, ticks_to_us};
use cpal::traits::{DeviceTrait, HostTrait};
use ffmpeg_next as ffmpeg;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

/// One stereo sample frame in the ring, tagged with its seek generation and media position.
#[derive(Clone, Copy, Default)]
pub struct AudioFrame {
    pub generation: u32,
    pub left: f32,
    pub right: f32,
    /// Media position in samples (48 kHz).
    pub pos: i64,
}

/// Ring capacity: 0.5 s of audio. Enough to ride out a decoder stall under load.
pub const RING_FRAMES: usize = RATE as usize / 2;
/// Fade length for pause/seek: 240 frames = 5 ms. Short enough to feel instant, long enough not to click.
const FADE_FRAMES: f32 = 240.0;

/// State shared between control thread, decoder thread and callback. Atomics only.
#[derive(Default)]
pub struct AudioShared {
    pub want_gen: AtomicU32,
    pub soft_paused: AtomicBool,
    pub clock: AudioClock,
    /// Silence output because the ring ran dry *after* audio of this generation had started.
    pub underrun_frames: AtomicU64,
    pub cpal_errors: AtomicU64,
    /// Set by the decoder at end of file, so running dry there is not counted as an underrun.
    pub decoder_eof: AtomicBool,
}

#[derive(Clone, Copy)]
pub struct Seek {
    pub generation: u32,
    pub target_ticks: i64,
}

/// One record per audio callback, sent to the analysis through a second ring (no allocation).
#[derive(Clone, Copy, Default, Debug)]
pub struct CbRecord {
    pub now_ns: u64,
    /// cpal's `playback - callback`: how long until the first sample of this buffer is audible.
    pub delay_ns: u64,
    /// cpal's raw StreamInstants, to check how they relate to our own clock.
    pub cb_si_ns: u64,
    pub frames: u32,
    pub want_gen: u32,
    /// Contiguous run of current-generation frames in this buffer: start index, length, first pos.
    pub run_start: u32,
    pub run_len: u32,
    pub first_pos: i64,
    /// Wall time at which `first_pos` is audible (what was published to the clock).
    pub anchor_ns: u64,
    pub underrun: u32,
    pub discarded: u32,
    /// Fade-outs that had to be cut short because new audio was already next in the ring.
    pub abrupt: u32,
}

// ---------------------------------------------------------------------------------------------
// Output stream
// ---------------------------------------------------------------------------------------------

pub struct OutputInfo {
    pub host: String,
    pub device: String,
}

/// Opens the output device and starts a stream whose callback reads `ring`.
pub fn start_output(
    host_name: &str,
    device_filter: Option<&str>,
    volume: f32,
    stream_anchor: bool,
    mut ring: rtrb::Consumer<AudioFrame>,
    mut log: rtrb::Producer<CbRecord>,
    shared: Arc<AudioShared>,
) -> Result<(cpal::Stream, OutputInfo), Box<dyn std::error::Error>> {
    let host_id = cpal::available_hosts()
        .into_iter()
        .find(|id| id.name().eq_ignore_ascii_case(host_name))
        .ok_or_else(|| format!("audio host '{host_name}' not compiled in; available: {:?}", cpal::available_hosts()))?;
    let host = cpal::host_from_id(host_id)?;
    let device = match device_filter {
        None => host.default_output_device().ok_or("no default output device")?,
        Some(f) => host
            .output_devices()?
            .find(|d| d.description().map(|x| x.name().contains(f)).unwrap_or(false))
            .ok_or_else(|| format!("no output device matching '{f}'"))?,
    };
    let device_name = device.description().map(|d| d.name().to_string()).unwrap_or_default();
    let config = cpal::StreamConfig {
        channels: 2,
        sample_rate: RATE,
        buffer_size: cpal::BufferSize::Default,
    };

    // ---- everything below the `move` is owned by the real-time callback ----
    let cb_shared = shared.clone();
    let mut cur_gen: u32 = 0;
    let mut gain: f32 = 0.0; // starts silent and fades in
    let mut gen_started = false; // has real audio of `cur_gen` been played yet?
    let mut floor_pos: i64 = 0;
    let mut prev_tail_anchored = false; // did the previous buffer end with current-gen audio?
    let mut prev_end_pos: i64 = i64::MIN;
    let mut prev_gen: u32 = u32::MAX;
    // `--anchor stream`: offset between cpal's callback instant and our clock, as a slowly leaking
    // minimum (the minimum is the callback that ran with the least scheduling delay).
    let mut min_off: Option<i128> = None;

    let callback = move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
        let now_ns = mono_ns();
        let ts = info.timestamp();
        let delay_ns = ts.playback.saturating_duration_since(ts.callback).as_nanos() as u64;
        // Reference instant that `delay_ns` is measured from, on our clock:
        // - "now": when this callback runs (includes scheduling jitter of the audio thread),
        // - "stream": cpal's callback instant (PipeWire: start of the graph cycle) mapped to our clock.
        let cb_si = ts.callback.as_nanos() as i128;
        let off = now_ns as i128 - cb_si;
        let m = min_off.map_or(off, |m| off.min(m + 2_000)); // leaks 2 us per callback
        min_off = Some(m);
        let ref_ns = if stream_anchor { (cb_si + m) as u64 } else { now_ns };
        let want_gen = cb_shared.want_gen.load(Ordering::Acquire);
        let paused = cb_shared.soft_paused.load(Ordering::Acquire);
        let at_eof = cb_shared.decoder_eof.load(Ordering::Acquire);
        let frames = data.len() / 2;

        let (mut run_start, mut run_len, mut first_pos, mut run_broken) = (0usize, 0usize, 0i64, false);
        let (mut ring_empty, mut underrun, mut discarded, mut abrupt) = (false, 0u32, 0u32, 0u32);

        for i in 0..frames {
            let out = &mut data[2 * i..2 * i + 2];
            // Once the old generation has faded out, switch to the new one.
            if cur_gen != want_gen && gain == 0.0 {
                cur_gen = want_gen;
                gen_started = false;
            }
            // Soft pause, fully faded: output silence and do NOT consume audio.
            if paused && gain == 0.0 {
                out.fill(0.0);
                continue;
            }
            if ring_empty {
                out.fill(0.0);
                if gen_started && cur_gen == want_gen && !paused && !at_eof {
                    underrun += 1;
                }
                continue;
            }
            // After a seek or resume-by-seek: wait until enough new audio is queued. Otherwise the
            // callback may start the new audio and run dry a few ms later (an audible hole that the
            // first test run found). Stale frames are dropped first so they don't count.
            if !gen_started && cur_gen == want_gen {
                while let Ok(f) = ring.peek() {
                    if f.generation >= cur_gen {
                        break;
                    }
                    let _ = ring.pop();
                    discarded += 1;
                }
                if ring.slots() < 2 * frames && !at_eof {
                    out.fill(0.0);
                    ring_empty = true; // silence for the rest of this buffer; not an underrun
                    continue;
                }
            }
            // Next frame of the current generation; frames of older generations are discarded.
            let frame = loop {
                match ring.pop() {
                    Ok(f) if f.generation < cur_gen => discarded += 1,
                    Ok(f) => break Some(f),
                    Err(_) => break None,
                }
            };
            let Some(f) = frame else {
                ring_empty = true; // don't retry within this callback: keeps the "run" contiguous
                out.fill(0.0);
                if gen_started && cur_gen == want_gen && !paused && !at_eof {
                    underrun += 1;
                }
                continue;
            };
            if f.generation > cur_gen {
                // New audio arrived before the old one finished fading. Rare; cut the fade short.
                cur_gen = f.generation;
                gen_started = false;
                gain = 0.0;
                abrupt += 1;
            }
            let target = if paused || cur_gen != want_gen { 0.0 } else { 1.0 };
            gain = if target > gain { (gain + 1.0 / FADE_FRAMES).min(1.0) } else { (gain - 1.0 / FADE_FRAMES).max(0.0) };
            out[0] = f.left * gain * volume;
            out[1] = f.right * gain * volume;

            if f.generation == want_gen {
                gen_started = true;
                if run_len == 0 && !run_broken {
                    run_start = i;
                    first_pos = f.pos;
                    run_len = 1;
                } else if !run_broken && i == run_start + run_len && f.pos == first_pos + run_len as i64 {
                    run_len += 1;
                } else {
                    run_broken = true; // keep the anchor on the first contiguous run only
                }
            }
        }

        // Publish the clock anchor: sample `first_pos` is audible at ref + delay + run_start.
        let mut anchor_ns = 0;
        if run_len > 0 {
            anchor_ns = ref_ns + delay_ns + (run_start as u64 * 1_000_000_000 / RATE as u64);
            let contiguous = run_start == 0 && prev_tail_anchored && prev_gen == want_gen && first_pos == prev_end_pos;
            if !contiguous {
                // Start, seek, resume or underrun recovery: hold the clock here until audible.
                floor_pos = first_pos;
            }
            let ceil_pos = first_pos + run_len as i64;
            cb_shared.clock.publish(Anchor { generation: want_gen, anchor_ns, anchor_pos: first_pos, floor_pos, ceil_pos });
            prev_tail_anchored = !run_broken && run_start + run_len == frames;
            prev_end_pos = ceil_pos;
            prev_gen = want_gen;
        } else {
            prev_tail_anchored = false;
        }
        if underrun > 0 {
            cb_shared.underrun_frames.fetch_add(underrun as u64, Ordering::Relaxed);
        }
        let _ = log.push(CbRecord {
            now_ns,
            delay_ns,
            cb_si_ns: ts.callback.as_nanos() as u64,
            frames: frames as u32,
            want_gen,
            run_start: run_start as u32,
            run_len: run_len as u32,
            first_pos,
            anchor_ns,
            underrun,
            discarded,
            abrupt,
        });
    };

    let err_shared = shared.clone();
    let stream = device.build_output_stream::<f32, _, _>(
        config,
        callback,
        move |e| {
            err_shared.cpal_errors.fetch_add(1, Ordering::Relaxed);
            eprintln!("cpal stream error at {:.1} ms: {e}", mono_ns() as f64 / 1e6);
        },
        None,
    )?;
    Ok((stream, OutputInfo { host: host_id.name().to_string(), device: device_name }))
}

// ---------------------------------------------------------------------------------------------
// Decoder thread
// ---------------------------------------------------------------------------------------------

#[derive(Default, Debug)]
pub struct AudioDecStats {
    /// Beep onsets found in the decoded audio (media sample positions), first decode pass only.
    pub onsets: Vec<i64>,
    pub first_pts_samples: Option<i64>,
    pub frames_pushed: u64,
}

/// Simple beep onset detector: a sample above the threshold after >= 0.1 s of quiet.
struct OnsetDetector {
    quiet: u32,
}
impl OnsetDetector {
    fn feed(&mut self, x: f32) -> bool {
        if x.abs() > 0.02 {
            let onset = self.quiet >= RATE / 10;
            self.quiet = 0;
            onset
        } else {
            self.quiet = self.quiet.saturating_add(1);
            false
        }
    }
}

pub fn spawn_decoder(
    path: String,
    mut ring: rtrb::Producer<AudioFrame>,
    seeks: Receiver<Seek>,
    quit: Arc<AtomicBool>,
    ready: Sender<()>,
    shared: Arc<AudioShared>,
) -> JoinHandle<AudioDecStats> {
    std::thread::Builder::new()
        .name("audio-decode".into())
        .spawn(move || {
            let mut stats = AudioDecStats::default();
            let mut ictx = ffmpeg::format::input(&path).expect("open input");
            let stream = ictx.streams().best(ffmpeg::media::Type::Audio).expect("no audio stream");
            let idx = stream.index();
            let tb = stream.time_base();
            let mut dec = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
                .and_then(|c| c.decoder().audio())
                .expect("audio decoder");
            let mut generation = 0u32;
            let mut trim_before: i64 = 0; // samples; drop decoded audio before the seek target
            let mut pending: Vec<AudioFrame> = Vec::with_capacity(4096);
            let mut pending_at = 0usize;
            let mut eof = false;
            let mut detector = OnsetDetector { quiet: u32::MAX };
            let mut first_pass = true; // only record onsets before the first seek
            let mut frame = ffmpeg::frame::Audio::empty();
            let mut sent_ready = false;

            while !quit.load(Ordering::Relaxed) {
                // Scrub coalescing: only the newest seek matters.
                let mut seek = None;
                while let Ok(s) = seeks.try_recv() {
                    seek = Some(s);
                }
                if let Some(s) = seek {
                    let us = ticks_to_us(s.target_ticks);
                    if let Err(e) = ictx.seek(us, ..us) {
                        eprintln!("audio seek failed: {e}");
                    }
                    dec.flush();
                    generation = s.generation;
                    trim_before = s.target_ticks.div_euclid(TICKS_PER_SAMPLE);
                    pending.clear();
                    pending_at = 0;
                    eof = false;
                    shared.decoder_eof.store(false, Ordering::Release);
                    first_pass = false;
                }

                // 1. Hand decoded audio to the ring. If it's full, wait a bit (poll; rtrb never blocks).
                if pending_at < pending.len() {
                    let n = ring.slots().min(pending.len() - pending_at);
                    for f in &pending[pending_at..pending_at + n] {
                        let _ = ring.push(*f);
                    }
                    pending_at += n;
                    stats.frames_pushed += n as u64;
                    if pending_at < pending.len() {
                        if !sent_ready && ring.slots() == 0 {
                            let _ = ready.send(());
                            sent_ready = true;
                        }
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    pending.clear();
                    pending_at = 0;
                }
                if eof {
                    shared.decoder_eof.store(true, Ordering::Release); // everything is in the ring
                    if !sent_ready {
                        let _ = ready.send(());
                        sent_ready = true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }

                // 2. Read one packet, decode, convert to tagged interleaved frames.
                let mut pkt = ffmpeg::Packet::empty();
                match pkt.read(&mut ictx) {
                    Ok(()) => {
                        if pkt.stream() != idx {
                            continue;
                        }
                        let _ = dec.send_packet(&pkt);
                    }
                    Err(_) => {
                        let _ = dec.send_eof();
                        eof = true;
                    }
                }
                while dec.receive_frame(&mut frame).is_ok() {
                    assert_eq!(frame.rate(), RATE, "spike expects 48 kHz audio (no resampler)");
                    let pos0 = pts_to_samples(frame.pts().unwrap_or(0), tb.numerator(), tb.denominator());
                    stats.first_pts_samples.get_or_insert(pos0);
                    let n = frame.samples();
                    // AAC decodes to planar float (FLTP); handle mono/stereo planar and packed float.
                    let (l, r): (Vec<f32>, Vec<f32>) = match frame.format() {
                        ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Planar) => {
                            let l = frame.plane::<f32>(0)[..n].to_vec();
                            let r = if frame.planes() > 1 { frame.plane::<f32>(1)[..n].to_vec() } else { l.clone() };
                            (l, r)
                        }
                        other => panic!("spike handles only planar f32 audio, got {other:?}"),
                    };
                    for k in 0..n {
                        let pos = pos0 + k as i64;
                        if first_pass && detector.feed(l[k]) {
                            stats.onsets.push(pos);
                        }
                        if pos < trim_before {
                            continue;
                        }
                        pending.push(AudioFrame { generation, left: l[k], right: r[k], pos });
                    }
                }
            }
            stats
        })
        .expect("spawn audio decoder")
}
