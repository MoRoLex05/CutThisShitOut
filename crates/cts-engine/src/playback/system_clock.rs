//! Time without an audio device: the computer's own clock.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cts_core::time::Time;

use crate::clock::{ClockReader, MasterClock};
use crate::timeline::Timeline;

/// A [`MasterClock`] that is always ready and silent. For machines without a sound device, and for tests.
#[derive(Default)]
pub struct SystemClock(Arc<Shared>);

/// The lock is only ever held for a few instructions, so readers don't wait noticeably.
#[derive(Default)]
struct Shared(Mutex<State>);

#[derive(Clone, Copy, Default)]
struct State {
    /// The position at `started`, or simply the position while paused.
    base: Time,
    started: Option<Instant>,
    generation: u64,
}

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock::default()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn position_at(&self, at: Instant) -> Time {
        let elapsed = match self.started {
            Some(started) => ticks(at.saturating_duration_since(started)),
            None => Time::ZERO,
        };
        self.base.checked_add(elapsed).unwrap_or(Time::MAX)
    }
}

/// `duration` in ticks, rounded down.
fn ticks(duration: Duration) -> Time {
    duration
        .as_nanos()
        .checked_mul(Time::TICKS_PER_SECOND as u128)
        .and_then(|product| i64::try_from(product / 1_000_000_000).ok())
        .map_or(Time::MAX, Time::from_ticks)
}

impl MasterClock for SystemClock {
    fn set_timeline(&mut self, _timeline: Timeline) {}

    fn seek(&mut self, position: Time, generation: u64) {
        *self.0.lock() = State {
            base: position,
            started: None,
            generation,
        };
    }

    fn is_ready(&self) -> bool {
        true
    }

    fn play(&mut self) {
        self.0.lock().started.get_or_insert_with(Instant::now);
    }

    fn pause(&mut self) {
        let mut state = self.0.lock();
        state.base = state.position_at(Instant::now());
        state.started = None;
    }

    fn reader(&self) -> Arc<dyn ClockReader> {
        Arc::<Shared>::clone(&self.0)
    }
}

impl ClockReader for Shared {
    fn position_at(&self, at: Instant) -> Time {
        self.lock().position_at(at)
    }

    fn is_playing(&self) -> bool {
        self.lock().started.is_some()
    }

    fn generation(&self) -> u64 {
        self.lock().generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_only_while_playing() {
        let mut clock = SystemClock::new();
        let reader = clock.reader();
        let start = Time::from_seconds(5).unwrap();
        clock.seek(start, 3);
        let later = |ms| Instant::now() + Duration::from_millis(ms);
        assert_eq!(reader.position_at(later(1000)), start);
        assert_eq!((reader.generation(), reader.is_playing()), (3, false));
        clock.play();
        let position = reader.position_at(later(1000));
        assert!(position >= Time::from_seconds(6).unwrap(), "{position}");
        assert!(position < Time::from_seconds(7).unwrap(), "{position}");
        clock.pause();
        let paused = reader.position_at(Instant::now());
        assert_eq!(reader.position_at(later(1000)), paused);
    }

    #[test]
    fn nanoseconds_become_exact_ticks() {
        assert_eq!(ticks(Duration::from_nanos(500)), Time::from_ticks(127_008));
        assert_eq!(ticks(Duration::MAX), Time::MAX);
    }
}
