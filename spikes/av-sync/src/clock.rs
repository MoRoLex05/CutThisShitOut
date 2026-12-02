//! The audio-master clock (ADR 0003, "Clock and A/V sync").
//!
//! The audio callback is the only writer. After handing a buffer to the device it publishes an
//! **anchor**: "media sample `anchor_pos` becomes audible at wall time `anchor_ns`". Any other
//! thread can then ask "which media position is audible right now?" by extrapolating from the
//! anchor at exactly 48000 samples per second:
//!
//! ```text
//!   position(now) = anchor_pos + (now - anchor_ns) * RATE        clamped to [floor_pos, ceil_pos]
//! ```
//!
//! - `anchor_ns` is usually *in the future* (the device latency), so the formula extrapolates
//!   backwards into audio handed over in earlier callbacks. That is valid as long as that earlier
//!   audio was contiguous, which is what `floor_pos` guards: after a start, seek, resume or
//!   underrun the callback raises `floor_pos` to the first new sample, so the clock *holds* until
//!   the new audio is really audible instead of running ahead of it.
//! - `ceil_pos` is the end of the real audio handed over so far. If the ring buffer runs dry, the
//!   clock stops there, so video waits for audio instead of running away from it.
//!
//! The values are published with a *seqlock* (sequence counter + plain atomics), so the real-time
//! writer never blocks and readers simply retry if they caught a half-written update. No `unsafe`.

use crate::time::{RATE, TICKS_PER_SAMPLE, TICKS_PER_SECOND};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering, fence};

#[derive(Clone, Copy, Debug, Default)]
pub struct Anchor {
    /// Seek generation the anchored audio belongs to.
    pub generation: u32,
    /// Wall time (mono ns) at which `anchor_pos` is audible.
    pub anchor_ns: u64,
    /// Media position in samples.
    pub anchor_pos: i64,
    /// The clock never reports less than this (samples).
    pub floor_pos: i64,
    /// The clock never reports more than this (samples, exclusive end of handed-over audio).
    pub ceil_pos: i64,
}

#[derive(Default)]
pub struct AudioClock {
    seq: AtomicU64,
    generation: AtomicU32,
    anchor_ns: AtomicU64,
    anchor_pos: AtomicI64,
    floor_pos: AtomicI64,
    ceil_pos: AtomicI64,
}

impl AudioClock {
    /// Called only from the audio callback (single writer). Never blocks.
    pub fn publish(&self, a: Anchor) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed); // odd = write in progress
        fence(Ordering::Release);
        self.generation.store(a.generation, Ordering::Relaxed);
        self.anchor_ns.store(a.anchor_ns, Ordering::Relaxed);
        self.anchor_pos.store(a.anchor_pos, Ordering::Relaxed);
        self.floor_pos.store(a.floor_pos, Ordering::Relaxed);
        self.ceil_pos.store(a.ceil_pos, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release); // even = consistent
    }

    /// Consistent copy of the latest anchor (retries while a write is in progress).
    pub fn anchor(&self) -> Anchor {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let a = Anchor {
                generation: self.generation.load(Ordering::Relaxed),
                anchor_ns: self.anchor_ns.load(Ordering::Relaxed),
                anchor_pos: self.anchor_pos.load(Ordering::Relaxed),
                floor_pos: self.floor_pos.load(Ordering::Relaxed),
                ceil_pos: self.ceil_pos.load(Ordering::Relaxed),
            };
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == s1 {
                return a;
            }
        }
    }
}

impl Anchor {
    /// Audible media position in **ticks** at wall time `now_ns`. Integer math only:
    /// ticks = anchor_pos * TICKS_PER_SAMPLE + (now - anchor) [ns] * TICKS_PER_SECOND / 1e9.
    pub fn ticks_at(&self, now_ns: u64) -> i64 {
        let dt_ns = now_ns as i128 - self.anchor_ns as i128;
        let t = self.anchor_pos as i128 * TICKS_PER_SAMPLE as i128
            + (dt_ns * TICKS_PER_SECOND as i128).div_euclid(1_000_000_000);
        let lo = self.floor_pos as i128 * TICKS_PER_SAMPLE as i128;
        let hi = self.ceil_pos as i128 * TICKS_PER_SAMPLE as i128;
        t.clamp(lo, hi.max(lo)) as i64
    }
}

/// Wall time (mono ns) at which media sample `pos` of a buffer is audible, given that
/// sample `first_pos` of that buffer is audible at `first_ns`.
pub fn audible_ns(first_ns: u64, first_pos: i64, pos: i64) -> u64 {
    first_ns + ((pos - first_pos) as u128 * 1_000_000_000 / RATE as u128) as u64
}
