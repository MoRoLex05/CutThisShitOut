//! What comes back from the background: jobs, the saver, the engine, the sound device and worker threads.
//!
//! Events of a project or engine that is gone carry its number and are dropped.

use std::path::Path;
use std::sync::Arc;

use cts_core::autosave::{AutosaveAction, CloseError, CloseReport, Saver, SaverEvent};
use cts_core::editor::{CHANGED_OUTSIDE, Editor};
use cts_core::file::{
    Backup, FileStamp, ImportError, LoadError, LoadReport, ProjectFolder, SessionState,
};
use cts_core::id::{MediaId, RandomIds};
use cts_core::model::Project;
use cts_core::time::Time;
use cts_engine::audio::AudioEvent;
use cts_engine::audio::mix::AudioWarning;
use cts_engine::clock::MasterClock;
use cts_engine::jobs::{JobEvent, JobEventKind, JobId, JobResult};
use cts_engine::playback::{EngineCmd, EngineEvent, SystemClock};

use super::action::{AppAction, NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::media_status::{Checked, MediaStatus, MediaTable};
use super::state::{AppState, ExportState, OpenProject, drop_later};

/// A message from a background thread.
pub enum AppEvent {
    /// A folder was opened or created, or could not be. The error is for the user.
    Opened {
        /// What to say before the error, such as "Can't open holiday".
        failure: String,
        opened: Result<Box<Opened>, String>,
    },
    Closed {
        no: u64,
        result: Box<Result<CloseReport, CloseError>>,
    },
    Saver {
        no: u64,
        event: SaverEvent,
    },
    Folder {
        no: u64,
        result: FolderResult,
    },
    Clock {
        no: u64,
        clock: Result<Box<dyn MasterClock>, String>,
    },
    Audio {
        no: u64,
        event: AudioEvent,
    },
    /// Without frames: those go straight to the preview.
    Engine {
        no: u64,
        event: EngineEvent,
    },
}

/// A project fresh from the disk.
pub struct Opened {
    pub folder: ProjectFolder,
    pub project: Project,
    pub report: LoadReport,
    pub session: SessionState,
}

/// What a worker did in the project folder.
pub enum FolderResult {
    MediaChecked(Vec<Checked>),
    /// Which files are on the same drive as the project.
    CanLink(Vec<(MediaId, bool)>),
    Linked {
        media: MediaId,
        result: Result<(), ImportError>,
    },
    /// The copy of an undone import was removed, or left alone if it wasn't surely ours.
    CleanedUp(MediaId),
    Reloaded(Result<Box<(Project, LoadReport)>, LoadError>),
    /// The backup made for "keep mine". `None`: the file was deleted.
    OutsideSaved(std::io::Result<Option<(FileStamp, Backup)>>),
    Nothing,
}

/// Takes one event and says what to redraw.
pub fn handle_event(state: &mut AppState, event: AppEvent) -> Vec<UiUpdate> {
    state.handle(event);
    std::mem::take(&mut state.updates)
}

/// Takes one event of the job runner.
pub fn handle_job_event(state: &mut AppState, event: JobEvent) -> Vec<UiUpdate> {
    state.handle_job(event.id, event.kind);
    std::mem::take(&mut state.updates)
}

impl AppState {
    fn handle(&mut self, event: AppEvent) {
        match event {
            AppEvent::Opened { failure, opened } => self.opened(&failure, opened),
            AppEvent::Closed { no, result } => self.closed(no, *result),
            AppEvent::Saver { no, event } => {
                if self.project.as_ref().is_some_and(|p| p.no == no) {
                    self.saver_event(event);
                }
            }
            AppEvent::Folder { no, result } => {
                let Some(project) = self.project.as_mut().filter(|p| p.no == no) else {
                    return;
                };
                project.folder_users -= 1;
                if project.saved {
                    self.finish_closing_if_idle();
                } else {
                    self.folder_result(result);
                }
            }
            AppEvent::Clock { no, clock } => self.clock_opened(no, clock),
            AppEvent::Audio { no, event } => {
                if no == self.engine_no {
                    self.audio_event(event);
                }
            }
            AppEvent::Engine { no, event } => {
                if no == self.engine_no {
                    self.engine_event(event);
                }
            }
        }
    }

    // The project -----------------------------------------------------------------------------------------

    fn opened(&mut self, failure: &str, opened: Result<Box<Opened>, String>) {
        self.opening = false;
        self.touch(UiUpdate::Phase);
        let result = opened.and_then(|opened| self.start_project(*opened));
        if let Err(reason) = result {
            self.notify(
                Some(NoticeKey::Project),
                NoticeArea::Timeline,
                NoticeLevel::Error,
                format!("{failure}: {reason}"),
            );
        }
    }

    fn start_project(&mut self, opened: Opened) -> Result<(), String> {
        let Opened {
            folder,
            project,
            report,
            session,
        } = opened;
        self.project_count += 1;
        let no = self.project_count;
        let folder = Arc::new(folder);
        let editor = Editor::new(project, Box::new(RandomIds));
        let (content, revision) = editor.snapshot();
        let events = self.events.clone();
        let saver = Saver::start_with_timing(
            Arc::clone(&folder),
            content,
            revision,
            report.stamp,
            self.config.autosave,
            move |event| {
                let _ = events.try_send(AppEvent::Saver { no, event });
            },
        )
        .map_err(|err| err.to_string())?;
        let playhead = session.playhead;
        self.project = Some(OpenProject {
            no,
            folder,
            editor,
            saver: Some(saver),
            session,
            media: MediaTable::default(),
            folder_users: 0,
            saved: false,
            deciding: false,
        });
        self.playhead = playhead.min(self.end());
        self.reconcile_media(); // Starts the check of all files.
        self.push_timeline();
        self.send(EngineCmd::Seek(self.playhead));
        self.touch_project();
        if let Some(version) = report.migrated_from {
            self.notify(
                Some(NoticeKey::Project),
                NoticeArea::Timeline,
                NoticeLevel::Info,
                format!(
                    "This project was made with an older version (format {version}) and has been \
                     upgraded. The old file is in backups/."
                ),
            );
        }
        Ok(())
    }

    fn closed(&mut self, no: u64, result: Result<CloseReport, CloseError>) {
        let Some(project) = self.project.as_mut().filter(|p| p.no == no) else {
            // Closed by force meanwhile. The saver's drop waits for the disk.
            drop_later(result);
            return;
        };
        match result {
            Ok(report) => {
                project.saved = true;
                if report.external_change.is_some()
                    && let Some(backup) = report.backup
                {
                    // Without a key: opening the next project must not take it back.
                    self.notify(
                        None,
                        NoticeArea::Timeline,
                        NoticeLevel::Warning,
                        format!(
                            "The project file was changed outside the app and was left as it is. \
                             Your version is in {}",
                            backup.path.display()
                        ),
                    );
                }
                self.report_dropped_imports();
                self.add_finished_imports(); // Drops them.
                self.cancel_project_jobs();
                self.finish_closing_if_idle();
            }
            Err(CloseError { saver, error }) => {
                project.saver = Some(saver);
                self.close_error = Some(error.to_string());
                self.touch(UiUpdate::Phase);
                self.add_finished_imports();
            }
        }
    }

    fn saver_event(&mut self, event: SaverEvent) {
        match event {
            SaverEvent::Saved { .. } => {
                self.clear_notices(|key| *key == NoticeKey::Save(AutosaveAction::WriteProject));
                // The saver never writes while a question is open, so this one crossed the user's answer.
                if self.external_change.take().is_some() {
                    self.touch(UiUpdate::ExternalChange);
                    self.forget_quit_question();
                }
            }
            SaverEvent::BackedUp(_) => {
                self.clear_notices(|key| *key == NoticeKey::Save(AutosaveAction::WriteBackup));
            }
            SaverEvent::ExternalChange(change) => {
                // An older "Kept your version" is no longer true.
                self.clear_notices(|key| *key == NoticeKey::Outside);
                self.external_change = Some(change);
                self.touch(UiUpdate::ExternalChange);
            }
            SaverEvent::Error(error) => match error.action {
                AutosaveAction::WriteProject | AutosaveAction::WriteBackup => self.notify(
                    Some(NoticeKey::Save(error.action)),
                    NoticeArea::Timeline,
                    NoticeLevel::Error,
                    format!("Problem: {error}. Trying again."),
                ),
                // Nothing of value is lost.
                AutosaveAction::WriteSession | AutosaveAction::PruneBackups => eprintln!("{error}"),
            },
        }
    }

    fn folder_result(&mut self, result: FolderResult) {
        match result {
            FolderResult::MediaChecked(checked) => self.media_checked(checked),
            FolderResult::CanLink(answers) => self.can_link_known(answers),
            FolderResult::Linked { media, result } => self.linked(media, result),
            FolderResult::CleanedUp(media) => self.cleaned_up(media),
            FolderResult::Reloaded(loaded) => self.reloaded(loaded),
            FolderResult::OutsideSaved(result) => self.outside_saved(result),
            FolderResult::Nothing => {}
        }
    }

    fn outside_notice(&mut self, level: NoticeLevel, text: String) {
        self.notify(Some(NoticeKey::Outside), NoticeArea::Timeline, level, text);
    }

    fn reloaded(&mut self, loaded: Result<Box<(Project, LoadReport)>, LoadError>) {
        let Some(project) = &mut self.project else {
            return;
        };
        project.deciding = false;
        // Closing meanwhile: the saver keeps our version as a backup.
        let Some(saver) = &project.saver else {
            return;
        };
        let result = loaded.map_err(|err| err.to_string()).and_then(|loaded| {
            let (content, report) = *loaded;
            project
                .editor
                .replace_project(content, CHANGED_OUTSIDE)
                .map_err(|err| err.to_string())?;
            let (content, revision) = project.editor.snapshot();
            saver.reloaded(report.stamp, content, revision);
            Ok(())
        });
        match result {
            Ok(()) => {
                self.external_change = None;
                self.touch(UiUpdate::ExternalChange);
                self.forget_quit_question();
                self.clear_notices(|key| *key == NoticeKey::Outside);
                self.project_changed();
                self.check_all_media();
            }
            // The question stays open.
            Err(reason) => self.outside_notice(
                NoticeLevel::Error,
                format!("Can't reload the project: {reason}"),
            ),
        }
    }

    fn outside_saved(&mut self, result: std::io::Result<Option<(FileStamp, Backup)>>) {
        let Some(project) = &mut self.project else {
            return;
        };
        project.deciding = false;
        let saved = match result {
            Ok(saved) => saved,
            Err(err) => {
                self.outside_notice(
                    NoticeLevel::Error,
                    format!(
                        "The version on disk can't be backed up, so it was not overwritten: {err}"
                    ),
                );
                return;
            }
        };
        let Some(saver) = &project.saver else {
            return;
        };
        // Only the version in the backup may be overwritten. If the file is different by now, the saver asks again.
        saver.keep_mine(saved.as_ref().map(|(stamp, _)| *stamp));
        self.external_change = None;
        self.touch(UiUpdate::ExternalChange);
        self.forget_quit_question();
        self.clear_notices(|key| *key == NoticeKey::Outside);
        if let Some((_, backup)) = saved {
            let name = backup.path.file_name().unwrap_or_default();
            self.outside_notice(
                NoticeLevel::Info,
                format!(
                    "Kept your version. The other one is in backups/{}",
                    name.to_string_lossy()
                ),
            );
        }
    }

    // Playback --------------------------------------------------------------------------------------------

    fn clock_opened(&mut self, no: u64, clock: Result<Box<dyn MasterClock>, String>) {
        if no != self.engine_count {
            // A newer attempt is running.
            drop_later(clock);
            return;
        }
        match clock {
            Ok(clock) => self.start_engine(no, clock),
            Err(reason) => {
                // After a failed retry, the silent engine is already running.
                if self.engine.is_none() {
                    self.start_engine(no, Box::new(SystemClock::new()));
                }
                self.no_sound(&reason);
            }
        }
    }

    fn no_sound(&mut self, reason: &str) {
        self.notify(
            Some(NoticeKey::Audio),
            NoticeArea::Timeline,
            NoticeLevel::Warning,
            format!("Playing without sound: {reason}"),
        );
        for notice in &mut self.notices {
            if notice.key == Some(NoticeKey::Audio) {
                notice.action = Some(("Try again", AppAction::RetryAudio));
            }
        }
    }

    fn audio_event(&mut self, event: AudioEvent) {
        match event {
            AudioEvent::OutputFailed(error) => {
                self.engine_count += 1;
                self.start_engine(self.engine_count, Box::new(SystemClock::new()));
                self.no_sound(&error.to_string());
            }
            // Missing files have a badge already.
            AudioEvent::Warning(AudioWarning::MissingFile { .. }) => {}
            AudioEvent::Warning(AudioWarning::MissingStream { media, .. }) => {
                self.media_problem(media, "its sound track is missing");
            }
            AudioEvent::Warning(AudioWarning::Unreadable { media, message, .. }) => {
                self.media_problem(media, &message);
            }
        }
    }

    fn engine_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Frame { .. } => {}
            EngineEvent::Position(time) => {
                if !self.drag_preview && self.project.is_some() {
                    self.set_playhead(time.max(Time::ZERO));
                }
            }
            EngineEvent::Ended => self.set_playing(false),
            EngineEvent::MediaProblem(problem) => {
                self.media_problem(problem.media, &problem.message);
            }
        }
    }

    fn media_problem(&mut self, media: MediaId, message: &str) {
        // Everything else is shown by the badge, or is about to be.
        if self.media_status(media) == Some(MediaStatus::Ready) {
            let name = self.media_name(media);
            self.notify(
                Some(NoticeKey::Media(media)),
                NoticeArea::Timeline,
                NoticeLevel::Warning,
                format!("{name} can't be played properly: {message}"),
            );
        }
    }

    // Jobs ------------------------------------------------------------------------------------------------

    fn handle_job(&mut self, id: JobId, kind: JobEventKind) {
        if self.ffmpeg_job == Some(id) {
            let available = match kind {
                JobEventKind::Done(JobResult::Ffmpeg(_)) => Some(true),
                JobEventKind::Failed(_) => Some(false),
                _ => return,
            };
            self.ffmpeg_job = None;
            self.ffmpeg_available = available;
            self.touch(UiUpdate::Tools);
        } else if self.transfers.contains_key(&id) {
            self.transfer_event(id, kind);
            self.finish_closing_if_idle();
        } else if self.exports.iter().any(|export| export.id == id) {
            self.export_event(id, kind);
        } else {
            self.import_event(id, kind);
            self.finish_closing_if_idle();
        }
    }

    fn export_event(&mut self, id: JobId, kind: JobEventKind) {
        let Some(export) = self.exports.iter_mut().find(|export| export.id == id) else {
            return;
        };
        match kind {
            JobEventKind::Progress(progress) => {
                export.progress = progress;
                export.state = ExportState::Running;
            }
            JobEventKind::Status(status) => {
                export.status = Some(status);
                export.state = ExportState::Running;
            }
            JobEventKind::Done(JobResult::Heavy(output)) => {
                export.progress = 1.0;
                export.state = ExportState::Done(output);
            }
            JobEventKind::Done(_) => export.state = ExportState::Cancelled,
            JobEventKind::Failed(reason) => export.state = ExportState::Failed(reason),
        }
        // The export page may be closed, so the end is also said above the timeline.
        let notice = match &export.state {
            ExportState::Done(output) => {
                let name = output.file.as_deref().and_then(Path::file_name);
                let name = name.map_or(export.project_name.clone().into(), |n| n.to_string_lossy());
                Some((NoticeLevel::Info, format!("Exported {name}")))
            }
            ExportState::Failed(reason) => {
                Some((NoticeLevel::Error, format!("Export failed: {reason}")))
            }
            _ => None,
        };
        if let Some((level, text)) = notice {
            self.notify(None, NoticeArea::Timeline, level, text);
        }
        self.forget_quit_question();
        self.touch(UiUpdate::Exports);
    }
}
