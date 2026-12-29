//! The audio-master clock (ADR 0003, "Clock and A/V sync").
//!
//! The audio callback is the only writer of the [`Anchor`]: "the sample at `position` is audible at
//! `audible_ns`". Everyone else computes the position at any moment from it:
//!
//! ```text
//! position(at) = position + (at - audible_ns)      clamped to [floor, ceil]
//! ```
//!
//! - `audible_ns` normally lies in the future (the device latency), so the formula reaches back into audio
//!   handed over earlier. `floor` limits that: after a start, seek, resume or underrun it is raised to the
//!   first new sample, so the clock *waits* until the new sound is really heard.
//! - `ceil` is the end of the audio handed over so far. When no more comes, the clock stops there, which is
//!   also how a pause freezes it exactly when the fade-out has been heard.
//!
//! The control side writes a second record ([`Target`]) on every seek. While the anchor still belongs to an
//! older seek, the clock shows the seek target.
//!
//! Wall time is counted in nanoseconds since the clock was created, media time in ticks.

use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::time::Instant;

use cts_core::time::Time;

use super::{RATE, TICKS_PER_SAMPLE};
use crate::clock::ClockReader;

const NANOS: i128 = 1_000_000_000;

/// Some 64-bit values that one thread writes and any thread reads as a consistent set, without a lock
/// (a "seqlock": the counter is odd during a write, and a reader retries if it changed).
struct SeqCell<const N: usize> {
    sequence: AtomicU64,
    values: [AtomicU64; N],
}

impl<const N: usize> SeqCell<N> {
    fn new(values: [u64; N]) -> SeqCell<N> {
        SeqCell {
            sequence: AtomicU64::new(0),
            values: values.map(AtomicU64::new),
        }
    }

    /// Never waits. Only one thread may ever call this.
    fn write(&self, values: [u64; N]) {
        let sequence = self.sequence.load(Ordering::Relaxed);
        self.sequence
            .store(sequence.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        for (cell, value) in self.values.iter().zip(values) {
            cell.store(value, Ordering::Relaxed);
        }
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
    }

    fn read(&self) -> [u64; N] {
        let mut tries = 0u32;
        loop {
            let before = self.sequence.load(Ordering::Acquire);
            if before.is_multiple_of(2) {
                let values = std::array::from_fn(|i| self.values[i].load(Ordering::Relaxed));
                fence(Ordering::Acquire);
                if self.sequence.load(Ordering::Relaxed) == before {
                    return values;
                }
            }
            // A write takes nanoseconds, unless its thread was suspended in the middle: let it run.
            tries += 1;
            if tries.is_multiple_of(64) {
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
    }
}

/// What the audio callback publishes after every buffer with sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Anchor {
    /// The seek this audio belongs to (our own count, see [`Target::epoch`]).
    pub epoch: u64,
    pub audible_ns: i64,
    /// Ticks. The timeline position heard at `audible_ns`.
    pub position: i64,
    /// Ticks. The clock never shows less than this.
    pub floor: i64,
    /// Ticks. The clock never shows more than this.
    pub ceil: i64,
}

impl Anchor {
    fn ticks_at(&self, ns: i64) -> i64 {
        let elapsed = i128::from(ns) - i128::from(self.audible_ns);
        let moved = (elapsed * i128::from(Time::TICKS_PER_SECOND)).div_euclid(NANOS);
        let (floor, ceil) = (i128::from(self.floor), i128::from(self.ceil));
        // Within i64 because both limits are.
        (i128::from(self.position) + moved).clamp(floor, ceil.max(floor)) as i64
    }

    /// When the last sample handed over so far has been heard.
    pub fn end_ns(&self) -> i64 {
        let left = i128::from(self.ceil) - i128::from(self.position);
        let ns = i128::from(self.audible_ns)
            + (left * NANOS).div_euclid(i128::from(Time::TICKS_PER_SECOND));
        i64::try_from(ns).unwrap_or(i64::MAX)
    }
}

/// The last seek.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Target {
    /// Counts our seeks. Separate from the caller's generation, which needn't be unique.
    pub epoch: u64,
    pub generation: u64,
    pub position: Time,
}

/// The clock itself. One writer for the anchor (the audio callback), one for the target (the engine handle).
pub(super) struct AudioClock {
    origin: Instant,
    anchor: SeqCell<5>,
    target: SeqCell<3>,
    /// 0 = the user wants silence, otherwise the number of the current `play` call.
    pub play: AtomicU64,
}

impl AudioClock {
    pub fn new() -> AudioClock {
        AudioClock {
            origin: Instant::now(),
            anchor: SeqCell::new([0; 5]),
            target: SeqCell::new([0; 3]),
            play: AtomicU64::new(0),
        }
    }

    /// `at` on this clock's nanosecond scale; negative before the clock was created.
    pub fn nanos(&self, at: Instant) -> i64 {
        let distance = |d: std::time::Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
        match at.checked_duration_since(self.origin) {
            Some(after) => distance(after),
            None => -distance(self.origin.duration_since(at)),
        }
    }

    /// Audio callback only.
    pub fn publish(&self, anchor: Anchor) {
        self.anchor.write([
            anchor.epoch,
            anchor.audible_ns as u64,
            anchor.position as u64,
            anchor.floor as u64,
            anchor.ceil as u64,
        ]);
    }

    pub fn anchor(&self) -> Anchor {
        let [epoch, audible_ns, position, floor, ceil] = self.anchor.read();
        Anchor {
            epoch,
            audible_ns: audible_ns as i64,
            position: position as i64,
            floor: floor as i64,
            ceil: ceil as i64,
        }
    }

    /// Engine handle only.
    pub fn set_target(&self, target: Target) {
        self.target.write([
            target.epoch,
            target.generation,
            target.position.ticks() as u64,
        ]);
    }

    pub fn target(&self) -> Target {
        let [epoch, generation, position] = self.target.read();
        Target {
            epoch,
            generation,
            position: Time::from_ticks(position as i64),
        }
    }
}

impl ClockReader for AudioClock {
    fn position_at(&self, at: Instant) -> Time {
        let (target, anchor) = (self.target(), self.anchor());
        if anchor.epoch != target.epoch {
            return target.position;
        }
        Time::from_ticks(anchor.ticks_at(self.nanos(at)))
    }

    /// Stays `true` after `pause()` until the end of the fade-out has been heard (about one device latency),
    /// because the position moves until then.
    fn is_playing(&self) -> bool {
        if self.play.load(Ordering::Acquire) != 0 {
            return true;
        }
        let anchor = self.anchor();
        anchor.epoch == self.target().epoch && self.nanos(Instant::now()) < anchor.end_ns()
    }

    fn generation(&self) -> u64 {
        self.target().generation
    }
}

/// Steadies the reported "this buffer is audible at" times. The device plays without gaps, so each buffer
/// follows the previous one; the reports wobble around that (up to 29 ms with ALSA, spike S3).
///
/// Follows the reports slowly, by at most [`Self::MAX_STEP`] per buffer, so the clock never jumps visibly.
/// Only a big difference (the stream was stopped, or the device changed) is taken over at once.
#[derive(Default)]
pub(super) struct Smoother {
    /// When the buffer after the last one should be audible.
    expected: Option<i64>,
}

impl Smoother {
    const MAX_STEP: i64 = 500_000;
    const JUMP: i64 = 80_000_000;

    pub fn next(&mut self, reported_ns: i64, frames: usize) -> i64 {
        let start = match self.expected {
            Some(expected) if (reported_ns - expected).abs() < Self::JUMP => {
                expected + ((reported_ns - expected) / 16).clamp(-Self::MAX_STEP, Self::MAX_STEP)
            }
            _ => reported_ns,
        };
        self.expected = Some(start.saturating_add(frames_to_ns(frames)));
        start
    }
}

fn frames_to_ns(frames: usize) -> i64 {
    i64::try_from(frames as i128 * NANOS / i128::from(RATE)).unwrap_or(i64::MAX)
}

/// The timeline time of sample number `sample`, saturating at the ends of the `Time` range.
pub(super) fn sample_time(sample: i64) -> Time {
    Time::from_ticks(sample.saturating_mul(TICKS_PER_SAMPLE))
}

/// The first sample that starts at or after `t`.
pub(super) fn sample_at_or_after(t: Time) -> i64 {
    let ticks = t.ticks();
    ticks.div_euclid(TICKS_PER_SAMPLE) + i64::from(ticks.rem_euclid(TICKS_PER_SAMPLE) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_position_waits_at_the_floor_and_stops_at_the_ceiling() {
        let clock = AudioClock::new();
        let at = |ms: u64| clock.origin + Duration::from_millis(ms);
        clock.set_target(Target {
            epoch: 1,
            generation: 77,
            position: sample_time(48_000),
        });
        assert_eq!(clock.position_at(at(5000)), sample_time(48_000));
        assert_eq!(clock.generation(), 77);
        assert!(!clock.is_playing());

        clock.publish(Anchor {
            epoch: 1,
            audible_ns: 100_000_000,
            position: sample_time(48_000).ticks(),
            floor: sample_time(48_000).ticks(),
            ceil: sample_time(48_960).ticks(),
        });
        assert_eq!(clock.position_at(at(0)), sample_time(48_000));
        assert_eq!(clock.position_at(at(100)), sample_time(48_000));
        assert_eq!(clock.position_at(at(110)), sample_time(48_480));
        assert_eq!(clock.position_at(at(500)), sample_time(48_960));
        assert_eq!(clock.anchor().end_ns(), 120_000_000);
        assert_eq!(
            clock.position_at(clock.origin - Duration::from_secs(1)),
            sample_time(48_000)
        );
    }

    #[test]
    fn hours_of_nanoseconds_do_not_overflow() {
        let anchor = Anchor {
            epoch: 0,
            audible_ns: 0,
            position: 0,
            floor: 0,
            ceil: i64::MAX,
        };
        let day = 86_400_000_000_000;
        assert_eq!(anchor.ticks_at(day), 86_400 * Time::TICKS_PER_SECOND);
        assert_eq!(anchor.ticks_at(i64::MAX), i64::MAX);
    }

    #[test]
    fn wobbling_reports_become_small_steps() {
        // The ALSA pattern of spike S3: the reported latency saw-tooths between 16 and 48 ms.
        let mut smoother = Smoother::default();
        let period = frames_to_ns(512);
        let mut last = smoother.next(16_000_000, 512);
        for i in 1..2000i64 {
            let wobble = 16_000_000 + (i % 140) * 32_000_000 / 140;
            let start = smoother.next(i * period + wobble, 512);
            let step = start - last - period;
            assert!(step.abs() <= Smoother::MAX_STEP, "stepped {step} ns");
            last = start;
        }
        // A device that runs 100 ppm slow is followed closely.
        let mut smoother = Smoother::default();
        for i in 0..100_000i64 {
            let truth = i * (period + period / 10_000);
            let off = smoother.next(truth, 512) - truth;
            assert!(off.abs() < 50_000, "{off} ns off after {i} buffers");
            last = truth;
        }
        // A restart after a second of silence is taken over at once.
        let restart = last + 1_000_000_000;
        assert_eq!(smoother.next(restart, 512), restart);
    }

    #[test]
    fn samples_and_times() {
        assert_eq!(sample_at_or_after(Time::ZERO), 0);
        assert_eq!(sample_at_or_after(Time::from_ticks(1)), 1);
        assert_eq!(sample_at_or_after(sample_time(7)), 7);
        assert_eq!(sample_at_or_after(Time::from_ticks(-1)), 0);
        assert_eq!(sample_time(i64::MAX), Time::MAX);
    }
}
