//! Export jobs and their events, and the check for ffmpeg that exporting depends on.

use std::path::Path;

use cts_engine::export::{ExportRequest, Preset, export_job};
use cts_engine::jobs::{Job, JobEventKind, JobId, JobResult};

use super::action::{NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::state::{AppState, ExportEntry, ExportState};

impl AppState {
    // Export ----------------------------------------------------------------------------------------------

    pub(super) fn export(&mut self, preset: Preset, fit_mb: Option<u32>) {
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

    pub(super) fn export_event(&mut self, id: JobId, kind: JobEventKind) {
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
