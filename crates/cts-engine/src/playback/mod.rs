//! The playback engine: a thread that turns the timeline into frames for the preview (ADR 0003).
//!
//! ```text
//! UI ── EngineHandle::send(EngineCmd) ──► engine thread ── EngineEvent::Frame, ... ──► EngineEvents
//!                                           │ drives
//!                                           ▼
//!                                        MasterClock ── ClockReader ──► UI: which frame is due now?
//! ```
//!
//! # Rules for the receiving side
//!
//! - **Seeks have generation numbers.** [`EngineHandle::send`] starts a new one for `Seek`, `Scrub` and `Step`.
//!   From that moment [`EngineEvents`] hands out no frame of an older one, so don't filter again. The exception:
//!   `Scrub`s in a row are one drag, and `Step`s in a row one held key. Their earlier frames still arrive, in
//!   order, or a fast drag would show nothing until the mouse rests.
//! - **Playing:** frames arrive a little early, in time order. Show the newest one whose `time` is at or before
//!   [`ClockReader::position_at`] the moment of display. Frames are missing when decoding is too slow.
//! - **Not playing:** show whatever frame arrives.
//! - **After an edit,** frames are sent again with the same generation. A frame replaces every waiting frame that
//!   isn't earlier than itself.
//! - Equal pictures in a row share their memory ([`Frame::ptr_eq`]), so the texture can be kept.
//!
//! Frames lie on the sequence's frame grid, exactly as in an export.

pub(crate) mod cache;
pub mod decoders;
mod system_clock;

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender, TryRecvError, TrySendError};
use cts_core::model::{ClipContent, Sequence};
use cts_core::time::{FrameRate, Time};

use crate::clock::{ClockReader, MasterClock};
use crate::render::{self, Frame};
use crate::timeline::Timeline;
use cache::FrameCache;
use decoders::{Decoders, MediaProblem, Reach};

pub use system_clock::SystemClock;

/// Memory for decoded pictures (ADR 0003).
const CACHE_BYTES: usize = 512 * 1024 * 1024;

/// How many frames are decoded ahead of the clock while playing.
const FRAMES_AHEAD: i64 = 8;

/// Playing starts once this many frames are ready: the one at the playhead and a few more.
const FRAMES_TO_START: i64 = 4;

/// Messages waiting for the UI. More than are ever decoded ahead, so it only fills up when the UI hangs.
const EVENT_QUEUE: usize = 16;

/// This far behind the clock, the decoder skips frames that no other frame needs (ADR 0003): 150 ms.
const CATCH_UP_AFTER: i64 = Time::TICKS_PER_SECOND / 20 * 3;

/// Files needed within this time are opened in advance: 3 s.
const OPEN_AHEAD: i64 = Time::TICKS_PER_SECOND * 3;

/// More steps than this waiting (a held arrow key on a slow file) are done as one, so that the playhead stops
/// when the key is released.
const MAX_WAITING_STEPS: usize = 4;

/// How long the clock may take to stand still after a pause.
const PAUSE_TIMEOUT: Duration = Duration::from_secs(1);

/// The preview size until the UI sets one.
const DEFAULT_PREVIEW_SIZE: (u32, u32) = (960, 960);

/// What the UI asks for. Sending never waits.
#[derive(Clone, Debug)]
pub enum EngineCmd {
    /// The project changed. Playback goes on.
    SetTimeline(Timeline),
    /// Start from the playhead. At the end of the timeline this only answers [`EngineEvent::Ended`].
    Play,
    Pause,
    /// Move the playhead. Keeps playing if it was playing.
    Seek(Time),
    /// Move the playhead while dragging: like `Seek`, but stops playback. Of several waiting seeks only the
    /// newest is done.
    Scrub(Time),
    /// Stop, and move by this many sequence frames.
    Step(i32),
    /// The preview's size in device pixels. Frames are the canvas scaled down to fit in it.
    SetPreviewSize(u32, u32),
}

/// What the engine reports.
#[derive(Clone, Debug)]
pub enum EngineEvent {
    /// The picture to show from timeline time `time` on. See the [module documentation](self).
    Frame {
        generation: u64,
        time: Time,
        frame: Frame,
    },
    /// The playhead now stands here (after a seek, a step, a pause or the end). While playing, read the clock.
    Position(Time),
    /// Playing reached the end of the timeline and stopped. The last frame stays.
    Ended,
    /// A media file is missing or can't be read; its clips show a placeholder. Sent once per problem.
    MediaProblem(MediaProblem),
}

/// Counters since the start, for tests and performance work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineStats {
    /// Seeks, scrubs and steps really done, after skipping outdated ones.
    pub seeks: u64,
    pub frames_rendered: u64,
    /// Frames left out while playing because they would have been too late.
    pub frames_dropped: u64,
}

#[derive(Default)]
struct Counters {
    seeks: AtomicU64,
    frames_rendered: AtomicU64,
    frames_dropped: AtomicU64,
}

/// Settings of [`spawn`].
#[derive(Clone, Copy, Debug)]
pub struct EngineOptions {
    /// Decode on the GPU where possible.
    pub hardware: bool,
}

impl Default for EngineOptions {
    fn default() -> EngineOptions {
        EngineOptions { hardware: true }
    }
}

/// Starts the engine thread. `clock` lives on that thread and is dropped with it.
pub fn spawn(
    clock: Box<dyn MasterClock>,
    options: EngineOptions,
) -> io::Result<(EngineHandle, EngineEvents)> {
    let (commands, inbox) = async_channel::unbounded();
    let (outbox, events) = async_channel::bounded(EVENT_QUEUE);
    let valid_from = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let counters = Arc::new(Counters::default());
    let reader = clock.reader();
    let engine = Engine {
        inbox,
        outbox,
        unsent: VecDeque::new(),
        stop: Arc::clone(&stop),
        counters: Arc::clone(&counters),
        reader: Arc::clone(&reader),
        clock,
        timeline: None,
        end: Time::ZERO,
        rate: None,
        decoders: Decoders::with_cancel(options.hardware, Arc::clone(&stop)),
        cache: FrameCache::new(CACHE_BYTES),
        preview_size: DEFAULT_PREVIEW_SIZE,
        want_play: false,
        seek: None,
        steps: VecDeque::new(),
        mode: Mode::Stopped,
        generation: 0,
        playhead: Time::ZERO,
        redraw: false,
        next_frame: 0,
        ready_frames: 0,
        render_time: Duration::ZERO,
        catch_up: false,
        opened_until: None,
    };
    let thread = thread::Builder::new()
        .name("playback".to_owned())
        .spawn(move || engine.run())?;
    let handle = EngineHandle {
        commands,
        newest: AtomicU64::new(0),
        valid_from: Arc::clone(&valid_from),
        last_move: AtomicU8::new(OTHER),
        stop,
        counters,
        reader,
        thread: Some(thread),
    };
    Ok((handle, EngineEvents { events, valid_from }))
}

const OTHER: u8 = 0;
const SCRUB: u8 = 1;
const STEP: u8 = 2;

/// Controls the engine. Dropping it stops the engine and waits for its thread, which takes at most as long as
/// decoding one frame.
pub struct EngineHandle {
    commands: Sender<(u64, EngineCmd)>,
    newest: AtomicU64,
    /// Shared with [`EngineEvents`]: the oldest generation still worth showing.
    valid_from: Arc<AtomicU64>,
    /// `SCRUB`, `STEP` or `OTHER`: whether the next command continues a drag or a held key.
    last_move: AtomicU8,
    stop: Arc<AtomicBool>,
    counters: Arc<Counters>,
    reader: Arc<dyn ClockReader>,
    thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    /// Queues a command and returns the generation that frames belong to from now on.
    ///
    /// Commands from several threads at once could be queued in a different order than their generations; send
    /// from one thread.
    pub fn send(&self, command: EngineCmd) -> u64 {
        let this_move = match command {
            EngineCmd::Scrub(_) => Some(SCRUB),
            EngineCmd::Step(_) => Some(STEP),
            EngineCmd::Seek(_) | EngineCmd::Play | EngineCmd::Pause => Some(OTHER),
            EngineCmd::SetTimeline(_) | EngineCmd::SetPreviewSize(..) => None,
        };
        let moves = matches!(
            command,
            EngineCmd::Seek(_) | EngineCmd::Scrub(_) | EngineCmd::Step(_)
        );
        let last_move = match this_move {
            Some(this_move) => self.last_move.swap(this_move, Ordering::AcqRel),
            None => OTHER,
        };
        let generation = if moves {
            let generation = self.newest.fetch_add(1, Ordering::AcqRel) + 1;
            if last_move == OTHER || this_move != Some(last_move) {
                self.valid_from.store(generation, Ordering::Release);
            }
            generation
        } else {
            self.newest.load(Ordering::Acquire)
        };
        // Only fails if the engine thread died; there is nobody left to tell.
        let _ = self.commands.try_send((generation, command));
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
        generation
    }

    /// The clock that decides which frame is due.
    pub fn clock(&self) -> Arc<dyn ClockReader> {
        Arc::clone(&self.reader)
    }

    pub fn stats(&self) -> EngineStats {
        EngineStats {
            seeks: self.counters.seeks.load(Ordering::Relaxed),
            frames_rendered: self.counters.frames_rendered.load(Ordering::Relaxed),
            frames_dropped: self.counters.frames_dropped.load(Ordering::Relaxed),
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.commands.close();
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // An error means the thread panicked, which it has already printed.
            let _ = thread.join();
        }
    }
}

/// The receiving end for the UI. Leaves out everything that belongs to an older seek (see the
/// [module documentation](self)).
pub struct EngineEvents {
    events: Receiver<(u64, EngineEvent)>,
    valid_from: Arc<AtomicU64>,
}

impl EngineEvents {
    /// Waits for the next event. `None` once the engine has stopped.
    pub async fn recv(&self) -> Option<EngineEvent> {
        loop {
            let message = self.events.recv().await.ok()?;
            if let Some(event) = self.current(message) {
                return Some(event);
            }
        }
    }

    /// Like [`EngineEvents::recv`], blocking the thread. Not for the UI thread.
    pub fn recv_blocking(&self) -> Option<EngineEvent> {
        loop {
            let message = self.events.recv_blocking().ok()?;
            if let Some(event) = self.current(message) {
                return Some(event);
            }
        }
    }

    /// The next event if there is one already.
    pub fn try_recv(&self) -> Option<EngineEvent> {
        loop {
            let message = self.events.try_recv().ok()?;
            if let Some(event) = self.current(message) {
                return Some(event);
            }
        }
    }

    fn current(&self, (generation, event): (u64, EngineEvent)) -> Option<EngineEvent> {
        let lasting = matches!(event, EngineEvent::MediaProblem(_));
        (lasting || generation >= self.valid_from.load(Ordering::Acquire)).then_some(event)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Stopped,
    /// Filling the queue; the clock stands.
    Starting,
    Playing,
    /// The clock was told to pause, but the sound already on its way is still being heard.
    Pausing {
        since: Instant,
    },
}

struct Engine {
    inbox: Receiver<(u64, EngineCmd)>,
    outbox: Sender<(u64, EngineEvent)>,
    /// Messages that didn't fit into `outbox`. Nothing new is decoded until it is empty.
    unsent: VecDeque<(u64, EngineEvent)>,
    stop: Arc<AtomicBool>,
    counters: Arc<Counters>,
    clock: Box<dyn MasterClock>,
    reader: Arc<dyn ClockReader>,

    timeline: Option<Timeline>,
    /// Where the last clip ends.
    end: Time,
    /// Of the sequence; `None` before there is one.
    rate: Option<FrameRate>,
    decoders: Decoders,
    cache: FrameCache,
    preview_size: (u32, u32),

    // What the commands asked for.
    want_play: bool,
    seek: Option<(u64, Time)>,
    steps: VecDeque<(u64, i32)>,

    // What is going on.
    mode: Mode,
    generation: u64,
    /// Valid while the clock stands.
    playhead: Time,
    /// `Stopped`: the frame at the playhead has to be sent.
    redraw: bool,
    /// Not `Stopped`: the next sequence frame to send.
    next_frame: i64,
    /// `Starting`: frames sent so far.
    ready_frames: i64,
    /// Running average of the time it takes to render a frame while playing.
    render_time: Duration,
    catch_up: bool,
    /// Files were opened in advance for this clip boundary already.
    opened_until: Option<Time>,
}

impl Engine {
    fn run(mut self) {
        loop {
            loop {
                match self.inbox.try_recv() {
                    Ok((generation, command)) => self.accept(generation, command),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Closed) => return,
                }
            }
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            self.act();
            self.flush();
            // A command that arrived meanwhile has already unparked the thread, so nothing is missed.
            if let Some(wait) = self.work() {
                thread::park_timeout(wait);
            }
        }
    }

    /// Notes what a command asks for. Outdated seeks are simply overwritten here, so however many arrive
    /// during one decode, only the newest is done.
    fn accept(&mut self, generation: u64, command: EngineCmd) {
        match command {
            EngineCmd::SetTimeline(timeline) => self.set_timeline(timeline),
            EngineCmd::Play => self.want_play = true,
            EngineCmd::Pause => self.want_play = false,
            EngineCmd::Seek(time) => {
                self.seek = Some((generation, time));
                self.steps.clear();
            }
            EngineCmd::Scrub(time) => {
                self.seek = Some((generation, time));
                self.steps.clear();
                self.want_play = false;
            }
            EngineCmd::Step(frames) => {
                self.steps.push_back((generation, frames));
                self.want_play = false;
            }
            EngineCmd::SetPreviewSize(width, height) => {
                if self.preview_size != (width, height) {
                    self.preview_size = (width, height);
                    self.refresh();
                }
            }
        }
    }

    fn set_timeline(&mut self, timeline: Timeline) {
        if let Some(old) = &self.timeline {
            let (old, new) = (&old.media_paths, &timeline.media_paths);
            self.cache
                .retain_media(|media| old.get(&media) == new.get(&media));
        }
        self.end = sequence(&timeline).map_or(Time::ZERO, end_of);
        self.rate = sequence(&timeline).map(|sequence| sequence.settings.frame_rate);
        self.clock.set_timeline(timeline.clone());
        self.timeline = Some(timeline);
        self.opened_until = None;
        self.refresh();
    }

    /// Sends the frames from the current position on again.
    fn refresh(&mut self) {
        self.redraw = true;
        self.ready_frames = 0;
        self.next_frame = self.frame_at(self.position());
    }

    /// Does what the commands asked for.
    fn act(&mut self) {
        if let Some((generation, time)) = self.seek.take() {
            self.move_to(generation, time);
        } else if self.steps.len() > MAX_WAITING_STEPS {
            let frames = self
                .steps
                .iter()
                .map(|(_, frames)| i64::from(*frames))
                .sum();
            if let Some((generation, _)) = self.steps.pop_back() {
                self.steps.clear();
                self.step(generation, frames);
            }
        } else if let Some((generation, frames)) = self.steps.pop_front() {
            self.step(generation, i64::from(frames));
        }

        match (self.want_play, self.mode) {
            (true, Mode::Stopped | Mode::Pausing { .. }) => {
                self.playhead = self.position();
                if self.playhead >= self.end {
                    self.finish();
                } else {
                    self.start();
                }
            }
            (false, Mode::Starting) => {
                self.mode = Mode::Stopped;
                self.redraw = true;
            }
            (false, Mode::Playing) => {
                self.clock.pause();
                self.mode = Mode::Pausing {
                    since: Instant::now(),
                };
            }
            _ => {}
        }
    }

    fn step(&mut self, generation: u64, frames: i64) {
        let target = self.frame_at(self.position()).saturating_add(frames);
        let time = self.time_of(target.max(0));
        self.move_to(generation, time.min(self.end));
    }

    fn move_to(&mut self, generation: u64, time: Time) {
        self.counters.seeks.fetch_add(1, Ordering::Relaxed);
        self.generation = generation;
        self.playhead = time.max(Time::ZERO);
        self.clock.seek(self.playhead, generation);
        self.unsent
            .retain(|(_, event)| matches!(event, EngineEvent::MediaProblem(_)));
        self.mode = Mode::Stopped;
        self.redraw = true;
        self.post(EngineEvent::Position(self.playhead));
    }

    fn start(&mut self) {
        self.mode = Mode::Starting;
        self.next_frame = self.frame_at(self.playhead);
        self.ready_frames = 0;
        self.catch_up = false;
        self.opened_until = None;
    }

    /// The end of the timeline was reached.
    fn finish(&mut self) {
        if matches!(self.mode, Mode::Playing) {
            self.clock.pause();
        }
        self.mode = Mode::Stopped;
        self.want_play = false;
        self.redraw = false;
        self.post(EngineEvent::Position(self.playhead));
        self.post(EngineEvent::Ended);
    }

    /// Does one piece of work. Returns how long to wait before the next, `None` for not at all.
    fn work(&mut self) -> Option<Duration> {
        const POLL: Duration = Duration::from_millis(5);
        let Some(timeline) = self.timeline.clone() else {
            return Some(Duration::from_secs(60));
        };
        let position = self.position();
        match self.mode {
            Mode::Playing if position >= self.end => {
                self.playhead = self.end;
                self.finish();
                return None;
            }
            Mode::Pausing { since } => {
                if position >= self.end {
                    self.playhead = self.end;
                    self.finish();
                    return None;
                }
                if !self.reader.is_playing() || since.elapsed() > PAUSE_TIMEOUT {
                    self.playhead = position;
                    self.mode = Mode::Stopped;
                    self.redraw = true;
                    self.post(EngineEvent::Position(position));
                    return None;
                }
            }
            Mode::Starting => {
                let enough = self.ready_frames >= FRAMES_TO_START || !self.has_next_frame();
                if enough && self.clock.is_ready() {
                    self.clock.play();
                    self.mode = Mode::Playing;
                    return None;
                }
            }
            Mode::Playing | Mode::Stopped => {}
        }
        if !self.unsent.is_empty() {
            return Some(POLL);
        }

        if self.mode == Mode::Stopped {
            if self.redraw {
                self.redraw = false;
                let frame = self.frame_at(self.playhead);
                self.render(&timeline, frame, Reach::Exact);
                return None;
            }
            self.open_ahead(&timeline, position);
            return Some(Duration::from_secs(60));
        }

        let now_showing = self.frame_at(position);
        if self.has_next_frame() && self.next_frame <= now_showing.saturating_add(FRAMES_AHEAD) {
            self.play_frame(&timeline);
            return None;
        }
        self.open_ahead(&timeline, position);
        Some(POLL)
    }

    /// Renders the next frame that can still be on time.
    fn play_frame(&mut self, timeline: &Timeline) {
        let started = Instant::now();
        let moving = self.mode != Mode::Starting;
        if moving {
            // The frame that will be due when this one is finished.
            let due = self.reader.position_at(started + self.render_time);
            let due = self.frame_at(due);
            if due > self.next_frame {
                let dropped = due.abs_diff(self.next_frame);
                self.counters
                    .frames_dropped
                    .fetch_add(dropped, Ordering::Relaxed);
                self.next_frame = due;
                if !self.has_next_frame() {
                    return;
                }
            }
        }
        let reach = if moving && self.catch_up {
            Reach::CatchUp
        } else {
            Reach::Exact
        };
        let frame = self.next_frame;
        self.render(timeline, frame, reach);
        self.next_frame = frame.saturating_add(1);
        self.ready_frames += 1;

        // Capped, so that one slow file doesn't make the engine jump far ahead.
        let took = started.elapsed().min(Duration::from_millis(250));
        self.render_time = (self.render_time * 3 + took) / 4;
        let gone = self.time_of(self.next_frame);
        let late = self
            .reader
            .position_at(Instant::now())
            .checked_sub(gone)
            .unwrap_or(Time::ZERO);
        // Goes on until the decoder is ahead again, or it would switch back and forth.
        self.catch_up = late.ticks() > if self.catch_up { 0 } else { CATCH_UP_AFTER };
    }

    fn render(&mut self, timeline: &Timeline, frame: i64, reach: Reach) {
        let time = self.time_of(frame);
        let size = sequence(timeline).map_or(DEFAULT_PREVIEW_SIZE, |sequence| {
            let canvas = (sequence.settings.width, sequence.settings.height);
            let limit = (
                self.preview_size.0.clamp(2, canvas.0.max(2)) & !1,
                self.preview_size.1.clamp(2, canvas.1.max(2)) & !1,
            );
            render::fit(canvas, limit)
        });
        let cache = Some(&mut self.cache);
        let picture = render::render(timeline, time, size, &mut self.decoders, cache, reach);
        self.counters
            .frames_rendered
            .fetch_add(1, Ordering::Relaxed);
        for problem in self.decoders.take_problems() {
            self.post(EngineEvent::MediaProblem(problem));
        }
        self.post(EngineEvent::Frame {
            generation: self.generation,
            time,
            frame: picture,
        });
    }

    /// Opens the file of the next clip while there is time, because that can take longer than the frames
    /// decoded ahead last.
    fn open_ahead(&mut self, timeline: &Timeline, position: Time) {
        let Some(sequence) = sequence(timeline) else {
            return;
        };
        let Some(boundary) = sequence.next_boundary_after(position) else {
            return;
        };
        let near = boundary
            .checked_sub(position)
            .is_ok_and(|distance| distance.ticks() <= OPEN_AHEAD);
        if !near || self.opened_until == Some(boundary) {
            return;
        }
        self.opened_until = Some(boundary);
        for item in sequence.active_at(boundary) {
            if let ClipContent::Visual { media, .. } = item.content {
                self.decoders.prepare(timeline, media);
            }
        }
        for problem in self.decoders.take_problems() {
            self.post(EngineEvent::MediaProblem(problem));
        }
    }

    /// The playhead: the clock's while it runs, otherwise our own.
    fn position(&self) -> Time {
        match self.mode {
            Mode::Playing | Mode::Pausing { .. } => self.reader.position_at(Instant::now()),
            Mode::Stopped | Mode::Starting => self.playhead,
        }
    }

    /// The sequence frame showing at `time`. 0 without a timeline.
    fn frame_at(&self, time: Time) -> i64 {
        self.rate.map_or(0, |rate| time.frame_floor(rate))
    }

    fn time_of(&self, frame: i64) -> Time {
        self.rate.map_or(Time::ZERO, |rate| {
            Time::from_frame(frame, rate).unwrap_or(Time::MAX)
        })
    }

    fn has_next_frame(&self) -> bool {
        self.time_of(self.next_frame) < self.end
    }

    fn post(&mut self, event: EngineEvent) {
        self.unsent.push_back((self.generation, event));
        self.flush();
    }

    fn flush(&mut self) {
        while let Some(message) = self.unsent.pop_front() {
            match self.outbox.try_send(message) {
                Ok(()) => {}
                Err(TrySendError::Full(message)) => {
                    self.unsent.push_front(message);
                    return;
                }
                // Nobody listens any more. The handle still decides when the engine stops.
                Err(TrySendError::Closed(_)) => {}
            }
        }
    }
}

fn sequence(timeline: &Timeline) -> Option<&Sequence> {
    timeline.project.sequences.values().next()
}

/// Where the last clip ends.
fn end_of(sequence: &Sequence) -> Time {
    sequence
        .clips
        .values()
        .map(|clip| clip.start.checked_add(clip.duration).unwrap_or(Time::MAX))
        .max()
        .unwrap_or(Time::ZERO)
}
