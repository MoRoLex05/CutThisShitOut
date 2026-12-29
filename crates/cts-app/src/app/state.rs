//! [`AppState`]: everything the app knows while it runs. Widgets read it; only `dispatch` and `events` change it.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use cts_core::autosave::{AutosaveTiming, ExternalChange, Saver};
use cts_core::editor::Editor;
use cts_core::file::{ImportMode, ProjectFolder, SessionState};
use cts_core::id::{ClipId, MediaId};
use cts_core::model::{Project, Sequence};
use cts_core::time::Time;
use cts_engine::audio::output::CpalOutput;
use cts_engine::audio::{AudioEngine, AudioEvent};
use cts_engine::clock::{ClockReader, MasterClock};
use cts_engine::export::Preset;
use cts_engine::jobs::{HeavyOutput, JobEvent, JobId, JobRunner};
use cts_engine::pictures::PicturesEvent;
use cts_engine::playback::{EngineEvents, EngineHandle, EngineOptions, SystemClock};
use cts_engine::timeline::Timeline;

use super::action::{Notice, NoticeArea, NoticeId, NoticeKey, NoticeLevel, UiUpdate};
use super::events::{AppEvent, FolderResult};
use super::imports::ImportBatch;
use super::media_status::{MediaStatus, MediaTable, PendingImports};
use super::pictures::PictureService;
use crate::paths;

/// Makes the clock that playback runs on. Called on a worker thread, because opening a sound device can take
/// seconds. The argument receives the audio engine's events.
pub type ClockFactory = Arc<
    dyn Fn(Box<dyn FnMut(AudioEvent) + Send>) -> Result<Box<dyn MasterClock>, String> + Send + Sync,
>;

/// The real sound device.
pub fn audio_clock() -> ClockFactory {
    Arc::new(|on_event| {
        AudioEngine::new(Box::new(CpalOutput::new()), Timeline::empty(), on_event)
            .map(|engine| Box::new(engine) as Box<dyn MasterClock>)
            .map_err(|err| err.to_string())
    })
}

/// No sound at all; never touches a device. For tests and headless runs.
pub fn silent_clock() -> ClockFactory {
    Arc::new(|_| Ok(Box::new(SystemClock::new())))
}

/// What differs between the real app and tests.
pub struct Config {
    /// New projects are created here.
    pub projects_dir: PathBuf,
    /// Exports go here.
    pub out_dir: PathBuf,
    /// The browser's card pictures. Nothing else may be in it: old files are deleted.
    pub cards_dir: PathBuf,
    pub clock: ClockFactory,
    pub engine: EngineOptions,
    pub autosave: AutosaveTiming,
}

impl Config {
    /// The real folders. `audio`: play through the sound device.
    pub fn from_system(audio: bool) -> Config {
        Config {
            projects_dir: paths::projects_dir(),
            out_dir: paths::videos_dir(),
            cards_dir: paths::cards_dir(),
            clock: if audio { audio_clock() } else { silent_clock() },
            engine: EngineOptions::default(),
            autosave: AutosaveTiming::default(),
        }
    }
}

/// Where the project is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Show the start view.
    NoProject,
    /// A project is being opened or created.
    Opening,
    Open,
    /// Saving and waiting for background work. Edits are ignored.
    Closing,
}

/// What to do once the project is closed.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Then {
    Nothing,
    New,
    Open(PathBuf),
    Quit,
}

/// The open project and what belongs to it.
pub struct OpenProject {
    /// Tells this project's late events from those of the next one.
    pub(super) no: u64,
    pub folder: Arc<ProjectFolder>,
    pub editor: Editor,
    /// `None` while closing: the worker that waits for the disk has it.
    pub(super) saver: Option<Saver>,
    pub(super) session: SessionState,
    pub(super) media: MediaTable,
    /// Worker threads that still hold `folder`, and with it the project's lock.
    pub(super) folder_users: usize,
    /// Everything is saved. Only background work is still being waited for.
    pub(super) saved: bool,
    /// Reload or "keep mine" is running.
    pub(super) deciding: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExportState {
    Waiting,
    Running,
    Done(HeavyOutput),
    Failed(String),
    Cancelled,
}

/// One entry of the export list.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportEntry {
    pub id: JobId,
    pub project_name: String,
    pub preset: Preset,
    pub fit_mb: Option<u32>,
    /// 0.0 to 1.0
    pub progress: f32,
    /// Such as "attempt 2".
    pub status: Option<String>,
    pub state: ExportState,
}

impl ExportEntry {
    pub fn is_finished(&self) -> bool {
        !matches!(self.state, ExportState::Waiting | ExportState::Running)
    }
}

/// See the [module documentation](self). The public fields are for reading.
pub struct AppState {
    pub(super) config: Config,
    pub(super) events: Sender<AppEvent>,
    /// `None` only after `shutdown`.
    pub(super) jobs: Option<JobRunner>,
    pub(super) pictures: PictureService,

    pub(super) engine: Option<EngineHandle>,
    pub(super) engine_no: u64,
    pub(super) engine_count: u64,
    /// The generation of the last command, see [`EngineHandle::send`].
    pub(super) engine_generation: u64,
    /// For whoever runs the event loop, see [`take_engine_events`](Self::take_engine_events).
    pub(super) engine_events: Option<(u64, EngineEvents)>,
    pub(super) preview_size: Option<(u32, u32)>,
    pub(super) drag_preview: bool,

    pub project: Option<OpenProject>,
    pub(super) project_count: u64,
    pub(super) opening: bool,
    pub(super) then: Then,
    /// Copies that are running, waiting or being cancelled, with the project they belong to.
    pub(super) transfers: HashMap<JobId, MediaId>,
    pub(super) ffmpeg_job: Option<JobId>,

    pub selection: HashSet<ClipId>,
    /// Where the playhead stands. Out of date during playback: use [`position`](Self::position).
    pub playhead: Time,
    pub playing: bool,
    pub snapping: bool,
    /// Files being read for an import.
    pub imports: Vec<ImportBatch>,
    /// In the order they run.
    pub exports: Vec<ExportEntry>,
    pub notices: Vec<Notice>,
    pub(super) notice_count: u64,
    /// The project file was changed by something else, and the user hasn't decided yet.
    pub external_change: Option<ExternalChange>,
    /// Closing failed for this reason; the project is still open. Offer [`CloseProject`], [`CloseAnyway`] and
    /// [`StayOpen`].
    ///
    /// [`CloseProject`]: super::AppAction::CloseProject
    /// [`CloseAnyway`]: super::AppAction::CloseAnyway
    /// [`StayOpen`]: super::AppAction::StayOpen
    pub close_error: Option<String>,
    /// `None` until the check is done.
    pub ffmpeg_available: Option<bool>,
    /// The app should end now.
    pub quit: bool,
    /// Quitting was asked for while an export is running or `external_change` is undecided: ask the user.
    pub quit_blocked: bool,

    pub(super) updates: Vec<UiUpdate>,
}

/// Where the events for [`AppState`] arrive.
pub struct Inbox {
    pub events: Receiver<AppEvent>,
    pub jobs: Receiver<JobEvent>,
    pub pictures: Receiver<PicturesEvent>,
}

impl AppState {
    /// Starts the background threads, the check for ffmpeg and the opening of the sound device.
    pub fn new(config: Config) -> io::Result<(AppState, Inbox)> {
        let (events, receiver) = async_channel::unbounded();
        let (jobs, job_events) = JobRunner::new()?;
        let (pictures, picture_events) = PictureService::new(config.cards_dir.clone());
        let mut state = AppState {
            config,
            events,
            jobs: Some(jobs),
            pictures,
            engine: None,
            engine_no: 0,
            engine_count: 0,
            engine_generation: 0,
            engine_events: None,
            preview_size: None,
            drag_preview: false,
            project: None,
            project_count: 0,
            opening: false,
            then: Then::Nothing,
            transfers: HashMap::new(),
            ffmpeg_job: None,
            selection: HashSet::new(),
            playhead: Time::ZERO,
            playing: false,
            snapping: true,
            imports: Vec::new(),
            exports: Vec::new(),
            notices: Vec::new(),
            notice_count: 0,
            external_change: None,
            close_error: None,
            ffmpeg_available: None,
            quit: false,
            quit_blocked: false,
            updates: Vec::new(),
        };
        state.check_ffmpeg();
        state.open_clock();
        let inbox = Inbox {
            events: receiver,
            jobs: job_events,
            pictures: picture_events,
        };
        Ok((state, inbox))
    }

    // Reading ---------------------------------------------------------------------------------------------

    pub fn phase(&self) -> Phase {
        match &self.project {
            Some(project) if project.saver.is_some() => Phase::Open,
            Some(_) => Phase::Closing,
            None if self.opening => Phase::Opening,
            None => Phase::NoProject,
        }
    }

    /// The open project's content.
    pub fn content(&self) -> Option<&Project> {
        self.project.as_ref().map(|p| p.editor.project())
    }

    /// Like [`content`](Self::content), to keep.
    pub fn content_arc(&self) -> Option<Arc<Project>> {
        self.project.as_ref().map(|p| p.editor.snapshot().0)
    }

    /// The timeline. `None` before the first clip was added.
    pub fn sequence(&self) -> Option<&Sequence> {
        self.content()?.sequence()
    }

    /// Where the last clip ends.
    pub fn end(&self) -> Time {
        self.sequence().map_or(Time::ZERO, Sequence::end)
    }

    /// Where the playhead is right now, also during playback.
    pub fn position(&self) -> Time {
        if self.playing
            && let Some(engine) = &self.engine
        {
            let clock = engine.clock();
            // Until the engine has done the last seek, the clock still shows the old place.
            if clock.generation() == self.engine_generation {
                return clock.position_at(Instant::now()).min(self.end());
            }
        }
        self.playhead
    }

    /// Where to draw the playhead on a screen refresh at `at`. Unlike [`position`](Self::position) it runs on
    /// for the moment that the sound takes to stop after a pause.
    pub fn position_at(&self, at: Instant) -> Time {
        match &self.engine {
            Some(engine) if !self.drag_preview => {
                let clock = engine.clock();
                // Until the engine has done the last seek, the clock still shows the old place.
                if clock.generation() == self.engine_generation {
                    return clock.position_at(at).min(self.end());
                }
                self.playhead
            }
            _ => self.playhead,
        }
    }

    /// The clock that decides which frame is due. `None` until the engine runs; [`UiUpdate::Engine`] says when
    /// there is a new one.
    pub fn clock(&self) -> Option<Arc<dyn ClockReader>> {
        self.engine.as_ref().map(EngineHandle::clock)
    }

    pub fn can_undo(&self) -> bool {
        self.project.as_ref().is_some_and(|p| p.editor.can_undo())
    }

    pub fn can_redo(&self) -> bool {
        self.project.as_ref().is_some_and(|p| p.editor.can_redo())
    }

    /// "Split clip"
    pub fn undo_label(&self) -> Option<&str> {
        self.project.as_ref()?.editor.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.project.as_ref()?.editor.redo_label()
    }

    /// `None` for media that isn't in the project.
    pub fn media_status(&self, media: MediaId) -> Option<MediaStatus> {
        self.project.as_ref()?.media.status(media)
    }

    /// Media that can't be played: missing files, and files that were replaced by different ones.
    pub fn missing_media(&self) -> Vec<(MediaId, String)> {
        let Some(project) = &self.project else {
            return Vec::new();
        };
        let media = &project.editor.project().media;
        media
            .values()
            .filter(|m| {
                let status = project.media.status(m.id);
                matches!(status, Some(MediaStatus::Missing | MediaStatus::Changed))
            })
            .map(|m| (m.id, m.name.clone()))
            .collect()
    }

    /// The files that wait for "copy or link?". `None`: hide the bar.
    pub fn pending_imports(&self) -> Option<PendingImports> {
        let project = self.project.as_ref()?;
        project.media.pending(project.editor.project())
    }

    /// The remembered answer to "copy or link?".
    pub fn import_mode(&self) -> Option<ImportMode> {
        self.session()?.import_mode
    }

    /// The last "fit under X MB" value.
    pub fn fit_mb(&self) -> Option<u32> {
        self.session()?.fit_mb
    }

    /// Where exports are written.
    pub fn out_dir(&self) -> &std::path::Path {
        &self.config.out_dir
    }

    /// The view state that was stored with the project.
    pub fn session(&self) -> Option<&SessionState> {
        self.project.as_ref().map(|p| &p.session)
    }

    /// The project as playback and export see it.
    pub(super) fn timeline(&self) -> Option<Timeline> {
        let project = self.project.as_ref()?;
        let (content, revision) = project.editor.snapshot();
        Some(Timeline {
            project: content,
            revision,
            media_paths: project.media.paths(),
            cache_dir: Some(project.folder.cache_dir()),
        })
    }

    // Tools for the other modules -------------------------------------------------------------------------

    pub(super) fn is_open(&self) -> bool {
        self.phase() == Phase::Open
    }

    /// Notes that something has to be redrawn.
    pub(super) fn touch(&mut self, update: UiUpdate) {
        if !self.updates.contains(&update) {
            self.updates.push(update);
        }
    }

    /// The events of a newly started engine, with the engine's number for [`AppEvent::Engine`]. Taken once.
    pub fn take_engine_events(&mut self) -> Option<(u64, EngineEvents)> {
        self.engine_events.take()
    }

    pub(super) fn engine_number(&self) -> u64 {
        self.engine_no
    }

    /// Runs `work` on its own thread and brings the result back as an event.
    pub(super) fn spawn(&self, work: impl FnOnce() -> AppEvent + Send + 'static) {
        let events = self.events.clone();
        std::thread::spawn(move || {
            // Fails only when the app has ended.
            let _ = events.try_send(work());
        });
    }

    /// Like `spawn`, for work in the project folder. Closing waits for it, so that the project's lock is held
    /// as long as anything is written.
    pub(super) fn spawn_in_folder(
        &mut self,
        work: impl FnOnce(&ProjectFolder) -> FolderResult + Send + 'static,
    ) {
        let Some(project) = &mut self.project else {
            return;
        };
        project.folder_users += 1;
        let (no, folder) = (project.no, Arc::clone(&project.folder));
        self.spawn(move || {
            let result = work(&folder);
            drop(folder); // Before the event, which may be what closing waits for.
            AppEvent::Folder { no, result }
        });
    }

    /// Stores the view state, a moment later.
    pub(super) fn save_session(&mut self) {
        if let Some(project) = &self.project
            && let Some(saver) = &project.saver
        {
            saver.view_changed(project.session.clone());
        }
    }

    pub(super) fn notify(
        &mut self,
        key: Option<NoticeKey>,
        area: NoticeArea,
        level: NoticeLevel,
        text: impl Into<String>,
    ) {
        let text = text.into();
        if let Some(old) = self
            .notices
            .iter_mut()
            .find(|notice| key.is_some() && notice.key == key)
        {
            // A repeated error keeps its id, so its bar doesn't flicker. Any other notice gets a new one, so
            // that the timer of the old notice can't take it away.
            if old.text != text || old.level != level {
                self.notice_count += 1;
                old.id = NoticeId(self.notice_count);
                old.text = text;
                old.level = level;
                old.action = None;
                self.touch(UiUpdate::Notices);
            }
            return;
        }
        self.notice_count += 1;
        self.notices.push(Notice {
            id: NoticeId(self.notice_count),
            key,
            area,
            level,
            text,
            action: None,
        });
        self.touch(UiUpdate::Notices);
    }

    /// Takes back the notices for which `gone` is true.
    pub(super) fn clear_notices(&mut self, gone: impl Fn(&NoticeKey) -> bool) {
        let before = self.notices.len();
        self.notices
            .retain(|notice| !notice.key.as_ref().is_some_and(&gone));
        if self.notices.len() != before {
            self.touch(UiUpdate::Notices);
        }
    }

    /// Stops the engine and all jobs and waits for them. Call it when the main loop has ended: nobody drops
    /// the state then, because widgets keep each other alive.
    pub fn shutdown(&mut self) {
        // The picture service writes into the project folder: it is told to stop first, and has ended before the
        // folder's lock is released. Saving doesn't wait for it, as its file may sit on a drive that hangs.
        self.pictures.forget_cards();
        drop(self.forget_pictures());
        let mut project = self.project.take();
        if let Some(project) = &mut project {
            // Its drop waits for a last try to save.
            drop(project.saver.take());
        }
        self.pictures.stop();
        drop(project); // Releases the lock.
        self.engine = None;
        self.jobs = None;
    }
}

/// Drops something whose drop waits, without holding up the UI.
pub(super) fn drop_later(value: impl Send + 'static) {
    std::thread::spawn(move || drop(value));
}

/// How long an info notice stays.
pub const INFO_TIME: Duration = Duration::from_secs(6);
