//! [`dispatch`]: the only way the UI changes anything. Pure logic: no widgets, and nothing here waits for the
//! disk, a device or another thread.

use std::time::SystemTime;

use cts_core::edit::Command;
use cts_core::file::{ProjectFolder, load};
use cts_core::id::ClipId;
use cts_core::time::Time;
use cts_engine::clock::MasterClock;
use cts_engine::export::{ExportRequest, Preset, export_job};
use cts_engine::jobs::Job;
use cts_engine::playback::{self, EngineCmd};
use cts_engine::timeline::Timeline;
use gtk::glib;

use super::action::{AppAction, DragPreview, NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::events::{AppEvent, FolderResult, Opened};
use super::imports::ImportBatch;
use super::state::{AppState, ExportEntry, ExportState, Phase, Then, drop_later};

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

    /// An export would be cancelled, or nobody would be left to tell that the project file was not
    /// overwritten and where our version is.
    fn must_ask_before_quitting(&self) -> bool {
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

    fn quit_now(&mut self) {
        self.quit_blocked = false;
        self.touch(UiUpdate::Exports);
        if self.opening {
            self.quit();
        } else {
            self.close_then(Then::Quit);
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

    // Playback --------------------------------------------------------------------------------------------

    pub(super) fn send(&mut self, command: EngineCmd) {
        if let Some(engine) = &self.engine {
            self.engine_generation = engine.send(command);
        }
    }

    /// Gives the engine the current project, or an empty one.
    pub(super) fn push_timeline(&mut self) {
        let timeline = self.timeline().unwrap_or_else(|| Timeline {
            project: std::sync::Arc::new(cts_core::model::Project::new("")),
            revision: 0,
            media_paths: std::sync::Arc::default(),
            cache_dir: None,
        });
        self.send(EngineCmd::SetTimeline(timeline));
    }

    pub(super) fn set_playing(&mut self, playing: bool) {
        if self.playing != playing {
            self.playing = playing;
            self.touch(UiUpdate::Playback);
        }
    }

    pub(super) fn set_playhead(&mut self, time: Time) {
        if self.playhead == time {
            return;
        }
        self.playhead = time;
        self.touch(UiUpdate::Playhead);
        if let Some(project) = &mut self.project {
            project.session.playhead = time;
            self.save_session();
        }
    }

    fn play(&mut self) {
        let end = self.end();
        if !self.is_open() || self.engine.is_none() || self.playing || end <= Time::ZERO {
            return;
        }
        if self.playhead >= end {
            self.seek(Time::ZERO, EngineCmd::Seek);
        } else if self.drag_preview {
            self.seek(self.playhead, EngineCmd::Seek);
        }
        self.send(EngineCmd::Play);
        self.set_playing(true);
    }

    fn pause(&mut self) {
        if self.playing {
            self.stop_at_current();
            self.send(EngineCmd::Pause);
        }
    }

    /// Stops our side of playback. The engine reports the exact position soon after.
    pub(super) fn stop_at_current(&mut self) {
        let position = self.position();
        self.set_playing(false);
        self.set_playhead(position);
    }

    fn seek(&mut self, time: Time, command: fn(Time) -> EngineCmd) {
        if !self.is_open() {
            return;
        }
        let time = time.clamp(Time::ZERO, self.end());
        if std::mem::take(&mut self.drag_preview) {
            self.push_timeline(); // The engine still has the drag's scratch project.
        }
        self.set_playhead(time);
        self.send(command(time));
        if self.playing {
            // The engine may just have stopped at the end; that news is dropped as older than this seek.
            self.send(EngineCmd::Play);
        }
    }

    fn drag_preview(&mut self, preview: Option<DragPreview>) {
        match (preview, self.timeline()) {
            (Some(preview), Some(timeline)) if self.is_open() => {
                self.stop_at_current();
                self.drag_preview = true;
                self.send(EngineCmd::SetTimeline(Timeline {
                    project: preview.project,
                    ..timeline
                }));
                self.send(EngineCmd::Scrub(preview.at.max(Time::ZERO)));
            }
            (None, _) if self.drag_preview => {
                self.drag_preview = false;
                self.push_timeline();
                self.send(EngineCmd::Scrub(self.playhead));
            }
            _ => {}
        }
    }

    /// Opens the sound device in the background. The engine starts, or is replaced, when that is done.
    pub(super) fn open_clock(&mut self) {
        self.engine_count += 1;
        let no = self.engine_count;
        let open = self.config.clock.clone();
        let events = self.events.clone();
        self.spawn(move || {
            let clock = open(Box::new(move |event| {
                let _ = events.try_send(AppEvent::Audio { no, event });
            }));
            AppEvent::Clock { no, clock }
        });
    }

    pub(super) fn start_engine(&mut self, no: u64, clock: Box<dyn MasterClock>) {
        self.stop_at_current();
        match playback::spawn(clock, self.config.engine) {
            Ok((engine, events)) => {
                if let Some(old) = self.engine.replace(engine) {
                    drop_later(old);
                }
                self.engine_no = no;
                self.engine_events = Some((no, events));
                self.drag_preview = false;
                if let Some((width, height)) = self.preview_size {
                    self.send(EngineCmd::SetPreviewSize(width, height));
                }
                self.push_timeline();
                self.send(EngineCmd::Seek(self.playhead));
                self.touch(UiUpdate::Engine);
            }
            Err(err) => self.notify(
                Some(NoticeKey::Audio),
                NoticeArea::Timeline,
                NoticeLevel::Error,
                format!("The preview can't be started: {err}"),
            ),
        }
    }

    // Export ----------------------------------------------------------------------------------------------

    fn export(&mut self, preset: Preset, fit_mb: Option<u32>) {
        if !self.is_open() {
            return;
        }
        let Some(timeline) = self.timeline() else {
            return;
        };
        if let Some(project) = &mut self.project
            && project.session.fit_mb != fit_mb
        {
            project.session.fit_mb = fit_mb;
            self.save_session();
            self.touch(UiUpdate::Settings);
        }
        self.clear_notices(|key| *key == NoticeKey::Export);
        let refuse = |state: &mut AppState, text: String| {
            state.notify(
                Some(NoticeKey::Export),
                NoticeArea::Timeline,
                NoticeLevel::Warning,
                text,
            );
        };
        if self.ffmpeg_available == Some(false) {
            refuse(self, "Exporting needs the ffmpeg program".to_owned());
            return;
        }
        let project_name = timeline.project.name.clone();
        let request = ExportRequest {
            timeline,
            project_name: project_name.clone(),
            preset,
            fit_mb,
            out_dir: self.config.out_dir.clone(),
        };
        match (export_job(request), &self.jobs) {
            (Ok(job), Some(jobs)) => {
                self.exports.push(ExportEntry {
                    id: jobs.submit(job),
                    project_name,
                    preset,
                    fit_mb,
                    progress: 0.0,
                    status: None,
                    state: ExportState::Waiting,
                });
                self.touch(UiUpdate::Exports);
            }
            (Err(refusal), _) => refuse(self, format!("Can't export: {refusal}")),
            (_, None) => {}
        }
    }

    pub(super) fn check_ffmpeg(&mut self) {
        self.ffmpeg_job = self.jobs.as_ref().map(|jobs| jobs.submit(Job::CheckFfmpeg));
    }

    // Opening and closing ---------------------------------------------------------------------------------

    /// Closes the project if one is open, then goes on with `then`.
    fn close_then(&mut self, then: Then) {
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

    fn close_anyway(&mut self) {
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

    // Changes from outside --------------------------------------------------------------------------------

    /// `false` if there is nothing to decide, or the last answer is still being carried out.
    fn start_deciding(&mut self) -> bool {
        let can = self.is_open() && self.external_change.is_some();
        match &mut self.project {
            Some(project) if can && !project.deciding => {
                project.deciding = true;
                true
            }
            _ => false,
        }
    }

    fn keep_mine(&mut self) {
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
}
