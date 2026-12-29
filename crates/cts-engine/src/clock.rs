//! The contract between video playback and whatever keeps the time (ADR 0003, "audio is the master clock").
//!
//! The playback thread drives a [`MasterClock`]. The audio engine is one; a system-time clock stands
//! in when there is no audio device. Everyone else (playback, the preview widget) only reads through a
//! [`ClockReader`].

use std::sync::Arc;
use std::time::Instant;

use cts_core::time::Time;

use crate::timeline::Timeline;

/// Drives the time. Calls must return quickly; slow work belongs on the implementation's own thread.
pub trait MasterClock: Send {
    /// The project changed. Must not interrupt running playback audibly.
    fn set_timeline(&mut self, timeline: Timeline);
    /// Stop, move to `position` and prepare to play from there. `generation` marks everything after this seek;
    /// anything still pending from an older generation is discarded.
    fn seek(&mut self, position: Time, generation: u64);
    /// `true` once playing can start without a gap.
    fn is_ready(&self) -> bool;
    /// Start from the last seek or pause position.
    fn play(&mut self);
    /// Stop as soon as possible. The time may run on for a moment (fade-out, sound already in the device);
    /// [`ClockReader::is_playing`] turns `false` once the position stands still for good.
    fn pause(&mut self);
    /// A handle that any thread can keep.
    fn reader(&self) -> Arc<dyn ClockReader>;
}

/// Reads the time. Must never block: the UI calls it on every frame.
pub trait ClockReader: Send + Sync {
    /// The timeline position that is heard at `at` (which may lie slightly in the future, such as the next
    /// screen refresh). Stands still while paused.
    fn position_at(&self, at: Instant) -> Time;
    /// `true` while the position moves, or is about to because `play` was called.
    fn is_playing(&self) -> bool;
    /// The generation of the seek that the position belongs to.
    fn generation(&self) -> u64;
}
