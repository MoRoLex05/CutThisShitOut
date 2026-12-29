//! The job runner: background work in three lanes, each on its own thread (ADR 0003, "Threads and messages").
//!
//! - **light:** probing an import (with fingerprint and frame index) and the `ffmpeg` tool check.
//! - **I/O:** copies into the project's `media/` folder, so a large copy doesn't hold up probing.
//! - **heavy:** export (later proxies too), strictly one at a time in the order submitted.
//!
//! Every submitted job ends with exactly one [`JobEventKind::Done`] or [`JobEventKind::Failed`], as long as the
//! runner lives. A panic inside a job becomes `Failed`.

mod heavy;
mod io;
mod light;

use std::any::Any;
use std::collections::VecDeque;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use cts_core::id::MediaId;

pub use heavy::{HeavyOutput, HeavyWork};
pub use light::{Imported, index_path};
pub(crate) use light::{create_cache_folder, save_index};

/// The shortest time between two progress events of one job (at most about 16 per second).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(60);

/// Names one submitted job. Unique within its [`JobRunner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobId(u64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "job {}", self.0)
    }
}

/// Something to do in the background.
pub enum Job {
    /// Light lane. Reads everything an import needs from `path`: fingerprint, probe and, for video and
    /// animations, a frame index saved to [`index_path`]`(cache_dir, media)`. Ends in
    /// [`JobResult::Imported`], or `Failed` with a reason that can be shown to the user.
    Import {
        path: PathBuf,
        media: MediaId,
        /// The project's `cache/` folder.
        cache_dir: PathBuf,
    },
    /// Light lane. Runs `ffmpeg -version`.
    CheckFfmpeg,
    /// I/O lane. [`cts_core::file::copy_into`]: `dest` must not exist, and only appears when complete.
    Copy { source: PathBuf, dest: PathBuf },
    /// Heavy lane. Any long work; see [`Job::heavy`].
    Heavy(HeavyWork),
}

impl Job {
    /// A heavy-lane job. `work` must look at [`JobContext::cancelled`] at least every 100 ms, stop its child
    /// processes, remove its temporary files and then return (normally `Err(JobError::Cancelled)`).
    pub fn heavy(
        work: impl FnOnce(&JobContext) -> Result<HeavyOutput, JobError> + Send + 'static,
    ) -> Job {
        Job::Heavy(Box::new(work))
    }
}

/// Why a job did not produce a result.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    #[error("cancelled")]
    Cancelled,
    /// A reason that can be shown to the user.
    #[error("{0}")]
    Failed(String),
}

/// What a finished job produced.
#[derive(Clone, Debug, PartialEq)]
pub enum JobResult {
    Imported(Box<Imported>),
    /// The first line of `ffmpeg -version`.
    Ffmpeg(String),
    /// The copy is complete and at this path.
    Copied(PathBuf),
    Heavy(HeavyOutput),
    /// The job stopped because of [`JobRunner::cancel`].
    Cancelled,
}

/// One message from a job.
#[derive(Clone, Debug, PartialEq)]
pub struct JobEvent {
    pub id: JobId,
    pub kind: JobEventKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JobEventKind {
    /// 0.0 to 1.0. May start again at 0 (a new attempt).
    Progress(f32),
    /// A short text about the current step, such as "attempt 2".
    Status(String),
    Done(JobResult),
    Failed(String),
}

/// What a running job uses to report progress and to notice a cancel.
pub struct JobContext {
    id: JobId,
    events: Sender<JobEvent>,
    cancel: Arc<AtomicBool>,
    last: Mutex<LastReport>,
}

#[derive(Default)]
struct LastReport {
    progress_at: Option<Instant>,
    status: String,
}

impl JobContext {
    /// Reports how far the job is, 0.0 to 1.0. Call as often as you like: events are throttled, except for
    /// the first one and 1.0.
    pub fn progress(&self, fraction: f32) {
        if !fraction.is_finite() {
            return;
        }
        let fraction = fraction.clamp(0.0, 1.0);
        let mut last = lock(&self.last);
        let now = Instant::now();
        let due = last
            .progress_at
            .is_none_or(|at| now.duration_since(at) >= PROGRESS_INTERVAL);
        if due || fraction >= 1.0 {
            last.progress_at = Some(now);
            self.send(JobEventKind::Progress(fraction));
        }
    }

    /// Reports a short status text. Repeating the current text sends nothing. The next [`progress`] call after
    /// a new text is not throttled.
    ///
    /// [`progress`]: JobContext::progress
    pub fn progress_text(&self, text: &str) {
        let mut last = lock(&self.last);
        if last.status != text {
            text.clone_into(&mut last.status);
            last.progress_at = None;
            self.send(JobEventKind::Status(text.to_owned()));
        }
    }

    /// True once the job should stop.
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The flag behind [`cancelled`](Self::cancelled), for functions that take one.
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    /// The same flag, for work that keeps it, such as a decoder.
    pub(crate) fn shared_cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    fn check_cancel(&self) -> Result<(), JobError> {
        if self.cancelled() {
            Err(JobError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn send(&self, kind: JobEventKind) {
        send(&self.events, self.id, kind);
    }
}

/// The channel is unbounded, so this never blocks. A dropped receiver just means nobody is listening.
fn send(events: &Sender<JobEvent>, id: JobId, kind: JobEventKind) {
    let _ = events.try_send(JobEvent { id, kind });
}

/// No code panics while holding one of these locks, and the data stays consistent if it did.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type Work = Box<dyn FnOnce(&JobContext) -> Result<JobResult, JobError> + Send>;

struct Pending {
    id: JobId,
    work: Work,
}

#[derive(Default)]
struct LaneState {
    queue: VecDeque<Pending>,
    running: Option<(JobId, Arc<AtomicBool>)>,
    shutdown: bool,
}

#[derive(Default)]
struct Lane {
    state: Mutex<LaneState>,
    wake: Condvar,
}

impl Lane {
    /// The lane's thread: runs queued jobs one after the other until shutdown.
    fn run(&self, events: &Sender<JobEvent>) {
        loop {
            let (job, cancel) = {
                let mut state = lock(&self.state);
                loop {
                    if state.shutdown {
                        return;
                    }
                    if let Some(job) = state.queue.pop_front() {
                        // Under the same lock as the pop, so `cancel` always finds the job in one place.
                        let cancel = Arc::new(AtomicBool::new(false));
                        state.running = Some((job.id, cancel.clone()));
                        break (job, cancel);
                    }
                    state = self
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            let context = JobContext {
                id: job.id,
                events: events.clone(),
                cancel,
                last: Mutex::default(),
            };
            let work = job.work;
            let outcome = catch_unwind(AssertUnwindSafe(|| work(&context)));
            lock(&self.state).running = None;
            context.send(match outcome {
                Ok(Ok(result)) => JobEventKind::Done(result),
                Ok(Err(JobError::Cancelled)) => JobEventKind::Done(JobResult::Cancelled),
                // An error caused by the cancel (a killed child process, say) is not a failure.
                Ok(Err(_)) if context.cancelled() => JobEventKind::Done(JobResult::Cancelled),
                Ok(Err(JobError::Failed(reason))) => JobEventKind::Failed(reason),
                Err(panic) => JobEventKind::Failed(format!(
                    "the job crashed: {}",
                    panic_message(panic.as_ref())
                )),
            });
        }
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown error")
}

const LIGHT: usize = 0;
const IO: usize = 1;
const HEAVY: usize = 2;
const LANE_NAMES: [&str; 3] = ["cts-jobs-light", "cts-jobs-io", "cts-jobs-heavy"];

/// Runs [`Job`]s. Dropping it cancels everything and waits for the lane threads, so a heavy job that ignores
/// [`JobContext::cancelled`] delays the drop.
pub struct JobRunner {
    lanes: [Arc<Lane>; 3],
    threads: Vec<JoinHandle<()>>,
    events: Sender<JobEvent>,
    next_id: AtomicU64,
}

impl JobRunner {
    /// Starts the three lane threads. All events of all jobs arrive on the returned channel.
    ///
    /// # Errors
    /// If the system can't start a thread.
    pub fn new() -> std::io::Result<(JobRunner, Receiver<JobEvent>)> {
        let (events, receiver) = async_channel::unbounded();
        let mut runner = JobRunner {
            lanes: Default::default(),
            threads: Vec::new(),
            events,
            next_id: AtomicU64::new(1),
        };
        for (lane, name) in runner.lanes.iter().zip(LANE_NAMES) {
            let (lane, events) = (lane.clone(), runner.events.clone());
            let thread = thread::Builder::new()
                .name(name.to_owned())
                .spawn(move || lane.run(&events))?;
            runner.threads.push(thread);
        }
        Ok((runner, receiver))
    }

    /// Queues a job in its lane and returns at once.
    pub fn submit(&self, job: Job) -> JobId {
        let id = JobId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (lane, work): (usize, Work) = match job {
            Job::Import {
                path,
                media,
                cache_dir,
            } => (
                LIGHT,
                Box::new(move |context| light::import(context, &path, media, &cache_dir)),
            ),
            Job::CheckFfmpeg => (LIGHT, Box::new(light::check_ffmpeg)),
            Job::Copy { source, dest } => (
                IO,
                Box::new(move |context| io::copy(context, &source, dest)),
            ),
            Job::Heavy(work) => (HEAVY, Box::new(move |context| heavy::run(context, work))),
        };
        let lane = &self.lanes[lane];
        lock(&lane.state).queue.push_back(Pending { id, work });
        lane.wake.notify_one();
        id
    }

    /// Cancels a job. A waiting job is removed and reports [`JobResult::Cancelled`] at once; a running one is
    /// asked to stop. A job that finishes anyway reports its normal result (a `Copy` that was already complete
    /// stays on disk), so check the event, not the call. Unknown and finished ids are ignored.
    pub fn cancel(&self, id: JobId) {
        for lane in &self.lanes {
            let removed = {
                let mut state = lock(&lane.state);
                if let Some((running, flag)) = &state.running
                    && *running == id
                {
                    flag.store(true, Ordering::Relaxed);
                    return;
                }
                let position = state.queue.iter().position(|job| job.id == id);
                position.and_then(|position| state.queue.remove(position))
            };
            if removed.is_some() {
                send(&self.events, id, JobEventKind::Done(JobResult::Cancelled));
                return;
            }
        }
    }
}

impl Drop for JobRunner {
    fn drop(&mut self) {
        for lane in &self.lanes {
            let dropped = {
                let mut state = lock(&lane.state);
                state.shutdown = true;
                if let Some((_, flag)) = &state.running {
                    flag.store(true, Ordering::Relaxed);
                }
                std::mem::take(&mut state.queue)
            };
            lane.wake.notify_all();
            for job in dropped {
                send(
                    &self.events,
                    job.id,
                    JobEventKind::Done(JobResult::Cancelled),
                );
            }
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
