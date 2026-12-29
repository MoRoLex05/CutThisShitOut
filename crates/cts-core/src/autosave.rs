//! Autosave (ADR 0006, section 4): [`AutosavePolicy`] decides when to write, [`Saver`] does it on its own
//! thread.
//!
//! The rules that protect the user's data:
//!
//! - The project file is checked right before every write. If something else changed or deleted it, saving
//!   pauses until the user has decided ([`Saver::reloaded`] or [`Saver::keep_mine`]).
//! - A failed write is reported and tried again, with growing pauses, until it works.
//! - Closing with an undecided outside change leaves the file alone and keeps our version as a backup.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::file::{
    Backup, FileStamp, ProjectFileState, ProjectFolder, SessionState, content_hash, save_bytes,
};
use crate::model::Project;

/// How many rotating backups are kept.
pub const KEEP_BACKUPS: usize = 20;

// ---------------------------------------------------------------------------------------------------------
// Policy

/// The delays used by autosave. The defaults are the ones from ADR 0006; tests use shorter ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutosaveTiming {
    /// The project is written this long after the last change ...
    pub debounce: Duration,
    /// ... but at least this often while changes keep coming.
    pub max_delay: Duration,
    /// The session state is written this long after the last view change.
    pub view_debounce: Duration,
    /// Time from the first change after a backup to the next backup.
    pub backup_every: Duration,
    /// Pause after a first failed write. It doubles with every further failure ...
    pub retry_first: Duration,
    /// ... up to this.
    pub retry_max: Duration,
    /// How often the saver looks whether the project file was changed by something else.
    pub check_every: Duration,
}

impl Default for AutosaveTiming {
    fn default() -> AutosaveTiming {
        AutosaveTiming {
            debounce: Duration::from_secs(1),
            max_delay: Duration::from_secs(5),
            view_debounce: Duration::from_secs(1),
            backup_every: Duration::from_secs(10 * 60),
            retry_first: Duration::from_secs(2),
            retry_max: Duration::from_secs(30),
            check_every: Duration::from_secs(2),
        }
    }
}

/// What the policy reacts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutosaveEvent {
    /// The project changed (edit, undo or redo).
    Changed,
    /// The view state changed (playhead, zoom, ...).
    ViewChanged,
    /// Time has passed.
    Tick,
    /// The project is being closed: write what is unsaved now.
    Closing,
}

/// What has to be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutosaveAction {
    WriteProject,
    WriteSession,
    WriteBackup,
    PruneBackups,
}

/// One kind of write.
#[derive(Clone, Copy, Debug, Default)]
struct Job {
    /// When to do it. `None`: nothing to do.
    due: Option<Instant>,
    /// Failures in a row.
    failures: u32,
}

impl Job {
    fn take_due(&mut self, now: Instant) -> bool {
        let is_due = self.due.is_some_and(|due| due <= now);
        if is_due {
            self.due = None;
        }
        is_due
    }

    /// New changes must not cut a retry pause short.
    fn is_retrying(&self) -> bool {
        self.failures > 0 && self.due.is_some()
    }
}

/// Decides when to write what. Never looks at the clock or the disk: the current time is passed in.
///
/// A returned action counts as done unless [`failed`](Self::failed) is called for it.
#[derive(Clone, Debug)]
pub struct AutosavePolicy {
    timing: AutosaveTiming,
    project: Job,
    session: Job,
    backup: Job,
    prune: Job,
    /// Where `max_delay` counts from: the first change of a burst, or the last write during it.
    burst_start: Option<Instant>,
    last_change: Option<Instant>,
    paused: bool,
}

impl AutosavePolicy {
    pub fn new(timing: AutosaveTiming) -> AutosavePolicy {
        AutosavePolicy {
            timing,
            project: Job::default(),
            session: Job::default(),
            backup: Job::default(),
            prune: Job::default(),
            burst_start: None,
            last_change: None,
            paused: false,
        }
    }

    /// Takes one event that happened at `now` and returns what to write now, in this order.
    pub fn on_event(&mut self, event: AutosaveEvent, now: Instant) -> Vec<AutosaveAction> {
        match event {
            AutosaveEvent::Changed => {
                self.changed(now);
                Vec::new()
            }
            AutosaveEvent::ViewChanged => {
                if !self.session.is_retrying() {
                    self.session.due = Some(now + self.timing.view_debounce);
                }
                Vec::new()
            }
            AutosaveEvent::Tick => self.due_actions(now),
            AutosaveEvent::Closing => {
                for job in [&mut self.project, &mut self.session] {
                    job.due = job.due.map(|_| now);
                }
                self.due_actions(now)
            }
        }
    }

    /// When the next [`AutosaveEvent::Tick`] will have something to do. `None`: not before another event.
    pub fn next_due(&self) -> Option<Instant> {
        let project = self.project.due.filter(|_| !self.paused);
        [project, self.session.due, self.backup.due, self.prune.due]
            .into_iter()
            .flatten()
            .min()
    }

    /// The action worked: the next failure starts with a short pause again.
    pub fn succeeded(&mut self, action: AutosaveAction) {
        self.job(action).failures = 0;
    }

    /// The action failed: it is returned again after a pause that grows with every failure in a row.
    pub fn failed(&mut self, action: AutosaveAction, now: Instant) {
        let AutosaveTiming {
            retry_first,
            retry_max,
            ..
        } = self.timing;
        let job = self.job(action);
        let factor = 2u32.saturating_pow(job.failures);
        job.failures = job.failures.saturating_add(1);
        job.due = Some(now + retry_first.saturating_mul(factor).min(retry_max));
    }

    /// Stops project writes. Session state and backups go on.
    pub fn pause_project(&mut self) {
        self.paused = true;
    }

    /// Allows project writes again and asks for one immediately.
    pub fn resume_and_write(&mut self, now: Instant) {
        self.paused = false;
        self.project = Job {
            due: Some(now),
            failures: 0,
        };
    }

    /// Allows project writes again. The project was just read from the file, so there is nothing to write.
    pub fn resume_clean(&mut self, now: Instant) {
        self.paused = false;
        self.project = Job::default();
        self.start_backup_timer(now);
    }

    fn changed(&mut self, now: Instant) {
        let quiet = self
            .last_change
            .is_none_or(|last| now.saturating_duration_since(last) >= self.timing.debounce);
        if self.project.due.is_none() && quiet {
            self.burst_start = None;
        }
        self.last_change = Some(now);
        if !self.project.is_retrying() {
            let burst_start = *self.burst_start.get_or_insert(now);
            self.project.due =
                Some((now + self.timing.debounce).min(burst_start + self.timing.max_delay));
        }
        self.start_backup_timer(now);
    }

    fn start_backup_timer(&mut self, now: Instant) {
        self.backup
            .due
            .get_or_insert(now + self.timing.backup_every);
    }

    fn due_actions(&mut self, now: Instant) -> Vec<AutosaveAction> {
        let mut actions = Vec::new();
        if !self.paused && self.project.take_due(now) {
            self.burst_start = Some(now);
            actions.push(AutosaveAction::WriteProject);
        }
        if self.session.take_due(now) {
            actions.push(AutosaveAction::WriteSession);
        }
        if self.backup.take_due(now) {
            actions.push(AutosaveAction::WriteBackup);
            self.prune.due = Some(now);
        }
        if self.prune.take_due(now) {
            actions.push(AutosaveAction::PruneBackups);
        }
        actions
    }

    fn job(&mut self, action: AutosaveAction) -> &mut Job {
        match action {
            AutosaveAction::WriteProject => &mut self.project,
            AutosaveAction::WriteSession => &mut self.session,
            AutosaveAction::WriteBackup => &mut self.backup,
            AutosaveAction::PruneBackups => &mut self.prune,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Saver

/// What something other than the app did to the project file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalChange {
    /// It has other content now.
    Changed(FileStamp),
    /// It was deleted, or the whole project folder was moved.
    Missing,
}

impl ExternalChange {
    /// Compares the content only: a `touch` is not a new change.
    fn is_same(&self, other: &ExternalChange) -> bool {
        match (self, other) {
            (ExternalChange::Changed(a), ExternalChange::Changed(b)) => a.hash == b.hash,
            (ExternalChange::Missing, ExternalChange::Missing) => true,
            _ => false,
        }
    }
}

/// A write that did not work.
#[derive(Debug, thiserror::Error)]
#[error("{} failed: {source}", describe(.action))]
pub struct SaveError {
    pub action: AutosaveAction,
    pub source: io::Error,
}

fn describe(action: &AutosaveAction) -> &'static str {
    match action {
        AutosaveAction::WriteProject => "saving the project",
        AutosaveAction::WriteSession => "saving the view state",
        AutosaveAction::WriteBackup => "writing a backup",
        AutosaveAction::PruneBackups => "deleting old backups",
    }
}

/// News from the saver thread.
#[derive(Debug)]
pub enum SaverEvent {
    /// The project file now holds the project with this [`Editor`](crate::editor::Editor) revision. Also
    /// means that an earlier [`Error`](Self::Error) about the project file is solved.
    Saved { revision: u64, stamp: FileStamp },
    /// The project file was changed or deleted by something else. Project saving is paused until
    /// [`Saver::reloaded`] or [`Saver::keep_mine`]. Sent again if the file changes once more before that.
    ExternalChange(ExternalChange),
    /// A write failed. It is tried again automatically; every failed try sends this event.
    Error(SaveError),
    /// A rotating backup was written.
    BackedUp(Backup),
}

/// How [`Saver::close`] went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloseReport {
    /// Set if the project file was changed outside and nobody decided what to do. The file was left as it is.
    pub external_change: Option<ExternalChange>,
    /// Our version of the project in that case. `None` if the file has exactly the same content.
    pub backup: Option<Backup>,
}

/// Closing failed: the newest changes are not safely on the disk.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct CloseError {
    /// Still running and trying again. Keep it to stay open, or drop it to give the changes up.
    pub saver: Saver,
    #[source]
    pub error: SaveError,
}

enum Message {
    Changed(Arc<Project>, u64),
    ViewChanged(SessionState),
    Reloaded {
        stamp: FileStamp,
        project: Arc<Project>,
        revision: u64,
    },
    KeepMine(Option<FileStamp>),
    Close(Sender<Result<CloseReport, SaveError>>),
}

/// The background thread that writes the project file, `cache/session.json` and the backups. Nothing else may
/// write the project file or the session file while it runs. Backups get a new time stamp each, so "Keep mine" may add
/// one from another thread.
///
/// All methods except [`close`](Self::close) return at once. Dropping the saver also writes what is unsaved
/// and waits for the thread, but can't report problems, so prefer `close`.
#[derive(Debug)]
pub struct Saver {
    sender: Option<Sender<Message>>,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    /// Starts saving an open project. `project` is what [`load`](crate::file::load) returned (or the new,
    /// empty project), `revision` its editor revision and `stamp` the file it came from
    /// ([`LoadReport::stamp`](crate::file::LoadReport)).
    ///
    /// `on_event` is called on the saver thread. It should only pass the event on (for example into an async
    /// channel read by the UI's main loop) and must not wait for the thread that owns the saver.
    pub fn start(
        folder: Arc<ProjectFolder>,
        project: Arc<Project>,
        revision: u64,
        stamp: FileStamp,
        on_event: impl FnMut(SaverEvent) + Send + 'static,
    ) -> io::Result<Saver> {
        let timing = AutosaveTiming::default();
        Saver::start_with_timing(folder, project, revision, stamp, timing, on_event)
    }

    /// Like [`start`](Self::start) with other delays.
    pub fn start_with_timing(
        folder: Arc<ProjectFolder>,
        project: Arc<Project>,
        revision: u64,
        stamp: FileStamp,
        timing: AutosaveTiming,
        on_event: impl FnMut(SaverEvent) + Send + 'static,
    ) -> io::Result<Saver> {
        let (sender, receiver) = channel();
        let worker = Worker {
            folder,
            policy: AutosavePolicy::new(timing),
            check_every: timing.check_every,
            next_check: Instant::now() + timing.check_every,
            project,
            revision,
            session: SessionState::default(),
            last: stamp,
            pending: None,
            accepted: None,
            seen: None,
            on_event: Box::new(on_event),
        };
        let thread = std::thread::Builder::new()
            .name("saver".to_owned())
            .spawn(move || worker.run(&receiver))?;
        Ok(Saver {
            sender: Some(sender),
            thread: Some(thread),
        })
    }

    /// The project changed. Takes [`Editor::snapshot`](crate::editor::Editor::snapshot); call it after every
    /// edit, undo and redo.
    pub fn changed(&self, project: Arc<Project>, revision: u64) {
        self.send(Message::Changed(project, revision));
    }

    /// The view state changed.
    pub fn view_changed(&self, session: SessionState) {
        self.send(Message::ViewChanged(session));
    }

    /// The project file was loaded again after an [`SaverEvent::ExternalChange`]. `stamp` is the one from
    /// that load, `project` and `revision` the editor's snapshot afterwards. Unsaved changes from before the
    /// reload are not written any more.
    pub fn reloaded(&self, stamp: FileStamp, project: Arc<Project>, revision: u64) {
        self.send(Message::Reloaded {
            stamp,
            project,
            revision,
        });
    }

    /// Answers a reported outside change: overwrite the version `seen`, or create the file again if there was
    /// none. `seen` is what the caller really found (and backed up), which may be newer than the report. If the
    /// file is different by now, that is reported instead of overwritten. Ignored if no question is open.
    pub fn keep_mine(&self, seen: Option<FileStamp>) {
        self.send(Message::KeepMine(seen));
    }

    /// Writes everything that is unsaved, stops the thread and waits for it. This blocks for as long as the
    /// disk needs.
    ///
    /// If the project can't be saved, the saver is handed back in the error and keeps running. A failure to
    /// save only the view state is sent as an event and doesn't stop closing.
    pub fn close(self) -> Result<CloseReport, CloseError> {
        let (reply, answer) = channel();
        self.send(Message::Close(reply));
        let result = answer.recv().unwrap_or_else(|_| {
            Err(SaveError {
                action: AutosaveAction::WriteProject,
                source: io::Error::other("the saver thread has stopped unexpectedly"),
            })
        });
        // On success the thread is ending, and dropping `self` waits for it.
        result.map_err(|error| CloseError { saver: self, error })
    }

    /// Sending only fails if the thread has crashed; `close` reports that.
    fn send(&self, message: Message) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(message);
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        drop(self.sender.take()); // Tells the thread to finish.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Changes whenever the file is written or replaced, even by tools that keep the modification time.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileSignature {
    size: u64,
    inode: u64,
    modified: (i64, i64),
    status_changed: (i64, i64),
}

impl FileSignature {
    fn read(path: &Path) -> io::Result<FileSignature> {
        let meta = fs::metadata(path)?;
        Ok(FileSignature {
            size: meta.size(),
            inode: meta.ino(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            status_changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

/// The state of the saver thread.
struct Worker {
    folder: Arc<ProjectFolder>,
    policy: AutosavePolicy,
    check_every: Duration,
    next_check: Instant,
    project: Arc<Project>,
    revision: u64,
    session: SessionState,
    /// The project file as the app last read or wrote it.
    last: FileStamp,
    /// A reported outside change the user has not decided about. Project writes are paused.
    pending: Option<ExternalChange>,
    /// The outside change the user agreed to overwrite. Kept until a write has worked.
    accepted: Option<ExternalChange>,
    /// The file's signature when its content was last compared.
    seen: Option<FileSignature>,
    on_event: Box<dyn FnMut(SaverEvent) + Send>,
}

impl Worker {
    fn run(mut self, messages: &Receiver<Message>) {
        loop {
            let wake = match self.policy.next_due() {
                Some(due) => due.min(self.next_check),
                None => self.next_check,
            };
            match messages.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(Message::Close(reply)) => {
                    let result = self.finish();
                    let done = result.is_ok();
                    let _ = reply.send(result);
                    if done {
                        return;
                    }
                }
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if let Err(error) = self.finish() {
                        self.emit(SaverEvent::Error(error));
                    }
                    return;
                }
            }
            for action in self.policy.on_event(AutosaveEvent::Tick, Instant::now()) {
                if let Err(error) = self.perform(action) {
                    self.emit(SaverEvent::Error(error));
                }
            }
            if Instant::now() >= self.next_check {
                self.look_for_outside_change();
                self.next_check = Instant::now() + self.check_every;
            }
        }
    }

    fn handle(&mut self, message: Message) {
        let now = Instant::now();
        match message {
            Message::Changed(project, revision) => {
                // The same snapshot again, for example right after `reloaded`, is not a change.
                if !Arc::ptr_eq(&project, &self.project) {
                    self.project = project;
                    self.policy.on_event(AutosaveEvent::Changed, now);
                }
                self.revision = revision;
            }
            Message::ViewChanged(session) => {
                self.session = session;
                self.policy.on_event(AutosaveEvent::ViewChanged, now);
            }
            Message::Reloaded {
                stamp,
                project,
                revision,
            } => {
                self.project = project;
                self.revision = revision;
                self.last = stamp;
                self.pending = None;
                self.accepted = None;
                self.seen = None;
                self.policy.resume_clean(now);
            }
            Message::KeepMine(seen) => {
                if self.pending.take().is_some() {
                    self.accepted = Some(match seen {
                        Some(stamp) => ExternalChange::Changed(stamp),
                        None => ExternalChange::Missing,
                    });
                    self.policy.resume_and_write(now);
                }
            }
            Message::Close(_) => unreachable!("handled in `run`"),
        }
    }

    /// Does one action and tells the policy how it went.
    fn perform(&mut self, action: AutosaveAction) -> Result<(), SaveError> {
        let result = match action {
            AutosaveAction::WriteProject => self.write_project(),
            AutosaveAction::WriteSession => self.folder.write_session(&self.session),
            AutosaveAction::WriteBackup => self.write_backup().map(drop),
            AutosaveAction::PruneBackups => self.folder.prune_backups(KEEP_BACKUPS).map(drop),
        };
        match result {
            Ok(()) => {
                self.policy.succeeded(action);
                Ok(())
            }
            Err(source) => {
                self.policy.failed(action, Instant::now());
                Err(SaveError { action, source })
            }
        }
    }

    /// Writes the project file, unless something else has changed it: then this reports the change and
    /// writes nothing.
    fn write_project(&mut self) -> io::Result<()> {
        let bytes = self.project_bytes()?;
        // Last thing before the write, to leave as little time as possible for an edit in between.
        if !self.may_overwrite()? {
            return Ok(());
        }
        match self.folder.write_project(&bytes) {
            Ok(stamp) => {
                self.wrote(stamp);
                self.emit(SaverEvent::Saved {
                    revision: self.revision,
                    stamp,
                });
                Ok(())
            }
            Err(error) => {
                if let Some(stamp) = error.written {
                    self.wrote(stamp);
                }
                Err(error.source)
            }
        }
    }

    fn wrote(&mut self, stamp: FileStamp) {
        self.last = stamp;
        self.accepted = None;
        self.seen = None;
    }

    fn write_backup(&mut self) -> io::Result<Backup> {
        let bytes = self.project_bytes()?;
        let backup = self.folder.write_backup(&bytes, SystemTime::now())?;
        self.emit(SaverEvent::BackedUp(backup.clone()));
        Ok(backup)
    }

    fn project_bytes(&self) -> io::Result<Vec<u8>> {
        save_bytes(&self.project).map_err(io::Error::other)
    }

    /// Compares the content of the project file with what we know. Pauses saving and reports it if something
    /// else has changed the file.
    fn may_overwrite(&mut self) -> io::Result<bool> {
        let change = match self.folder.check_project_file(&self.last)? {
            // Even if it was changed and put back: a reported change stays open until the user decides.
            ProjectFileState::Unchanged => return Ok(self.pending.is_none()),
            ProjectFileState::Changed(stamp) => ExternalChange::Changed(stamp),
            ProjectFileState::Missing => ExternalChange::Missing,
        };
        if self.accepted.is_some_and(|known| known.is_same(&change)) {
            return Ok(true);
        }
        if !self.pending.is_some_and(|known| known.is_same(&change)) {
            self.pending = Some(change);
            self.accepted = None;
            self.policy.pause_project();
            self.emit(SaverEvent::ExternalChange(change));
        }
        Ok(false)
    }

    /// The regular check. Reads the content only if the file looks different from the last time.
    fn look_for_outside_change(&mut self) {
        let signature = match FileSignature::read(&self.folder.project_file()) {
            Ok(signature) if self.seen == Some(signature) => return,
            Ok(signature) => Some(signature),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            // Not a change. If it lasts, the next save reports it.
            Err(_) => return,
        };
        // The signature is older than the content we compare, so a write in between is seen next time.
        if self.may_overwrite().is_ok() {
            self.seen = signature;
        }
    }

    /// Writes everything unsaved. After an error the saver can go on as before.
    fn finish(&mut self) -> Result<CloseReport, SaveError> {
        // Also without unsaved changes: the outside change may have replaced our last version. If reading
        // fails here, a needed write fails as well and reports it.
        let _ = self.may_overwrite();
        let mut unsaved = None;
        for action in self.policy.on_event(AutosaveEvent::Closing, Instant::now()) {
            match self.perform(action) {
                Err(error) if action == AutosaveAction::WriteProject => unsaved = Some(error),
                Err(error) => self.emit(SaverEvent::Error(error)),
                Ok(()) => {}
            }
        }
        if let Some(error) = unsaved {
            return Err(error);
        }
        let Some(change) = self.pending else {
            return Ok(CloseReport::default());
        };
        let backup = self.keep_our_version(&change).map_err(|source| SaveError {
            action: AutosaveAction::WriteBackup,
            source,
        })?;
        if let Err(error) = self.perform(AutosaveAction::PruneBackups) {
            self.emit(SaverEvent::Error(error));
        }
        Ok(CloseReport {
            external_change: Some(change),
            backup,
        })
    }

    fn keep_our_version(&mut self, change: &ExternalChange) -> io::Result<Option<Backup>> {
        if let ExternalChange::Changed(stamp) = change
            && stamp.hash == content_hash(&self.project_bytes()?)
        {
            return Ok(None);
        }
        self.write_backup().map(Some)
    }

    fn emit(&mut self, event: SaverEvent) {
        // A bug in the receiver must not stop the saving.
        let _ = catch_unwind(AssertUnwindSafe(|| (self.on_event)(event)));
    }
}
