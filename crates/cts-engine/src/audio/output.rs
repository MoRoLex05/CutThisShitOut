//! Where the sound goes: the [`Renderer`] that the audio callback runs, and the outputs that drive it.
//!
//! [`CpalOutput`] is the real thing. [`NullOutput`] plays into nothing in real time, for tests and headless
//! runs.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use super::clock::{Anchor, AudioClock, Smoother, sample_time};
use super::{AudioError, RATE};

/// Length of every fade against clicks: 5 ms.
pub(super) const FADE_FRAMES: i64 = 240;
/// How much sound is mixed ahead of the callback: 1 s.
pub(super) const RING_FRAMES: usize = RATE as usize;

pub(super) type StereoFrame = [f32; 2];

// ---------------------------------------------------------------------------------------------------------
// The callback
// ---------------------------------------------------------------------------------------------------------

/// A ring buffer full of mixed sound, on its way from the audio thread to the callback.
///
/// Every seek and every change of the project gets its own ring, so old sound can be dropped at once and an
/// edit can be blended in at an exact position. All samples in a ring follow each other, so seek (`epoch`) and
/// position are stored once and not with every sample.
pub(super) struct Feed {
    /// Counts the feeds.
    pub id: u64,
    /// The seek it belongs to.
    pub epoch: u64,
    /// Sample number of the next frame in the ring.
    pub position: i64,
    /// Ticks. The exact seek target, which can lie just before the first sample.
    pub hold: Option<i64>,
    pub ring: rtrb::Consumer<StereoFrame>,
}

impl Feed {
    /// Drops frames before sample number `target`, as far as they have arrived.
    fn skip_to(&mut self, target: i64) {
        let behind = usize::try_from(target - self.position).unwrap_or(0);
        let count = behind.min(self.ring.slots());
        if count > 0
            && let Ok(chunk) = self.ring.read_chunk(count)
        {
            chunk.commit_all();
            self.position += count as i64;
            self.hold = None;
        }
    }

    fn pop(&mut self) -> Option<StereoFrame> {
        let frame = self.ring.pop().ok()?;
        self.position += 1;
        self.hold = None;
        Some(frame)
    }
}

/// What the callback, the audio thread and the engine handle share. Atomics only.
pub(super) struct Shared {
    pub clock: AudioClock,
    /// The `play` call (see [`AudioClock::play`]) for which everything is in place. The callback plays while
    /// both numbers are equal, so a pause works at once, but a start waits for the seeks and edits before it.
    pub granted: AtomicU64,
    /// The newest seek for which enough sound is mixed.
    pub ready_epoch: AtomicU64,

    // Written by the callback:
    /// No sound is coming out.
    pub idle: AtomicBool,
    /// Which feed is playing, its seek, and the sample number of the frame to be played next.
    pub feed: AtomicU64,
    pub epoch: AtomicU64,
    pub position: AtomicI64,
    pub callbacks: AtomicU64,
    pub underruns: AtomicU64,
    pub latency_ns: AtomicI64,
}

impl Shared {
    pub fn new() -> Shared {
        Shared {
            clock: AudioClock::new(),
            granted: AtomicU64::new(0),
            ready_epoch: AtomicU64::new(0),
            idle: AtomicBool::new(true),
            feed: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            position: AtomicI64::new(0),
            callbacks: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            latency_ns: AtomicI64::new(0),
        }
    }

    pub fn is_playing(&self) -> bool {
        let granted = self.granted.load(Ordering::Acquire);
        granted != 0 && self.clock.play.load(Ordering::Acquire) == granted
    }
}

/// Produces the sound inside an output's audio callback: never waits, locks, allocates or frees memory.
pub struct Renderer {
    shared: Arc<Shared>,
    feeds: rtrb::Consumer<Feed>,
    /// Used feeds go back to the audio thread, which frees them.
    trash: rtrb::Producer<Feed>,
    current: Option<Feed>,
    /// The feed that replaces `current`.
    next: Option<Feed>,
    /// Frames of the blend from `current` to `next` already played. 0 = not started.
    blended: i64,
    /// Volume of the fades against clicks, in steps of 1/[`FADE_FRAMES`].
    gain: i64,
    /// Sound came out until the end of the previous buffer.
    flowing: bool,
    /// Ticks, see [`Anchor::floor`].
    floor: i64,
    smoother: Smoother,
}

impl Renderer {
    pub(super) fn new(
        shared: Arc<Shared>,
        feeds: rtrb::Consumer<Feed>,
        trash: rtrb::Producer<Feed>,
    ) -> Renderer {
        shared.idle.store(true, Ordering::Release);
        Renderer {
            shared,
            feeds,
            trash,
            current: None,
            next: None,
            blended: 0,
            gain: 0,
            flowing: false,
            floor: 0,
            smoother: Smoother::default(),
        }
    }

    /// Fills `out` (48 kHz, stereo, interleaved) with the next sound. `audible_at` is when its first sample
    /// will be heard.
    pub fn render(&mut self, out: &mut [f32], audible_at: Instant) {
        out.fill(0.0);
        let shared = Arc::clone(&self.shared);
        let frames = out.len() / 2;
        let reported_ns = shared.clock.nanos(audible_at);
        let audible_ns = self.smoother.next(reported_ns, frames);
        let latency = reported_ns - shared.clock.nanos(Instant::now());
        shared.latency_ns.store(latency, Ordering::Relaxed);

        // Read before the feeds: a granted start implies that its feed has been sent.
        let playing = shared.is_playing();
        self.receive_feeds();
        if !self.flowing {
            self.switch_feed();
        }
        self.play(out, frames, audible_ns, playing);

        if let Some(feed) = &self.current {
            shared.position.store(feed.position, Ordering::Relaxed);
            shared.epoch.store(feed.epoch, Ordering::Release);
            shared.feed.store(feed.id, Ordering::Release);
        }
        shared.idle.store(!self.flowing, Ordering::Release);
        shared.callbacks.fetch_add(1, Ordering::Release);
    }

    fn play(&mut self, out: &mut [f32], frames: usize, audible_ns: i64, playing: bool) {
        let Some(feed) = &self.current else {
            return;
        };
        if !self.flowing {
            // Starting with less than two buffers would soon run dry (spike S3).
            let enough = (2 * frames).clamp(FADE_FRAMES as usize, RING_FRAMES / 2);
            if !playing || feed.ring.slots() < enough {
                return;
            }
            self.flowing = true;
            self.floor = feed
                .hold
                .unwrap_or_else(|| sample_time(feed.position).ticks());
            self.shared.idle.store(false, Ordering::Release);
        }
        let first = feed.position;
        let epoch = feed.epoch;
        let seeked = self.next.as_ref().is_some_and(|next| next.epoch != epoch);
        let wanted = playing && !seeked;
        // About to run dry: fade out over the last frames instead of breaking off.
        let supply = match self.next {
            None => feed.ring.slots(),
            Some(_) => usize::MAX,
        };
        for (i, out) in out.chunks_exact_mut(2).enumerate() {
            let Some(frame) = self.next_frame() else {
                self.flowing = false;
                self.gain = 0;
                break;
            };
            let running_dry = supply < frames && i + FADE_FRAMES as usize >= supply;
            if wanted && !running_dry {
                self.gain = (self.gain + 1).min(FADE_FRAMES);
            } else {
                self.gain = (self.gain - 1).max(0);
            }
            let gain = self.gain as f32 / FADE_FRAMES as f32;
            out[0] = frame[0] * gain;
            out[1] = frame[1] * gain;
            if self.gain == 0 {
                self.flowing = false;
                break;
            }
        }
        if !self.flowing && wanted {
            self.shared.underruns.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(feed) = &self.current {
            self.shared.clock.publish(Anchor {
                epoch,
                audible_ns,
                position: sample_time(first).ticks(),
                floor: self.floor,
                ceil: sample_time(feed.position).ticks(),
            });
        }
    }

    /// The next frame of the current feed, blending over to the next feed where that one begins.
    fn next_frame(&mut self) -> Option<StereoFrame> {
        let current = self.current.as_mut()?;
        let position = current.position;
        let old = current.pop();
        let epoch = current.epoch;
        let Some(next) = self.next.as_mut().filter(|next| next.epoch == epoch) else {
            return old;
        };
        next.skip_to(position);
        if self.blended == 0
            && (next.position != position || next.ring.slots() < FADE_FRAMES as usize)
        {
            return old;
        }
        let Some(new) = next.pop() else {
            return old;
        };
        let old = old.unwrap_or_default();
        self.blended += 1;
        let part = self.blended as f32 / FADE_FRAMES as f32;
        let frame = std::array::from_fn(|c| old[c] + (new[c] - old[c]) * part);
        if self.blended == FADE_FRAMES {
            self.switch_feed();
        }
        Some(frame)
    }

    fn receive_feeds(&mut self) {
        // A blend takes 5 ms; a newer feed can wait that long.
        while self.blended == 0 && self.trash.slots() >= 2 {
            let Ok(feed) = self.feeds.pop() else {
                return;
            };
            if let Some(unused) = self.next.replace(feed) {
                self.discard(unused);
            }
        }
    }

    /// Makes the waiting feed, if there is one, the current one.
    fn switch_feed(&mut self) {
        self.blended = 0;
        if let Some(next) = self.next.take()
            && let Some(old) = self.current.replace(next)
        {
            if let Some(current) = &mut self.current
                && current.epoch == old.epoch
            {
                current.skip_to(old.position);
            }
            self.discard(old);
        }
    }

    fn discard(&mut self, feed: Feed) {
        // There is always room (see `receive_feeds`). If not, leaking is better than freeing memory here.
        if let Err(rtrb::PushError::Full(feed)) = self.trash.push(feed) {
            std::mem::forget(feed);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------------------------------------------

/// What an output needs to run: the source of sound, and where to report that the device is gone.
pub struct Connection {
    pub renderer: Renderer,
    pub errors: ErrorReporter,
}

/// Tells the engine that a stream has ended for good. Not for the audio callback, because it locks.
#[derive(Clone, Default)]
pub struct ErrorReporter(Arc<Mutex<Option<String>>>);

impl ErrorReporter {
    pub fn stream_lost(&self, message: String) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
    }

    pub(super) fn take(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// A place that sound can go to.
pub trait AudioOutput: Send {
    /// Opens a stopped 48 kHz stereo stream that calls [`Renderer::render`] for every buffer. `connect` makes
    /// what the stream needs; an output with several ways to open a stream can call it again for each, and
    /// the last connection counts. Runs on the engine's audio thread.
    fn open(
        &mut self,
        connect: &mut dyn FnMut() -> Connection,
    ) -> Result<Box<dyn OutputStream>, AudioError>;
}

/// An open stream. Dropping it closes it.
pub trait OutputStream {
    fn start(&mut self) -> Result<(), AudioError>;
    fn stop(&mut self) -> Result<(), AudioError>;
}

/// The system's default audio device: through PipeWire, or through ALSA when PipeWire can't be reached.
#[derive(Default)]
pub struct CpalOutput {
    _private: (),
}

impl CpalOutput {
    pub fn new() -> CpalOutput {
        CpalOutput::default()
    }
}

impl AudioOutput for CpalOutput {
    fn open(
        &mut self,
        connect: &mut dyn FnMut() -> Connection,
    ) -> Result<Box<dyn OutputStream>, AudioError> {
        let mut problems = Vec::new();
        for host in [cpal::HostId::PipeWire, cpal::HostId::Alsa] {
            match open_cpal(host, connect()) {
                Ok(stream) => return Ok(Box::new(stream)),
                Err(err) => problems.push(format!("{}: {err}", host.name())),
            }
        }
        Err(AudioError::NoOutput(problems.join("; ")))
    }
}

fn open_cpal(host_id: cpal::HostId, connection: Connection) -> Result<cpal::Stream, cpal::Error> {
    let Connection {
        mut renderer,
        errors,
    } = connection;
    let device = cpal::host_from_id(host_id)?
        .default_output_device()
        .ok_or_else(|| cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable))?;
    let config = cpal::StreamConfig {
        channels: 2,
        sample_rate: RATE,
        buffer_size: cpal::BufferSize::Default,
    };
    let mut timing = DeviceTiming::new(host_id == cpal::HostId::PipeWire);
    device.build_output_stream::<f32, _, _>(
        config,
        move |data, info| {
            let audible_at = timing.audible_at(&info.timestamp(), data.len() / 2);
            renderer.render(data, audible_at);
        },
        move |err| {
            use cpal::ErrorKind::{DeviceNotAvailable, HostUnavailable, StreamInvalidated};
            // The rest (an xrun, a rerouted stream, ALSA's failed latency queries) heals by itself. If it
            // doesn't, the callbacks stop and the engine notices.
            if let DeviceNotAvailable | HostUnavailable | StreamInvalidated = err.kind() {
                errors.stream_lost(err.to_string());
            }
        },
        Some(Duration::from_secs(3)),
    )
}

impl OutputStream for cpal::Stream {
    fn start(&mut self) -> Result<(), AudioError> {
        self.play().map_err(|e| AudioError::Stream(e.to_string()))
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        self.pause().map_err(|e| AudioError::Stream(e.to_string()))
    }
}

/// Turns cpal's timestamps into the `Instant` at which a buffer is heard.
struct DeviceTiming {
    /// The reported callback time is exact (PipeWire: the start of the audio cycle). Otherwise "now" is used.
    exact_callback_time: bool,
    origin: Instant,
    /// Our clock minus cpal's: the smallest difference seen, from the callback that ran with the least delay.
    /// Leaks upwards slowly, to follow clocks that drift apart.
    offset_ns: Option<i128>,
    /// The last believable latency.
    latency: Option<Duration>,
}

impl DeviceTiming {
    const LEAK_NS: i128 = 2_000;

    fn new(exact_callback_time: bool) -> DeviceTiming {
        DeviceTiming {
            exact_callback_time,
            origin: Instant::now(),
            offset_ns: None,
            latency: None,
        }
    }

    fn audible_at(&mut self, stamp: &cpal::OutputStreamTimestamp, frames: usize) -> Instant {
        let now = Instant::now();
        let mut latency = stamp.playback.saturating_duration_since(stamp.callback);
        if latency.is_zero() {
            // ALSA reports 0 for the first callbacks, which can't be true.
            let two_buffers = Duration::from_secs(2 * frames as u64) / RATE;
            latency = self.latency.unwrap_or(two_buffers);
        } else {
            self.latency = Some(latency);
        }
        if !self.exact_callback_time {
            return now + latency;
        }
        let callback_ns = stamp.callback.as_nanos() as i128;
        let now_ns = now.saturating_duration_since(self.origin).as_nanos() as i128;
        let offset = now_ns - callback_ns;
        let smallest = self
            .offset_ns
            .map_or(offset, |known| offset.min(known + Self::LEAK_NS));
        self.offset_ns = Some(smallest);
        // How long ago the audio cycle began.
        let ago = u64::try_from(offset - smallest).unwrap_or(0);
        now.checked_sub(Duration::from_nanos(ago)).unwrap_or(now) + latency
    }
}

/// Called with every buffer that a [`NullOutput`] "plays", and when its first sample would be heard.
pub type Tap = Box<dyn FnMut(&[f32], Instant) + Send>;

/// An output without a device: asks for sound in real time, like a sound card, and throws it away.
pub struct NullOutput {
    buffer_frames: usize,
    latency: Duration,
    tap: Arc<Mutex<Option<Tap>>>,
}

impl NullOutput {
    /// Asks for `buffer_frames` at a time and pretends that they are heard `latency` later.
    pub fn new(buffer_frames: usize, latency: Duration) -> NullOutput {
        NullOutput {
            buffer_frames: buffer_frames.max(1),
            latency,
            tap: Arc::new(Mutex::new(None)),
        }
    }

    /// Lets a test look at what would be heard.
    pub fn with_tap(self, tap: impl FnMut(&[f32], Instant) + Send + 'static) -> NullOutput {
        *self.tap.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(tap));
        self
    }
}

impl AudioOutput for NullOutput {
    fn open(
        &mut self,
        connect: &mut dyn FnMut() -> Connection,
    ) -> Result<Box<dyn OutputStream>, AudioError> {
        let mut renderer = connect().renderer;
        let (commands, inbox) = mpsc::channel::<bool>();
        let (tap, latency) = (Arc::clone(&self.tap), self.latency);
        let mut buffer = vec![0.0f32; self.buffer_frames * 2];
        let period = Duration::from_secs(self.buffer_frames as u64) / RATE;
        let thread = std::thread::Builder::new()
            .name("null-audio".into())
            .spawn(move || {
                // Stopped until the first `true`; ends when the stream is dropped.
                while let Ok(run) = inbox.recv() {
                    if !run {
                        continue;
                    }
                    let mut cycle = Instant::now();
                    loop {
                        match inbox.recv_timeout(cycle.saturating_duration_since(Instant::now())) {
                            Ok(true) => continue,
                            Ok(false) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                        }
                        renderer.render(&mut buffer, cycle + latency);
                        if let Some(tap) = &mut *tap.lock().unwrap_or_else(|e| e.into_inner()) {
                            tap(&buffer, cycle + latency);
                        }
                        cycle += period;
                    }
                }
            })
            .map_err(|e| AudioError::Stream(e.to_string()))?;
        Ok(Box::new(NullStream {
            commands: Some(commands),
            thread: Some(thread),
        }))
    }
}

struct NullStream {
    commands: Option<mpsc::Sender<bool>>,
    thread: Option<JoinHandle<()>>,
}

impl NullStream {
    fn send(&self, run: bool) -> Result<(), AudioError> {
        self.commands
            .as_ref()
            .and_then(|commands| commands.send(run).ok())
            .ok_or_else(|| AudioError::Stream("the null output has ended".into()))
    }
}

impl OutputStream for NullStream {
    fn start(&mut self) -> Result<(), AudioError> {
        self.send(true)
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        self.send(false)
    }
}

impl Drop for NullStream {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
