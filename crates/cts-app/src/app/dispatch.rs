//! [`dispatch`]: the only way the UI changes anything. Pure logic: no widgets, and nothing here waits for the
//! disk, a device or another thread.

use cts_core::edit::Command;
use cts_core::file::load;
use cts_core::id::ClipId;
use cts_engine::playback::EngineCmd;

use super::action::{AppAction, NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::events::FolderResult;
use super::state::{AppState, Then};

/// Does what the UI asks for and says what to redraw. Slow work goes on in the background and comes back
/// through [`handle_event`](super::events::handle_event).
pub fn dispatch(state: &mut AppState, action: AppAction) -> Vec<UiUpdate> {
    state.act(action);
    std::mem::take(&mut state.updates)
}

impl AppState {
    fn act(&mut self, action: AppAction) {
        match action {
            AppAction::Edit(command) => self.edit(command),
            AppAction::Undo => self.step_history(false),
            AppAction::Redo => self.step_history(true),
            AppAction::Select(clips) => self.select(clips),
            AppAction::SetSnapping(on) => {
                self.snapping = on;
                self.touch(UiUpdate::Settings);
            }

            AppAction::Play => self.play(),
            AppAction::Pause => self.pause(),
            AppAction::Seek(time) => self.seek(time, EngineCmd::Seek),
            AppAction::Scrub(time) => {
                self.set_playing(false);
                self.seek(time, EngineCmd::Scrub);
            }
            AppAction::Step(frames) => {
                if self.is_open() && self.engine.is_some() {
                    self.stop_at_current();
                    self.send(EngineCmd::Step(frames));
                }
            }
            AppAction::DragPreview(preview) => self.drag_preview(preview),
            AppAction::SetPreviewSize(width, height) => {
                self.preview_size = Some((width, height));
                self.send(EngineCmd::SetPreviewSize(width, height));
            }
            AppAction::RetryAudio => {
                self.clear_notices(|key| *key == NoticeKey::Audio);
                self.open_clock();
            }

            AppAction::WantPictures(wants) => self.want_pictures(&wants),
            AppAction::WantCards(paths) => self.want_cards(paths),

            AppAction::Import { paths, place_at } => self.import(paths, place_at),
            AppAction::ChooseImportMode { mode, remember } => {
                self.choose_import_mode(mode, remember);
            }
            AppAction::SetImportMode(mode) => {
                if let Some(project) = &mut self.project {
                    project.session.import_mode = mode;
                    self.save_session();
                    self.touch(UiUpdate::Settings);
                }
            }

            AppAction::Export { preset, fit_mb } => self.export(preset, fit_mb),
            AppAction::CancelJob(id) => {
                if let Some(jobs) = &self.jobs {
                    jobs.cancel(id);
                }
            }
            AppAction::ClearFinishedExports => {
                self.exports.retain(|export| !export.is_finished());
                self.touch(UiUpdate::Exports);
            }

            AppAction::NewProject => self.close_then(Then::New),
            AppAction::OpenProject(path) => {
                let path = std::path::absolute(&path).unwrap_or(path);
                let is_current = self.is_open()
                    && (self.project.as_ref()).is_some_and(|p| p.folder.path() == path);
                if !is_current {
                    self.close_then(Then::Open(path));
                }
            }
            AppAction::CloseProject => {
                // Trying again must still lead to what was asked for first, such as quitting.
                let then = match &self.close_error {
                    Some(_) => std::mem::replace(&mut self.then, Then::Nothing),
                    None => Then::Nothing,
                };
                self.close_then(then);
            }
            AppAction::CloseAnyway => self.close_anyway(),
            AppAction::StayOpen => {
                self.close_error = None;
                self.then = Then::Nothing;
                self.touch(UiUpdate::Phase);
            }
            AppAction::ReloadFromDisk => {
                if self.start_deciding() {
                    self.spawn_in_folder(|folder| {
                        FolderResult::Reloaded(load(folder).map(Box::new))
                    });
                }
            }
            AppAction::KeepMine => self.keep_mine(),
            AppAction::SetView { zoom, scroll } => {
                if let Some(project) = &mut self.project
                    && (project.session.zoom, project.session.scroll) != (Some(zoom), scroll)
                {
                    project.session.zoom = Some(zoom);
                    project.session.scroll = scroll;
                    self.save_session();
                }
            }
            AppAction::Quit => {
                if self.must_ask_before_quitting() {
                    self.quit_blocked = true;
                    self.touch(UiUpdate::Exports);
                } else {
                    self.quit_now();
                }
            }
            AppAction::QuitAnyway => {
                if let Some(jobs) = &self.jobs {
                    for export in self.exports.iter().filter(|e| !e.is_finished()) {
                        jobs.cancel(export.id);
                    }
                }
                self.quit_now();
            }
            AppAction::KeepWorking => {
                self.quit_blocked = false;
                self.touch(UiUpdate::Exports);
            }

            AppAction::CheckFfmpeg => self.check_ffmpeg(),
            AppAction::ShowNotice { area, level, text } => self.notify(None, area, level, text),
            AppAction::DismissNotice(id) => {
                self.notices.retain(|notice| notice.id != id);
                self.touch(UiUpdate::Notices);
            }
        }
    }

    // Editing ---------------------------------------------------------------------------------------------

    fn edit(&mut self, command: Command) {
        if !self.is_open() {
            return;
        }
        self.clear_notices(|key| *key == NoticeKey::Edit);
        if let Err(text) = self.execute(command) {
            self.notify(
                Some(NoticeKey::Edit),
                NoticeArea::Timeline,
                NoticeLevel::Warning,
                text,
            );
        }
    }

    /// Runs a command and tells everyone. The error is for the user.
    pub(super) fn execute(&mut self, command: Command) -> Result<(), String> {
        let Some(project) = &mut self.project else {
            return Ok(());
        };
        let outcome = project
            .editor
            .execute(command)
            .map_err(|err| err.to_string())?;
        self.project_changed();
        if !outcome.select.is_empty() {
            self.select(outcome.select);
        }
        if let Some(notice) = outcome.notice {
            self.notify(
                Some(NoticeKey::Edit),
                NoticeArea::Timeline,
                NoticeLevel::Info,
                notice.text,
            );
        }
        Ok(())
    }

    fn step_history(&mut self, forward: bool) {
        if !self.is_open() {
            return;
        }
        let Some(project) = &mut self.project else {
            return;
        };
        let result = if forward {
            project.editor.redo()
        } else {
            project.editor.undo()
        };
        match result {
            Ok(false) => {}
            Ok(true) => {
                self.clear_notices(|key| *key == NoticeKey::Edit);
                self.project_changed();
            }
            Err(err) => {
                eprintln!("undo/redo was refused, which is a bug: {err}");
                self.notify(
                    Some(NoticeKey::Edit),
                    NoticeArea::Timeline,
                    NoticeLevel::Error,
                    "This step can't be undone or redone because of an internal error. \
                     Nothing was changed.",
                );
            }
        }
    }

    /// Call after every change of the project: updates everything that follows from it.
    pub(super) fn project_changed(&mut self) {
        self.reconcile_media();
        self.push_timeline();
        if let Some(project) = &self.project
            && let Some(saver) = &project.saver
        {
            let (content, revision) = project.editor.snapshot();
            saver.changed(content, revision);
        }
        let selected = self.selection.iter().copied().collect();
        self.select(selected);
        self.touch(UiUpdate::Project);
    }

    pub(super) fn select(&mut self, clips: Vec<ClipId>) {
        let known = |id: &ClipId| {
            self.sequence()
                .is_some_and(|sequence| sequence.clips.contains_key(id))
        };
        let selection = clips.into_iter().filter(known).collect();
        if self.selection != selection {
            self.selection = selection;
            self.touch(UiUpdate::Selection);
        }
    }
}
