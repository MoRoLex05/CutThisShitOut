//! Reading files for an import, and adding them to the project as one undo step.

use std::path::{Path, PathBuf};

use cts_core::edit::Command;
use cts_core::file::plan_media_name;
use cts_core::id::{ClipId, MediaId, RandomIds};
use cts_core::model::{MediaSource, Project};
use cts_core::time::Time;
use cts_engine::jobs::{Imported, Job, JobEventKind, JobId, JobResult};

use super::action::{NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::events::FolderResult;
use super::state::AppState;

/// Files that were imported together. They are added to the project when all of them have been read.
pub struct ImportBatch {
    pub(super) place_at: Option<Time>,
    pub items: Vec<ImportItem>,
}

/// One file being read.
pub struct ImportItem {
    pub name: String,
    pub job: JobId,
    /// 0.0 to 1.0
    pub progress: f32,
    pub(super) media: MediaId,
    pub(super) result: Reading,
}

pub(super) enum Reading {
    Running,
    Done(Box<Imported>),
    Failed(String),
    Cancelled,
}

impl ImportBatch {
    pub(super) fn running(&self) -> impl Iterator<Item = JobId> + '_ {
        self.items
            .iter()
            .filter(|item| matches!(item.result, Reading::Running))
            .map(|item| item.job)
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl AppState {
    pub(super) fn import(&mut self, paths: Vec<PathBuf>, place_at: Option<Time>) {
        if !self.is_open() {
            let text = "Create or open a project first";
            self.import_notice(NoticeLevel::Info, text.to_owned());
            return;
        }
        let Some(cache_dir) = self.project.as_ref().map(|p| p.folder.cache_dir()) else {
            return;
        };
        let mut items = Vec::new();
        for path in paths {
            let path = std::path::absolute(&path).unwrap_or(path);
            let mut media = MediaId::generate(&mut RandomIds);
            while self.is_media_id_used(media) {
                media = MediaId::generate(&mut RandomIds);
            }
            let Some(jobs) = &self.jobs else {
                return;
            };
            items.push(ImportItem {
                name: file_name(&path),
                job: jobs.submit(Job::Import {
                    path,
                    media,
                    cache_dir: cache_dir.clone(),
                }),
                progress: 0.0,
                media,
                result: Reading::Running,
            });
        }
        if !items.is_empty() {
            self.imports.push(ImportBatch { place_at, items });
            self.touch(UiUpdate::Imports);
        }
    }

    fn import_notice(&mut self, level: NoticeLevel, text: String) {
        self.notify(Some(NoticeKey::Transfer), NoticeArea::Media, level, text);
    }

    /// Something happened to a file that is being read.
    pub(super) fn import_event(&mut self, job: JobId, kind: JobEventKind) {
        let found = self.imports.iter().enumerate().find_map(|(b, batch)| {
            let item = batch.items.iter().position(|item| item.job == job)?;
            Some((b, item))
        });
        let Some((batch, item)) = found else {
            return;
        };
        let item = &mut self.imports[batch].items[item];
        match kind {
            JobEventKind::Progress(progress) => item.progress = progress,
            JobEventKind::Status(_) => {}
            JobEventKind::Done(JobResult::Imported(imported)) => {
                item.result = Reading::Done(imported);
            }
            JobEventKind::Done(_) => item.result = Reading::Cancelled,
            JobEventKind::Failed(reason) => item.result = Reading::Failed(reason),
        }
        self.touch(UiUpdate::Imports);
        // While the project is being saved for closing, a finished batch waits: closing can still fail.
        self.add_finished_imports();
    }

    /// Says which files the project that is being closed won't get, because they are still being read.
    pub(super) fn report_dropped_imports(&mut self) {
        let items = self.imports.iter().flat_map(|batch| &batch.items);
        let dropped: Vec<&str> = items
            .filter(|item| matches!(item.result, Reading::Running | Reading::Done(_)))
            .map(|item| item.name.as_str())
            .collect();
        let what = match dropped.as_slice() {
            [] => return,
            [name] => format!("{name} was"),
            many => format!("{} files were", many.len()),
        };
        let text = format!("{what} not imported, because the project was closed first");
        // Without a key: closing takes back the notices about imports.
        self.notify(None, NoticeArea::Media, NoticeLevel::Info, text);
    }

    /// Adds the batches that have been read completely, or drops them if the project is closing for good.
    pub(super) fn add_finished_imports(&mut self) {
        let saved = self.project.as_ref().is_none_or(|p| p.saved);
        if !self.is_open() && !saved {
            return;
        }
        while let Some(index) = self
            .imports
            .iter()
            .position(|batch| batch.running().next().is_none())
        {
            let batch = self.imports.remove(index);
            self.touch(UiUpdate::Imports);
            if !saved {
                self.add_to_project(batch);
            }
        }
    }

    fn add_to_project(&mut self, batch: ImportBatch) {
        let Some(project) = &self.project else {
            return;
        };
        let content = project.editor.snapshot().0;
        let folder = project.folder.clone();
        let mut taken = self.taken_paths();

        let mut problems = Vec::new();
        let mut known_already = Vec::new();
        let mut found_again = Vec::new();
        let mut unneeded = Vec::new();
        let mut new: Vec<(MediaSource, PathBuf)> = Vec::new();
        let mut to_place = Vec::new();
        for item in batch.items {
            let imported = match item.result {
                Reading::Done(imported) => *imported,
                Reading::Failed(reason) => {
                    problems.push(format!("{}: {reason}", item.name));
                    continue;
                }
                Reading::Running | Reading::Cancelled => continue,
            };
            // The same file again: use what is there.
            let same = content
                .media
                .values()
                .chain(new.iter().map(|(media, _)| media))
                .find(|media| media.fingerprint == imported.fingerprint);
            if let Some(same) = same {
                to_place.push(same.id);
                if content.media.contains_key(&same.id) {
                    known_already.push(same.name.clone());
                    found_again.push((same.id, imported.source));
                }
                unneeded.extend(imported.index);
                continue;
            }
            let path = match plan_media_name(&folder, &taken, &imported.source) {
                Ok(path) => path,
                Err(err) => {
                    problems.push(format!("{}: {err}", item.name));
                    continue;
                }
            };
            taken.insert(path.clone());
            to_place.push(item.media);
            let media = MediaSource {
                id: item.media,
                name: item.name,
                path,
                imported_from: imported.source.to_str().map(str::to_owned),
                fingerprint: imported.fingerprint,
                kind: imported.kind,
                probe: imported.probe,
            };
            new.push((media, imported.source));
        }

        // Tried out on a copy first, to know where each clip ends and to leave out what can't be used.
        let mut scratch = Project::clone(&content);
        let mut commands = Vec::new();
        new.retain(|(media, _)| {
            let command = Command::AddMedia {
                media: media.clone(),
            };
            match command.apply(&mut scratch, &mut RandomIds) {
                Ok(_) => commands.push(command),
                Err(err) => problems.push(err.to_string()),
            }
            scratch.media.contains_key(&media.id)
        });
        to_place.retain(|id| scratch.media.contains_key(id));
        let mut placed = false;
        if let Some(mut at) = batch.place_at {
            for media in to_place {
                let command = Command::AddToTimeline { media, at };
                let mut next = scratch.clone();
                match command.apply(&mut next, &mut RandomIds) {
                    Ok(outcome) => {
                        at = end_of(&next, &outcome.select).unwrap_or(at);
                        scratch = next;
                        commands.push(command);
                        placed = true;
                    }
                    Err(err) => problems.push(err.to_string()),
                }
            }
        }

        let label = match new.as_slice() {
            [] => "Add to timeline".to_owned(),
            [(media, _)] => format!("Import {}", media.name),
            many => format!("Import {} files", many.len()),
        };
        let mut waiting: Vec<MediaId> = Vec::new();
        if let Some(project) = &mut self.project {
            for (media, source) in new {
                project.media.add_pending(&media, source);
                waiting.push(media.id);
            }
        }
        if !commands.is_empty()
            && let Err(reason) = self.execute(Command::Group { label, commands })
        {
            problems.push(reason);
            if let Some(project) = &mut self.project {
                for media in waiting.drain(..) {
                    project.media.forget(media);
                }
            }
        }
        if let Some(project) = &mut self.project {
            for (media, source) in found_again {
                if project.media.found_again(media, source) {
                    waiting.push(media);
                }
            }
        }
        self.start_imports(waiting);
        if !unneeded.is_empty() {
            self.spawn_in_folder(move |_| {
                for index in unneeded {
                    let _ = std::fs::remove_file(index);
                }
                FolderResult::Nothing
            });
        }

        if !problems.is_empty() {
            let text = format!("Not imported:\n{}", problems.join("\n"));
            self.import_notice(NoticeLevel::Warning, text);
        } else if !known_already.is_empty() && !placed {
            let text = format!("Already in the project: {}", known_already.join(", "));
            self.import_notice(NoticeLevel::Info, text);
        }
    }
}

/// The latest end of these clips.
fn end_of(project: &Project, clips: &[ClipId]) -> Option<Time> {
    let sequence = project.sequences.values().next()?;
    clips
        .iter()
        .filter_map(|id| sequence.clips.get(id))
        .filter_map(|clip| clip.start.checked_add(clip.duration).ok())
        .max()
}
