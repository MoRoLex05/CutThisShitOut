//! Reading files for an import, and adding them to the project as one undo step.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cts_core::edit::Command;
use cts_core::file::{ProjectFolder, plan_media_name};
use cts_core::id::{ClipId, MediaId, RandomIds};
use cts_core::model::{Clip, MediaSource, Project, RelPath};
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
        let plan = plan(batch, &content, &project.folder, self.taken_paths());
        self.apply(plan);
    }

    /// Does what [`plan`] worked out: the undo step, the state of the media files and the notice.
    fn apply(&mut self, plan: ImportPlan) {
        let ImportPlan {
            files,
            step,
            placed,
            mut problems,
        } = plan;
        let mut waiting: Vec<MediaId> = Vec::new();
        if let Some(project) = &mut self.project {
            for file in &files {
                if let Role::New(media) = &file.role {
                    project.media.add_pending(media, file.source.clone());
                    waiting.push(media.id);
                }
            }
        }
        if let Some(step) = step
            && let Err(reason) = self.execute(step)
        {
            problems.push(reason);
            if let Some(project) = &mut self.project {
                for media in waiting.drain(..) {
                    project.media.forget(media);
                }
            }
        }
        let mut known_already = Vec::new();
        let mut unneeded = Vec::new();
        for file in files {
            match file.role {
                Role::New(_) => {}
                Role::Known { name, index } => {
                    known_already.push(name);
                    unneeded.extend(index);
                    if let Some(project) = &mut self.project
                        && project.media.found_again(file.media, file.source)
                    {
                        waiting.push(file.media);
                    }
                }
                Role::Twin { index } => unneeded.extend(index),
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

/// What adding one finished batch will do. Made by [`plan`].
struct ImportPlan {
    /// The files that were read and can be used, in the order they were imported.
    files: Vec<PlannedFile>,
    /// The one undo step. `None` if the project doesn't change.
    step: Option<Command>,
    /// The step puts something on the timeline.
    placed: bool,
    /// What can't be imported, and why.
    problems: Vec<String>,
}

/// One file of a batch.
struct PlannedFile {
    /// The media item that stands for this file.
    media: MediaId,
    /// The file that was read.
    source: PathBuf,
    role: Role,
}

enum Role {
    /// Becomes a new media item.
    New(Box<MediaSource>),
    /// The project has this file already, under `name`.
    Known {
        name: String,
        /// The frame index made while reading, which nobody needs.
        index: Option<PathBuf>,
    },
    /// The same file as an earlier one of the batch.
    Twin { index: Option<PathBuf> },
}

/// Works out what adding `batch` to the project `content` will do. Changes nothing; `folder` is only looked at,
/// to find free names. `taken`: names that are spoken for although their files may not exist yet.
fn plan(
    batch: ImportBatch,
    content: &Project,
    folder: &ProjectFolder,
    taken: BTreeSet<RelPath>,
) -> ImportPlan {
    let mut problems = Vec::new();
    let mut files = sort_out(batch.items, content, folder, taken, &mut problems);

    // Tried out on a copy first, to know where each clip ends and to leave out what can't be used.
    let mut scratch = content.clone();
    let mut commands = Vec::new();
    let mut new_names = Vec::new();
    files.retain(|file| {
        let Role::New(media) = &file.role else {
            return true;
        };
        let command = Command::AddMedia {
            media: MediaSource::clone(media),
        };
        match command.apply(&mut scratch, &mut RandomIds) {
            Ok(_) => commands.push(command),
            Err(err) => problems.push(err.to_string()),
        }
        let added = scratch.media.contains_key(&media.id);
        if added {
            new_names.push(media.name.clone());
        }
        added
    });
    let mut placed = false;
    if let Some(mut at) = batch.place_at {
        for media in files.iter().map(|file| file.media) {
            // A twin of a file that was refused just now.
            if !scratch.media.contains_key(&media) {
                continue;
            }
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

    let label = match new_names.as_slice() {
        [] => "Add to timeline".to_owned(),
        [name] => format!("Import {name}"),
        many => format!("Import {} files", many.len()),
    };
    let step = (!commands.is_empty()).then_some(Command::Group { label, commands });
    ImportPlan {
        files,
        step,
        placed,
        problems,
    }
}

/// Which of the read files are new and which are there already, and where the new ones will be in `media/`.
/// What can't be used goes to `problems`.
fn sort_out(
    items: Vec<ImportItem>,
    content: &Project,
    folder: &ProjectFolder,
    mut taken: BTreeSet<RelPath>,
    problems: &mut Vec<String>,
) -> Vec<PlannedFile> {
    let mut files: Vec<PlannedFile> = Vec::new();
    for item in items {
        let imported = match item.result {
            Reading::Done(imported) => *imported,
            Reading::Failed(reason) => {
                problems.push(format!("{}: {reason}", item.name));
                continue;
            }
            Reading::Running | Reading::Cancelled => continue,
        };
        // The same file again: use what is there.
        let fingerprint = &imported.fingerprint;
        let known = content
            .media
            .values()
            .find(|media| media.fingerprint == *fingerprint);
        let twin = || {
            files.iter().find_map(|file| match &file.role {
                Role::New(media) if media.fingerprint == *fingerprint => Some(media.id),
                _ => None,
            })
        };
        let (media, role) = if let Some(known) = known {
            let role = Role::Known {
                name: known.name.clone(),
                index: imported.index,
            };
            (known.id, role)
        } else if let Some(twin) = twin() {
            let index = imported.index;
            (twin, Role::Twin { index })
        } else {
            let path = match plan_media_name(folder, &taken, &imported.source) {
                Ok(path) => path,
                Err(err) => {
                    problems.push(format!("{}: {err}", item.name));
                    continue;
                }
            };
            taken.insert(path.clone());
            let media = MediaSource {
                id: item.media,
                name: item.name,
                path,
                imported_from: imported.source.to_str().map(str::to_owned),
                fingerprint: imported.fingerprint,
                kind: imported.kind,
                probe: imported.probe,
            };
            (item.media, Role::New(Box::new(media)))
        };
        files.push(PlannedFile {
            media,
            source: imported.source,
            role,
        });
    }
    files
}

/// The latest end of these clips.
fn end_of(project: &Project, clips: &[ClipId]) -> Option<Time> {
    let sequence = project.sequence()?;
    clips
        .iter()
        .filter_map(|id| sequence.clips.get(id))
        .map(Clip::end)
        .max()
}

#[cfg(test)]
mod tests {
    use cts_core::model::{AudioInfo, Fingerprint, MediaKind, Probe, QuickHash};
    use cts_engine::jobs::JobRunner;

    use super::super::testing::TestDir;
    use super::*;

    fn secs(seconds: i64) -> Time {
        Time::from_seconds(seconds).unwrap()
    }

    fn id(number: u64) -> MediaId {
        MediaId::from_u64(number)
    }

    /// A read sound file of two seconds. Files with the same `content` are the same file.
    fn read(number: u64, path: &str, content: u8) -> ImportItem {
        let imported = Imported {
            source: PathBuf::from(path),
            kind: MediaKind::Audio,
            probe: Probe {
                duration: Some(secs(2)),
                video: None,
                audio: vec![AudioInfo {
                    sample_rate: 48_000,
                    channels: 1,
                }],
            },
            fingerprint: Fingerprint {
                size: u64::from(content),
                quick_hash: QuickHash::from_bytes([content; 32]),
            },
            index: Some(PathBuf::from(format!("/cache/{number}.idx"))),
        };
        ImportItem {
            name: file_name(Path::new(path)),
            // Only a runner makes job ids. A finished file's id is not looked at.
            job: JobRunner::new().unwrap().0.submit(Job::CheckFfmpeg),
            progress: 1.0,
            media: id(number),
            result: Reading::Done(Box::new(imported)),
        }
    }

    fn failed(name: &str, result: Reading) -> ImportItem {
        ImportItem {
            result,
            ..read(99, name, 99)
        }
    }

    fn project_folder() -> (TestDir, ProjectFolder) {
        let dir = TestDir::new();
        let folder = ProjectFolder::create(dir.path(), "test").unwrap();
        (dir, folder)
    }

    fn plan_for(
        content: &Project,
        folder: &ProjectFolder,
        place_at: Option<Time>,
        items: Vec<ImportItem>,
    ) -> ImportPlan {
        plan(
            ImportBatch { place_at, items },
            content,
            folder,
            content.media.values().map(|m| m.path.clone()).collect(),
        )
    }

    /// The label and the commands of the undo step.
    fn step(plan: &ImportPlan) -> (&str, &[Command]) {
        match &plan.step {
            Some(Command::Group { label, commands }) => (label, commands),
            other => panic!("not a group: {other:?}"),
        }
    }

    fn new_paths(plan: &ImportPlan) -> Vec<(MediaId, &str)> {
        plan.files
            .iter()
            .filter_map(|file| match &file.role {
                Role::New(media) => Some((media.id, media.path.as_str())),
                _ => None,
            })
            .collect()
    }

    /// The project with what the plan's step does to it.
    fn after(content: &Project, plan: &ImportPlan) -> Project {
        let mut project = content.clone();
        let step = plan.step.as_ref().unwrap();
        step.apply(&mut project, &mut RandomIds).unwrap();
        project
    }

    #[test]
    fn files_with_the_same_name_get_different_names_and_one_step() {
        let (_dir, folder) = project_folder();
        let content = Project::new("test");
        let items = vec![read(1, "/a/x.wav", 1), read(2, "/b/x.wav", 2)];
        let plan = plan_for(&content, &folder, None, items);
        assert_eq!(
            new_paths(&plan),
            [(id(1), "media/x.wav"), (id(2), "media/x (2).wav")]
        );
        let (label, commands) = step(&plan);
        assert_eq!((label, commands.len()), ("Import 2 files", 2));
        assert!(plan.problems.is_empty() && !plan.placed);
        // Only worked out: nothing was written.
        assert!(content.media.is_empty());
        assert!(!folder.path().join("media/x.wav").exists());
    }

    #[test]
    fn the_same_file_is_used_again_and_placed_one_after_the_other() {
        let (_dir, folder) = project_folder();
        let empty = Project::new("test");
        let first = plan_for(&empty, &folder, None, vec![read(1, "/a/old.wav", 1)]);
        let content = after(&empty, &first);

        let items = vec![
            read(2, "/a/old copy.wav", 1),
            read(3, "/a/new.wav", 3),
            read(4, "/a/new copy.wav", 3),
        ];
        let plan = plan_for(&content, &folder, Some(secs(1)), items);
        assert_eq!(new_paths(&plan), [(id(3), "media/new.wav")]);
        let [known, _, twin] = plan.files.as_slice() else {
            panic!("three files");
        };
        assert_eq!((known.media, twin.media), (id(1), id(3)));
        assert_eq!(known.source, Path::new("/a/old copy.wav"));
        assert!(matches!(&known.role,
            Role::Known { name, index: Some(index) }
                if name == "old.wav" && index == Path::new("/cache/2.idx")));
        assert!(matches!(&twin.role,
            Role::Twin { index: Some(index) } if index == Path::new("/cache/4.idx")));

        let (label, commands) = step(&plan);
        assert_eq!(label, "Import new.wav");
        let add = |media, at| Command::AddToTimeline {
            media,
            at: secs(at),
        };
        assert_eq!(commands[1..], [add(id(1), 1), add(id(3), 3), add(id(3), 5)]);
        assert!(plan.placed && plan.problems.is_empty());
    }

    #[test]
    fn a_known_file_alone_changes_nothing_unless_it_is_placed() {
        let (_dir, folder) = project_folder();
        let empty = Project::new("test");
        let first = plan_for(&empty, &folder, None, vec![read(1, "/a/old.wav", 1)]);
        let content = after(&empty, &first);

        let again = |place_at| plan_for(&content, &folder, place_at, vec![read(2, "/a/b.wav", 1)]);
        assert!(again(None).step.is_none());
        let placed = again(Some(Time::ZERO));
        assert_eq!(step(&placed).0, "Add to timeline");
        assert!(placed.placed);
    }

    #[test]
    fn what_cannot_be_used_is_left_out_and_said_in_order() {
        let (_dir, folder) = project_folder();
        let content = Project::new("test");
        let mut silent = read(1, "/a/silent.wav", 1);
        let mut broken = read(2, "/a/broken.wav", 2);
        for (item, duration) in [(&mut silent, secs(2)), (&mut broken, secs(-1))] {
            let Reading::Done(imported) = &mut item.result else {
                unreachable!()
            };
            imported.probe.duration = Some(duration);
            imported.probe.audio.clear();
        }
        let items = vec![
            silent,
            broken,
            read(3, "/a/broken twin.wav", 2),
            failed(
                "/a/text.txt",
                Reading::Failed("not a media file".to_owned()),
            ),
            failed("/a/stopped.wav", Reading::Cancelled),
        ];
        let plan = plan_for(&content, &folder, Some(Time::ZERO), items);
        assert_eq!(
            plan.problems,
            [
                "text.txt: not a media file",
                "broken.wav has unusable stream information",
                "silent.wav has no picture and no sound",
            ]
        );
        assert_eq!(new_paths(&plan), [(id(1), "media/silent.wav")]);
        assert_eq!(step(&plan).1.len(), 1);
        assert!(!plan.placed);
    }
}
