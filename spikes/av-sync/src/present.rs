//! Headless presenter: stands in for the GTK preview widget and its frame clock.
//!
//! It ticks at 60 Hz (like a 60 Hz display). On every tick it:
//! 1. reads the clock: the audio clock while playing; the seek target while a seek is in
//!    flight; a frozen value while paused with the stream stopped,
//! 2. takes the newest queued frame whose time is <= clock and drops older ones
//!    (ADR 0003: "late frames are skipped"),
//! 3. "shows" it, which here just means recording the time and frame in a log.

use crate::audio::AudioShared;
use crate::time::mono_ns;
use crate::video::{ClockView, VideoFrame};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Set by the control thread (the UI thread in the real app).
#[derive(Clone, Copy, Debug, Default)]
pub struct PlayState {
    pub want_gen: u32,
    /// Where the current generation starts (seek target), in ticks.
    pub seek_target: i64,
    /// Frozen clock while paused with the audio stream stopped ("stop" pause mode).
    pub hold: Option<i64>,
}

/// One tick of the display.
#[derive(Clone, Copy, Debug)]
pub struct Tick {
    pub now_ns: u64,
    /// How late the tick woke up versus its deadline.
    pub wake_late_ns: u64,
    pub generation: u32,
    pub clock_ticks: i64,
    /// True if the clock came from audio (not a hold / seek target).
    pub from_audio: bool,
    pub shown_pts: Option<i64>,
}

/// A frame becoming visible.
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    pub now_ns: u64,
    pub generation: u32,
    pub pts_ticks: i64,
    pub flash: bool,
}

#[derive(Default)]
pub struct PresenterLog {
    pub ticks: Vec<Tick>,
    pub shown: Vec<Shown>,
    /// Frames that were due but replaced by a newer due frame in the same tick: never shown.
    pub skipped: u64,
    /// Frames from an older seek generation, thrown away.
    pub stale: u64,
}

pub const REFRESH_HZ: u64 = 60;

pub fn spawn(
    rx: Receiver<VideoFrame>,
    audio: Arc<AudioShared>,
    state: Arc<Mutex<PlayState>>,
    view: Arc<ClockView>,
    quit: Arc<AtomicBool>,
) -> JoinHandle<PresenterLog> {
    std::thread::Builder::new()
        .name("presenter".into())
        .spawn(move || {
            let mut log = PresenterLog::default();
            let mut lookahead: Option<VideoFrame> = None; // one frame peeked from the queue
            let mut current: Option<VideoFrame> = None; // on screen
            let start = mono_ns();
            let mut k: u64 = 0;
            while !quit.load(Ordering::Relaxed) {
                // Sleep until tick k (exact integer schedule, no drift).
                k += 1;
                let deadline = start + k * 1_000_000_000 / REFRESH_HZ;
                let now = mono_ns();
                if deadline > now {
                    std::thread::sleep(Duration::from_nanos(deadline - now));
                }
                let now = mono_ns();
                let st = *state.lock().unwrap();

                // 1. Which media time is "now"?
                let anchor = audio.clock.anchor();
                // `anchor_ns != 0` means the callback has published audio of this generation.
                let (clock, from_audio) = match st.hold {
                    Some(h) => (h, false),
                    None if anchor.generation == st.want_gen && anchor.anchor_ns != 0 => (anchor.ticks_at(now), true),
                    None => (st.seek_target, false), // seek in flight / not started: hold at the target
                };
                view.generation.store(st.want_gen, Ordering::Release);
                view.ticks.store(clock, Ordering::Release);

                // A new generation invalidates what is on screen as a reference for skipping.
                if current.is_some_and(|c| c.generation != st.want_gen) {
                    current = None;
                }

                // 2. Newest due frame wins; older due frames are skipped.
                let mut candidate: Option<VideoFrame> = None;
                loop {
                    if lookahead.is_none() {
                        match rx.try_recv() {
                            Ok(f) => lookahead = Some(f),
                            Err(_) => break,
                        }
                    }
                    let f = lookahead.unwrap();
                    if f.generation != st.want_gen {
                        log.stale += 1;
                        lookahead = None;
                        continue;
                    }
                    if f.pts_ticks <= clock {
                        if candidate.replace(f).is_some() {
                            log.skipped += 1;
                        }
                        lookahead = None;
                        continue;
                    }
                    break; // not due yet: stays in `lookahead` for a later tick
                }

                // 3. Show it.
                if let Some(c) = candidate {
                    log.shown.push(Shown { now_ns: now, generation: c.generation, pts_ticks: c.pts_ticks, flash: c.flash });
                    current = Some(c);
                }
                log.ticks.push(Tick {
                    now_ns: now,
                    wake_late_ns: now.saturating_sub(deadline),
                    generation: st.want_gen,
                    clock_ticks: clock,
                    from_audio,
                    shown_pts: current.map(|c| c.pts_ticks),
                });
            }
            log
        })
        .expect("spawn presenter")
}
