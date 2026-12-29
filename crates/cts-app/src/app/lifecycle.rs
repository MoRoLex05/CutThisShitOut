//! The life of a project: new, open, close and quit, the saver's events, and changes made outside the app
//! (reload or "keep mine").

use std::sync::Arc;
use std::time::SystemTime;

use cts_core::autosave::{AutosaveAction, CloseError, CloseReport, Saver, SaverEvent};
use cts_core::editor::{CHANGED_OUTSIDE, Editor};
use cts_core::file::{Backup, FileStamp, LoadError, LoadReport, ProjectFolder, load};
use cts_core::id::RandomIds;
use cts_core::model::Project;
use cts_core::time::Time;
use cts_engine::playback::EngineCmd;
use gtk::glib;

use super::action::{NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::events::{AppEvent, FolderResult, Opened};
use super::imports::ImportBatch;
use super::media_status::MediaTable;
use super::state::{AppState, OpenProject, Phase, Then, drop_later};

impl AppState {
    // Quitting --------------------------------------------------------------------------------------------

    /// An export would be cancelled, or nobody would be left to tell that the project file was not
    /// overwritten and where our version is.
    pub(super) fn must_ask_before_quitting(&self) -> bool {
        self.exports.iter().any(|export| !export.is_finished())
            || (self.is_open() && self.external_change.is_some())
    }

    /// Call when a reason for the question may be gone: a later one must not bring up an old question.
    pub(super) fn forget_quit_question(&mut self) {
        if self.quit_blocked && !self.must_ask_before_quitting() {
            self.quit_blocked = false;
            self.touch(UiUpdate::Exports);
        }
    }

    pub(super) fn quit_now(&mut self) {
        self.quit_blocked = false;
        self.touch(UiUpdate::Exports);
        if self.opening {
            self.quit();
        } else {
            self.close_then(Then::Quit);
        }
    }

    // Opening and closing ---------------------------------------------------------------------------------

    /// Closes the project if one is open, then goes on with `then`.
    pub(super) fn close_then(&mut self, then: Then) {
        match self.phase() {
            Phase::NoProject => self.go_on(then),
            // One at a time; the user sees that something is opening.
            Phase::Opening => {}
            Phase::Closing => {
                if self.then != Then::Quit {
                    self.then = then;
                }
            }
            Phase::Open => {
                self.stop_at_current();
                self.send(EngineCmd::Pause);
                self.then = then;
                self.close_error = None;
                if let Some(project) = &mut self.project
                    && let Some(saver) = project.saver.take()
                {
                    let no = project.no;
                    self.spawn(move || AppEvent::Closed {
                        no,
                        result: Box::new(saver.close()),
                    });
                }
                self.touch(UiUpdate::Phase);
            }
        }
    }

    pub(super) fn close_anyway(&mut self) {
        if self.project.as_ref().is_some_and(|p| !p.saved) {
            self.report_dropped_imports();
        }
        if let Some(project) = &mut self.project {
            if let Some(saver) = project.saver.take() {
                drop_later(saver);
            }
            self.cancel_project_jobs();
            self.finish_closing();
        }
    }

    pub(super) fn cancel_project_jobs(&mut self) {
        if let Some(jobs) = &self.jobs {
            let reading = self.imports.iter().flat_map(ImportBatch::running);
            for id in self.transfers.keys().copied().chain(reading) {
                jobs.cancel(id);
            }
        }
    }

    /// Lets go of the project once it is saved and nothing works in its folder any more.
    pub(super) fn finish_closing_if_idle(&mut self) {
        let idle = self.transfers.is_empty()
            && self.imports.is_empty()
            && (self.project.as_ref()).is_some_and(|p| p.saved && p.folder_users == 0);
        if idle {
            self.finish_closing();
        }
    }

    fn finish_closing(&mut self) {
        // After "close anyway" nobody has waited for the pictures, and nobody will.
        drop(self.forget_pictures());
        self.project = None; // Releases the lock.
        self.transfers.clear();
        self.imports.clear();
        self.selection.clear();
        self.external_change = None;
        self.forget_quit_question();
        self.close_error = None;
        self.playhead = Time::ZERO;
        self.clear_notices(|key| {
            matches!(
                key,
                NoticeKey::Edit | NoticeKey::Save(_) | NoticeKey::Media(_) | NoticeKey::Transfer
            )
        });
        self.set_playing(false);
        self.drag_preview = false;
        self.push_timeline();
        self.send(EngineCmd::Seek(Time::ZERO));
        self.touch_project();
        let then = std::mem::replace(&mut self.then, Then::Nothing);
        self.go_on(then);
    }

    /// Everything that shows something of the project.
    pub(super) fn touch_project(&mut self) {
        for update in [
            UiUpdate::Phase,
            UiUpdate::Project,
            UiUpdate::Selection,
            UiUpdate::Playhead,
            UiUpdate::MediaStatus,
            UiUpdate::Imports,
            UiUpdate::ExternalChange,
            UiUpdate::Settings,
        ] {
            self.touch(update);
        }
    }

    fn go_on(&mut self, then: Then) {
        match then {
            Then::Nothing => {}
            Then::New => {
                let parent = self.config.projects_dir.clone();
                let name = glib::DateTime::now_local()
                    .and_then(|now| now.format("Untitled %Y-%m-%d %H-%M"))
                    .map_or_else(|_| "Untitled".to_owned(), Into::into);
                self.open_with("Can't create a project".to_owned(), move || {
                    ProjectFolder::create(&parent, &name)
                });
            }
            Then::Open(path) => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                let failure = format!("Can't open {}", name.to_string_lossy());
                self.open_with(failure, move || ProjectFolder::open(&path));
            }
            Then::Quit => self.quit(),
        }
    }

    fn quit(&mut self) {
        self.quit = true;
        self.touch(UiUpdate::Quit);
    }

    fn open_with(
        &mut self,
        failure: String,
        open: impl FnOnce() -> Result<ProjectFolder, cts_core::file::FolderError> + Send + 'static,
    ) {
        self.opening = true;
        self.clear_notices(|key| matches!(key, NoticeKey::Project | NoticeKey::Outside));
        self.touch(UiUpdate::Phase);
        self.spawn(move || {
            let opened = open().map_err(|err| err.to_string()).and_then(|folder| {
                let (project, report) = load(&folder).map_err(|err| err.to_string())?;
                let session = folder.read_session();
                Ok(Box::new(Opened {
                    folder,
                    project,
                    report,
                    session,
                }))
            });
            AppEvent::Opened { failure, opened }
        });
    }

    pub(super) fn opened(&mut self, failure: &str, opened: Result<Box<Opened>, String>) {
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

    pub(super) fn closed(&mut self, no: u64, result: Result<CloseReport, CloseError>) {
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
                // Counted like the other users of the folder, so that the lock outlives the last write.
                let wait = self.forget_pictures();
                self.spawn_in_folder(move |_| {
                    wait();
                    FolderResult::Nothing
                });
            }
            Err(CloseError { saver, error }) => {
                project.saver = Some(saver);
                self.close_error = Some(error.to_string());
                self.touch(UiUpdate::Phase);
                self.add_finished_imports();
            }
        }
    }

    pub(super) fn saver_event(&mut self, event: SaverEvent) {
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

    // Changes from outside --------------------------------------------------------------------------------

    /// `false` if there is nothing to decide, or the last answer is still being carried out.
    pub(super) fn start_deciding(&mut self) -> bool {
        let can = self.is_open() && self.external_change.is_some();
        match &mut self.project {
            Some(project) if can && !project.deciding => {
                project.deciding = true;
                true
            }
            _ => false,
        }
    }

    pub(super) fn keep_mine(&mut self) {
        if self.start_deciding() {
            self.back_up_outside_version();
        }
    }

    /// First step of "keep mine": the version that will be overwritten is kept as a backup.
    fn back_up_outside_version(&mut self) {
        self.spawn_in_folder(move |folder| {
            FolderResult::OutsideSaved(match folder.read_project() {
                Ok((bytes, stamp)) => folder
                    .write_backup(&bytes, SystemTime::now())
                    .map(|backup| Some((stamp, backup))),
                // Deleted: nothing to keep.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err),
            })
        });
    }

    fn outside_notice(&mut self, level: NoticeLevel, text: String) {
        self.notify(Some(NoticeKey::Outside), NoticeArea::Timeline, level, text);
    }

    pub(super) fn reloaded(&mut self, loaded: Result<Box<(Project, LoadReport)>, LoadError>) {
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

    pub(super) fn outside_saved(&mut self, result: std::io::Result<Option<(FileStamp, Backup)>>) {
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
}
