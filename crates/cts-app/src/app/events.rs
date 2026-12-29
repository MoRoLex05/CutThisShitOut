//! What comes back from the background: jobs, the saver, the engine, the sound device and worker threads.
//!
//! Events of a project or engine that is gone carry its number and are dropped.

use cts_core::autosave::{CloseError, CloseReport, SaverEvent};
use cts_core::file::{
    Backup, FileStamp, ImportError, LoadError, LoadReport, ProjectFolder, SessionState,
};
use cts_core::id::MediaId;
use cts_core::model::Project;
use cts_engine::audio::AudioEvent;
use cts_engine::clock::MasterClock;
use cts_engine::jobs::{JobEvent, JobEventKind, JobId, JobResult};
use cts_engine::playback::EngineEvent;

use super::action::UiUpdate;
use super::media_status::Checked;
use super::state::AppState;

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
}
