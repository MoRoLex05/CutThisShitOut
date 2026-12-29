//! Audio playback and the audio-master clock (ADR 0003).
//!
//! ```text
//! AudioEngine ──commands──► audio thread ──Feed (ring buffer)──► Renderer in the output's callback ──► device
//! (handle)                  (decodes, mixes)                       │ publishes
//!     └────────────── AudioClock ◄─────────────────────────────────┘   ▲ read by playback and the preview
//! ```
//!
//! - [`AudioEngine`] is the [`MasterClock`] that the playback engine drives. Its calls only store a few numbers
//!   and send a message.
//! - The **audio thread** owns the open files and the output stream. It mixes about a second ahead.
//! - The [`Renderer`](output::Renderer) runs in the output's real-time callback. It only copies samples, fades and
//!   publishes the clock.
//!
//! **Pause** fades out over 5 ms; the clock stops when the end of the fade has been heard, and the device stream
//! stops half a second later. Playing on starts exactly where it stopped. **Seek** drops everything mixed so
//! far and holds the clock at the target until the new sound is heard. **Editing during playback** mixes the
//! changed project from just ahead of the callback and blends over to it within 5 ms.

mod clock;
pub mod mix;
pub mod output;

use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cts_core::time::Time;

use crate::clock::{ClockReader, MasterClock};
use crate::timeline::Timeline;
use clock::{Target, sample_at_or_after};
use mix::{AudioSources, AudioWarning, mix_samples};
use output::{
    AudioOutput, Connection, ErrorReporter, FADE_FRAMES, Feed, OutputStream, RING_FRAMES, Renderer,
    Shared, StereoFrame,
};

/// Samples per second of the mix and of the output.
pub const RATE: u32 = cts_media::audio::OUTPUT_RATE;
const TICKS_PER_SAMPLE: i64 = Time::TICKS_PER_SECOND / RATE as i64;

/// Mixed in one go before looking at the inbox again (20 ms).
const BLOCK_FRAMES: usize = 960;
/// Mixed ahead before [`MasterClock::is_ready`] says so (100 ms).
const READY_FRAMES: i64 = 4_800;
/// How far ahead of the callback an edit is blended in (50 ms): the time there is to mix it.
const EDIT_AHEAD: i64 = 2_400;
/// How long the device keeps running in silence after a pause or seek, so that seeking about or a quick
/// pause doesn't stop and start it all the time.
const LINGER: Duration = Duration::from_millis(500);
/// Without a callback for this long, a running device counts as lost.
const WATCHDOG: Duration = Duration::from_secs(3);
/// How long opening the output may take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Why there is no audio output.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    /// No audio device could be opened.
    #[error("no audio output: {0}")]
    NoOutput(String),
    /// An open stream doesn't work.
    #[error("the audio output failed: {0}")]
    Stream(String),
    /// The audio thread couldn't be started, or doesn't answer.
    #[error("the audio thread failed: {0}")]
    Thread(String),
}

/// News from the audio thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioEvent {
    /// A part of the project is silent because its media can't be read.
    Warning(AudioWarning),
    /// The device went away and couldn't be reopened. Playback is stopped at the current position; `play`
    /// tries again. To go on without sound, switch to a system-time clock.
    OutputFailed(AudioError),
}

/// Numbers for a debug overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioStats {
    /// The time from the last callback until its sound is heard, as reported by the device.
    pub latency: Duration,
    /// How often the sound broke off because mixing was too slow.
    pub underruns: u64,
}

enum Command {
    SetTimeline(Timeline),
    Seek { epoch: u64, position: Time },
    Play(u64),
    Pause,
    Quit,
}

/// Plays the sound of the project and keeps the time. See the [module documentation](self).
pub struct AudioEngine {
    shared: Arc<Shared>,
    commands: mpsc::Sender<Command>,
    thread: Option<JoinHandle<()>>,
    epoch: u64,
    plays: u64,
}

impl AudioEngine {
    /// Opens `output` and stands at time 0, stopped. Fails if there is no working device; use a system-time
    /// clock then.
    ///
    /// Waits for the device to open, so don't call this on the UI thread. `on_event` runs on the audio thread
    /// and must return quickly.
    pub fn new(
        output: Box<dyn AudioOutput>,
        timeline: Timeline,
        on_event: impl FnMut(AudioEvent) + Send + 'static,
    ) -> Result<AudioEngine, AudioError> {
        let shared = Arc::new(Shared::new());
        let (commands, inbox) = mpsc::channel();
        let (opened, wait_opened) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let mut worker =
                    Worker::new(worker_shared, inbox, output, timeline, Box::new(on_event));
                let result = worker.open_output();
                let ok = result.is_ok();
                if opened.send(result).is_ok() && ok {
                    worker.run();
                }
            })
            .map_err(|e| AudioError::Thread(e.to_string()))?;
        wait_opened
            .recv_timeout(OPEN_TIMEOUT)
            .map_err(|_| AudioError::Thread("opening the audio device takes too long".into()))??;
        let mut engine = AudioEngine {
            shared,
            commands,
            thread: Some(thread),
            epoch: 0,
            plays: 0,
        };
        engine.seek(Time::ZERO, 0);
        Ok(engine)
    }

    pub fn stats(&self) -> AudioStats {
        let latency = self.shared.latency_ns.load(Ordering::Relaxed);
        AudioStats {
            latency: Duration::from_nanos(u64::try_from(latency).unwrap_or(0)),
            underruns: self.shared.underruns.load(Ordering::Relaxed),
        }
    }

    fn send(&self, command: Command) {
        // Fails only if the audio thread is gone; then the clock stands still.
        let _ = self.commands.send(command);
    }
}

impl MasterClock for AudioEngine {
    fn set_timeline(&mut self, timeline: Timeline) {
        self.send(Command::SetTimeline(timeline));
    }

    fn seek(&mut self, position: Time, generation: u64) {
        let position = position.max(Time::ZERO);
        self.epoch += 1;
        self.shared.clock.play.store(0, Ordering::Release);
        self.shared.clock.set_target(Target {
            epoch: self.epoch,
            generation,
            position,
        });
        self.send(Command::Seek {
            epoch: self.epoch,
            position,
        });
    }

    fn is_ready(&self) -> bool {
        self.shared.ready_epoch.load(Ordering::Acquire) == self.epoch
    }

    fn play(&mut self) {
        if self.shared.clock.play.load(Ordering::Acquire) != 0 {
            return;
        }
        self.plays += 1;
        self.shared.clock.play.store(self.plays, Ordering::Release);
        self.send(Command::Play(self.plays));
    }

    fn pause(&mut self) {
        if self.shared.clock.play.swap(0, Ordering::AcqRel) != 0 {
            self.send(Command::Pause);
        }
    }

    fn reader(&self) -> Arc<dyn ClockReader> {
        Arc::new(Reader(Arc::clone(&self.shared)))
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shared.clock.play.store(0, Ordering::Release);
        self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Reader(Arc<Shared>);

impl ClockReader for Reader {
    fn position_at(&self, at: Instant) -> Time {
        self.0.clock.position_at(at)
    }

    fn is_playing(&self) -> bool {
        self.0.clock.is_playing()
    }

    fn generation(&self) -> u64 {
        self.0.clock.generation()
    }
}

// ---------------------------------------------------------------------------------------------------------
// The audio thread
// ---------------------------------------------------------------------------------------------------------

/// The sending end of the newest [`Feed`].
struct Filler {
    id: u64,
    epoch: u64,
    /// Sample number of the feed's first frame.
    start: i64,
    hold: Option<i64>,
    /// Sample number of the next frame to mix.
    next: i64,
    ring: rtrb::Producer<StereoFrame>,
}

/// The connection to the current stream's [`Renderer`].
struct Link {
    feeds: rtrb::Producer<Feed>,
    trash: rtrb::Consumer<Feed>,
    errors: ErrorReporter,
}

struct Worker {
    shared: Arc<Shared>,
    inbox: mpsc::Receiver<Command>,
    on_event: Box<dyn FnMut(AudioEvent) + Send>,
    timeline: Timeline,
    sources: AudioSources,
    filler: Filler,
    /// The newest feed, until the renderer's inbox has room for it. Kept here while the stream is stopped, so
    /// scrubbing doesn't fill that inbox.
    unsent: Option<Feed>,
    /// A changed project that isn't being mixed yet.
    edit: Option<Timeline>,
    /// A `play` call that isn't granted yet.
    start: Option<u64>,

    output: Box<dyn AudioOutput>,
    stream: Option<Box<dyn OutputStream>>,
    link: Option<Link>,
    running: bool,
    quiet_since: Option<Instant>,
    /// Number of callbacks seen, and when it last changed.
    heartbeat: (u64, Instant),
    /// The stream was reopened and hasn't called back since.
    reopened: bool,
    block: Vec<f32>,
}

fn new_feed(id: u64, epoch: u64, start: i64, hold: Option<i64>) -> (Filler, Feed) {
    let (producer, consumer) = rtrb::RingBuffer::new(RING_FRAMES);
    let filler = Filler {
        id,
        epoch,
        start,
        hold,
        next: start,
        ring: producer,
    };
    let feed = Feed {
        id,
        epoch,
        position: start,
        hold,
        ring: consumer,
    };
    (filler, feed)
}

impl Worker {
    fn new(
        shared: Arc<Shared>,
        inbox: mpsc::Receiver<Command>,
        output: Box<dyn AudioOutput>,
        timeline: Timeline,
        on_event: Box<dyn FnMut(AudioEvent) + Send>,
    ) -> Worker {
        // Replaced by the seek that the engine handle starts with.
        let (filler, _) = new_feed(0, 0, 0, None);
        Worker {
            shared,
            inbox,
            on_event,
            sources: AudioSources::new(Arc::clone(&timeline.media_paths)),
            timeline,
            filler,
            unsent: None,
            edit: None,
            start: None,
            output,
            stream: None,
            link: None,
            running: false,
            quiet_since: None,
            heartbeat: (0, Instant::now()),
            reopened: false,
            block: vec![0.0; BLOCK_FRAMES * 2],
        }
    }

    fn run(&mut self) {
        while self.handle_commands() {
            self.empty_trash();
            self.check_stream();
            self.apply_edit();
            self.send_feed();
            self.start_playing();
            self.mix_block();
            self.stop_when_quiet();
            for warning in self.sources.take_warnings() {
                (self.on_event)(AudioEvent::Warning(warning));
            }
        }
        self.finish();
    }

    /// Waits for something to do and takes all waiting commands. `false` = quit.
    fn handle_commands(&mut self) -> bool {
        let mut command = if self.has_room() {
            self.inbox.try_recv().ok()
        } else if self.running {
            self.inbox.recv_timeout(Duration::from_millis(5)).ok()
        } else {
            match self.inbox.recv() {
                Ok(command) => Some(command),
                Err(_) => return false,
            }
        };
        // Only the newest seek counts, so dragging the playhead never builds a backlog.
        let mut seek = None;
        while let Some(next) = command {
            match next {
                Command::SetTimeline(timeline) => self.edit = Some(timeline),
                Command::Seek { epoch, position } => {
                    seek = Some((epoch, position));
                    self.start = None;
                }
                Command::Play(number) => self.start = Some(number),
                Command::Pause => self.start = None,
                Command::Quit => return false,
            }
            command = self.inbox.try_recv().ok();
        }
        if let Some((epoch, position)) = seek {
            if let Some(edit) = self.edit.take() {
                self.use_timeline(edit);
            }
            self.sources.retry_failed();
            let first = sample_at_or_after(position);
            self.start_feed(epoch, first, Some(position.ticks()));
        }
        true
    }

    fn use_timeline(&mut self, timeline: Timeline) {
        self.sources.set_paths(Arc::clone(&timeline.media_paths));
        self.timeline = timeline;
    }

    fn start_feed(&mut self, epoch: u64, first: i64, hold: Option<i64>) {
        let (filler, feed) = new_feed(self.filler.id + 1, epoch, first, hold);
        self.filler = filler;
        self.unsent = Some(feed);
    }

    /// Starts mixing a changed project, from just ahead of the callback on.
    fn apply_edit(&mut self) {
        let shared = &self.shared;
        let idle = shared.idle.load(Ordering::Acquire);
        let taken = shared.feed.load(Ordering::Acquire) == self.filler.id;
        // Has the callback got to the current seek yet?
        let begun = shared.epoch.load(Ordering::Acquire) == self.filler.epoch;
        let position = shared.position.load(Ordering::Relaxed);
        if self.edit.is_none() {
            // Paused before the last edit was reached: it would start with a bit of the old sound.
            if !(idle && begun && !taken && self.filler.start > position) {
                return;
            }
        } else if !idle && (!taken || !shared.is_playing()) {
            // Wait for the previous edit to be heard, or many quick edits would keep pushing each other ahead.
            // Wait also for the end of a fade-out.
            return;
        }
        if let Some(edit) = self.edit.take() {
            self.use_timeline(edit);
        }
        let (first, hold) = if !begun {
            (self.filler.start, self.filler.hold)
        } else if idle {
            (position, None)
        } else {
            let last = self.filler.next - FADE_FRAMES;
            ((position + EDIT_AHEAD).min(last).max(position), None)
        };
        self.start_feed(self.filler.epoch, first, hold);
    }

    fn send_feed(&mut self) {
        if !self.running {
            return;
        }
        if let (Some(feed), Some(link)) = (self.unsent.take(), &mut self.link)
            && let Err(rtrb::PushError::Full(feed)) = link.feeds.push(feed)
        {
            self.unsent = Some(feed);
        }
    }

    fn start_playing(&mut self) {
        let Some(number) = self.start else {
            return;
        };
        if !self.running {
            if let Err(err) = self.start_stream() {
                self.output_failed(err);
                return;
            }
            self.send_feed();
        }
        if self.unsent.is_none() && self.edit.is_none() {
            self.shared.granted.store(number, Ordering::Release);
            self.start = None;
        }
    }

    fn has_room(&self) -> bool {
        self.filler.ring.slots() >= BLOCK_FRAMES
    }

    fn mix_block(&mut self) {
        if !self.has_room() {
            return;
        }
        let filler = &mut self.filler;
        mix_samples(
            &self.timeline.project,
            filler.next,
            &mut self.sources,
            &mut self.block,
        );
        // There is room for all of them.
        for frame in self.block.chunks_exact(2) {
            let _ = filler.ring.push([frame[0], frame[1]]);
        }
        filler.next += BLOCK_FRAMES as i64;
        if filler.next - filler.start >= READY_FRAMES {
            self.shared
                .ready_epoch
                .store(filler.epoch, Ordering::Release);
        }
    }

    fn empty_trash(&mut self) {
        if let Some(link) = &mut self.link {
            while link.trash.pop().is_ok() {}
        }
    }

    // The output stream ---------------------------------------------------------------------------------

    fn open_output(&mut self) -> Result<(), AudioError> {
        self.stream = None;
        self.link = None;
        self.running = false;
        let (shared, link) = (&self.shared, &mut self.link);
        let stream = self.output.open(&mut || {
            let (feeds, new_feeds) = rtrb::RingBuffer::new(16);
            let (used_feeds, trash) = rtrb::RingBuffer::new(32);
            let errors = ErrorReporter::default();
            *link = Some(Link {
                feeds,
                trash,
                errors: errors.clone(),
            });
            Connection {
                renderer: Renderer::new(Arc::clone(shared), new_feeds, used_feeds),
                errors,
            }
        })?;
        self.stream = Some(stream);
        Ok(())
    }

    fn start_stream(&mut self) -> Result<(), AudioError> {
        if self.stream.is_none() {
            self.open_output()?;
            self.feed_new_stream();
        }
        if let Some(stream) = &mut self.stream {
            stream.start()?;
        }
        self.running = true;
        self.quiet_since = None;
        self.heartbeat.1 = Instant::now();
        Ok(())
    }

    /// The feeds of the old stream are gone with it: mix again from where it stopped.
    fn feed_new_stream(&mut self) {
        if let Some(edit) = self.edit.take() {
            self.use_timeline(edit);
        }
        let epoch = self.filler.epoch;
        if self.shared.epoch.load(Ordering::Acquire) == epoch {
            let position = self.shared.position.load(Ordering::Relaxed);
            self.start_feed(epoch, position, None);
        } else {
            self.start_feed(epoch, self.filler.start, self.filler.hold);
        }
    }

    /// Reopens a stream that died, once; gives up if that doesn't help.
    fn check_stream(&mut self) {
        let Some(link) = &self.link else {
            return;
        };
        let mut lost = link.errors.take().map(AudioError::Stream);
        if self.running {
            let callbacks = self.shared.callbacks.load(Ordering::Acquire);
            if callbacks != self.heartbeat.0 {
                self.heartbeat = (callbacks, Instant::now());
                self.reopened = false;
            } else if self.heartbeat.1.elapsed() > WATCHDOG {
                lost = Some(AudioError::Stream(
                    "the device doesn't ask for sound".into(),
                ));
            }
        }
        let Some(lost) = lost else {
            return;
        };
        let was_running = self.running;
        self.stream = None;
        self.link = None;
        self.running = false;
        self.shared.idle.store(true, Ordering::Release);
        if !was_running {
            // Nobody is listening: the next start opens the device again.
            return;
        }
        if self.reopened {
            self.output_failed(lost);
            return;
        }
        self.reopened = true;
        if let Err(err) = self.start_stream() {
            self.output_failed(err);
        }
    }

    fn output_failed(&mut self, error: AudioError) {
        self.stream = None;
        self.link = None;
        self.running = false;
        self.reopened = false;
        self.start = None;
        self.shared.idle.store(true, Ordering::Release);
        self.shared.clock.play.store(0, Ordering::Release);
        (self.on_event)(AudioEvent::OutputFailed(error));
    }

    fn stop_when_quiet(&mut self) {
        let shared = &self.shared;
        let quiet = self.running
            && self.start.is_none()
            && !shared.is_playing()
            && shared.idle.load(Ordering::Acquire)
            // The fade-out must have been heard, or the rest of it would come out at the next start.
            && shared.clock.nanos(Instant::now()) >= shared.clock.anchor().end_ns();
        if !quiet {
            self.quiet_since = None;
            return;
        }
        if self.quiet_since.get_or_insert_with(Instant::now).elapsed() < LINGER {
            return;
        }
        // A device that can't stop just goes on playing silence.
        if let Some(stream) = &mut self.stream
            && stream.stop().is_ok()
        {
            self.running = false;
        }
        self.quiet_since = None;
    }

    /// Lets the sound fade out before the stream is closed.
    fn finish(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(300);
        while self.running && Instant::now() < deadline {
            let shared = &self.shared;
            let heard = shared.clock.nanos(Instant::now()) >= shared.clock.anchor().end_ns();
            if shared.idle.load(Ordering::Acquire) && heard {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
