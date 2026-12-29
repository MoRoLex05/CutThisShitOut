//! Thumbnails and waveforms: made in the background, kept in cache files, handed out ready to draw
//! (`docs/design/step-09-thumbnails.md`, T1).
//!
//! [`Pictures`] is one low-priority thread. Unlike the [job runner](crate::jobs) it has no queue in which everything
//! gets done: [`Pictures::want`] replaces what was wanted before, because pictures follow what is on screen.
//!
//! Pictures are a help, never a condition. A file that can't be read gives [`Made::NotPossible`]; a cache that can't
//! be read or written only means that the picture is made again.

mod maker;
mod peaks;
mod store;

use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use async_channel::{Receiver, Sender};
use cts_core::id::MediaId;
use cts_core::model::Fingerprint;
use cts_core::time::Time;

pub use peaks::Peaks;

use crate::render::Frame;
use maker::Maker;

/// Every picture fits into this size and touches two of its sides: 90 px high on the timeline, times two for sharp
/// displays.
pub const PICTURE_SIZE: (u32, u32) = (320, 180);

/// Added to the thread's nice value, like for an export.
const NICE: i32 = 10;

/// A media file of the open project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub media: MediaId,
    pub path: PathBuf,
    /// The project's. If the file at `path` has another one, nothing is made from it.
    pub fingerprint: Fingerprint,
    /// The project's `cache/` folder.
    pub cache_dir: PathBuf,
}

/// One thing to make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    /// The picture showing at `second` of the source, or one less than a second later. Take the number from
    /// [`slot`]. It is 0 for stills and animations, which have one picture.
    Slot { source: Arc<Source>, second: u32 },
    /// The peaks of the first sound stream.
    Waveform(Arc<Source>),
    /// A picture of any file, for the media browser. Kept in the app's cache.
    Card(CardKey),
}

/// One version of a file, as the media browser lists it. If the file has another size or time by now, nothing is made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CardKey {
    pub path: PathBuf,
    pub size: u64,
    /// When it was last changed: seconds and microseconds since 1970.
    pub modified: (u64, u32),
}

/// What has become of a [`Wanted`].
#[derive(Clone, Debug)]
pub struct PicturesEvent {
    pub wanted: Wanted,
    pub made: Made,
}

#[derive(Clone, Debug)]
pub enum Made {
    /// Always RGBA and opaque, without row padding: `gdk::MemoryFormat::R8g8b8a8`, stride = width × 4. Upright.
    Picture(Frame),
    /// The first `complete` one is the last. Until then, more is coming and the end is still silent.
    Waveform { peaks: Arc<Peaks>, complete: bool },
    /// This file can't be read. Don't ask again until it changes: every attempt costs time.
    NotPossible,
}

/// Which picture stands for `source_time` when neighbours are at least `spacing` apart: the last whole second on a grid
/// of 1, 2, 4, 8, ... seconds. Coarser grids are part of the finer ones, so zoom levels share pictures.
pub fn slot(source_time: Time, spacing: Time) -> u32 {
    let seconds = |time: Time| time.ticks().max(0) as u64 / Time::TICKS_PER_SECOND as u64;
    // A `Time` has fewer than 2^26 seconds.
    let step = seconds(spacing) + u64::from(spacing.ticks() % Time::TICKS_PER_SECOND > 0);
    let step = step.next_power_of_two();
    (seconds(source_time) / step * step) as u32
}

/// The service. Dropping it stops the thread and waits for it, normally a few milliseconds.
pub struct Pictures {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Pictures {
    /// Starts the thread. `cards_dir` is where [`Wanted::Card`] pictures are kept; it is created when needed, and
    /// its oldest pictures are deleted when they take too much space.
    ///
    /// # Errors
    /// If the system can't start a thread.
    pub fn new(cards_dir: PathBuf) -> io::Result<(Pictures, Receiver<PicturesEvent>)> {
        let (events, receiver) = async_channel::unbounded();
        let shared = Arc::new(Shared::default());
        let thread = thread::Builder::new()
            .name("cts-pictures".to_owned())
            .spawn({
                let shared = Arc::clone(&shared);
                move || {
                    // SAFETY: a plain system call without pointers. On Linux, 0 means the calling thread, and the
                    // decoders' threads inherit the value. If it fails, the thread just has normal priority.
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, NICE) };
                    shared.run(cards_dir, &events);
                }
            })?;
        let pictures = Pictures {
            shared,
            thread: Some(thread),
        };
        Ok((pictures, receiver))
    }

    /// Replaces everything wanted before, most important first. Work in progress goes on if it is still wanted, and
    /// stops soon if not; its event may still arrive. Never blocks.
    pub fn want(&self, wanted: Vec<Wanted>) {
        let mut state = self.shared.lock();
        state.queue = wanted.into();
        if let Some(running) = state.running.take() {
            let before = state.queue.len();
            state.queue.retain(|wanted| *wanted != running);
            if state.queue.len() < before {
                state.running = Some(running);
            } else {
                self.shared.stop.store(true, Ordering::Relaxed);
            }
        }
        self.shared.changed.notify_all();
    }

    /// While paused, nothing is made. What is wanted stays wanted, and a half-finished waveform goes on later.
    pub fn pause(&self, paused: bool) {
        let mut state = self.shared.lock();
        state.paused = paused;
        // Pictures start over: they are quick, except when a missing frame index has to be built.
        if paused && !matches!(state.running, None | Some(Wanted::Waveform(_))) {
            self.shared.stop.store(true, Ordering::Relaxed);
        }
        self.shared.changed.notify_all();
    }

    /// Forgets everything wanted, for closing a project. The returned function waits until the thread has stopped
    /// working on it: after that, no file is written into the project folder. Call it on the thread that closes the
    /// project, before the folder's lock is released.
    pub fn clear(&self) -> impl FnOnce() + Send + 'static {
        self.want(Vec::new());
        let shared = Arc::clone(&self.shared);
        let last = shared.lock().started;
        move || {
            let mut state = shared.lock();
            while state.busy && state.started == last {
                state = shared.wait(state);
            }
        }
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.want(Vec::new());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Wanted>,
    /// What the thread is making. `None` as soon as it isn't wanted any more, even if the thread is still at it.
    running: Option<Wanted>,
    /// The thread is making something, wanted or not.
    busy: bool,
    /// How many items the thread has started.
    started: u64,
    paused: bool,
    shutdown: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Makes the work in progress end early. Only changed while `state` is locked.
    stop: Arc<AtomicBool>,
}

impl Shared {
    /// Nothing panics while holding the lock.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Waits while paused. False if the work in progress should end.
    fn go_on(&self) -> bool {
        let mut state = self.lock();
        while state.paused && !self.stopped() {
            state = self.wait(state);
        }
        !self.stopped()
    }

    /// The next thing to make. `None`: the thread should end.
    fn next(&self) -> Option<Wanted> {
        let mut state = self.lock();
        while !state.shutdown {
            if !state.paused
                && let Some(wanted) = state.queue.pop_front()
            {
                self.stop.store(false, Ordering::Relaxed);
                state.running = Some(wanted.clone());
                state.busy = true;
                state.started += 1;
                return Some(wanted);
            }
            state = self.wait(state);
        }
        None
    }

    /// `again`: the work was stopped. If it is still wanted, a pause was the reason, and it comes first later.
    fn finish(&self, again: bool) {
        let mut state = self.lock();
        state.busy = false;
        if let Some(wanted) = state.running.take().filter(|_| again) {
            state.queue.push_front(wanted);
        }
        self.changed.notify_all();
    }

    fn run(&self, cards_dir: PathBuf, events: &Sender<PicturesEvent>) {
        let mut maker = Maker::new(self, cards_dir);
        loop {
            // Don't keep a file open without a reason.
            if self.lock().queue.is_empty() {
                maker.close();
            }
            let Some(wanted) = self.next() else {
                return;
            };
            // The channel is unbounded, so this never blocks.
            let send = |made| {
                let wanted = wanted.clone();
                let _ = events.try_send(PicturesEvent { wanted, made });
            };
            let made = catch_unwind(AssertUnwindSafe(|| maker.make(&wanted, &send)));
            if made.is_err() {
                maker.close();
            }
            let failed = !matches!(made, Ok(Some(())));
            let stopped = failed && self.stopped();
            if failed && !stopped {
                send(Made::NotPossible);
            }
            self.finish(stopped);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_lie_on_doubling_grids() {
        let seconds = |s: f64| Time::from_ticks((s * Time::TICKS_PER_SECOND as f64) as i64);
        let at = |time, spacing| slot(seconds(time), seconds(spacing));
        assert_eq!(at(7.9, 0.01), 7);
        assert_eq!(at(7.9, 1.0), 7);
        assert_eq!(at(7.9, 1.1), 6);
        assert_eq!(at(7.9, 3.0), 4);
        assert_eq!(at(7.9, 8.0), 0);
        assert_eq!(at(3600.0, 5.0), 3600);
        assert_eq!(at(-1.0, 0.0), 0);
        assert_eq!(slot(Time::MAX, Time::ZERO), 36_310_201);
        assert_eq!(slot(Time::MAX, Time::MAX), 0);
    }
}
