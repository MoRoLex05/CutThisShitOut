//! Where the project's media files are right now, and bringing them into `media/` (ADR 0004, ADR 0006
//! section 6). Nothing of this is saved or undoable; it is rebuilt from the disk when a project opens.
//!
//! ```text
//! import ─► Pending ──choice──► Copying / Linking ──done──► Ready
//!              ▲                     │ failed
//!              └────── Checking ◄────┘        Checking ─► Ready, Pending, Missing, Changed
//! ```
//!
//! While a file is on its way, the original is played. Undoing an import cancels its copy; redoing it checks the
//! disk and goes on from there.

use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;

use cts_core::file::{
    ImportError, ImportMode, MediaState, ProjectFolder, check_media, fingerprint, hard_link_into,
    same_filesystem,
};
use cts_core::id::MediaId;
use cts_core::model::{Fingerprint, MediaSource, Project, RelPath};
use cts_engine::jobs::{Job, JobEventKind, JobId, JobResult};

use super::action::{NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::events::FolderResult;
use super::state::AppState;

/// The state of one media item's file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaStatus {
    /// Not known yet; takes a moment after opening a project.
    Checking,
    /// In `media/` and complete.
    Ready,
    /// The original is used until the user has chosen copy or link.
    Pending,
    Linking,
    /// The original is used meanwhile. 0.0 to 1.0.
    Copying(f32),
    /// Can't be played and blocks the export.
    Missing,
    /// A different file is in its place. Treated like a missing one.
    Changed,
}

/// What the "copy or link?" bar shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingImports {
    /// Ids and names.
    pub files: Vec<(MediaId, String)>,
    /// At least one of the files can be linked. `false`: they are on another drive, so grey the button out.
    pub can_link: bool,
}

#[derive(Clone, Debug)]
struct Entry {
    path: RelPath,
    fingerprint: Fingerprint,
    status: MediaStatus,
    /// The original.
    source: Option<PathBuf>,
    /// What the user chose for this file.
    mode: Option<ImportMode>,
    can_link: Option<bool>,
    /// While checking: play the original, because the file in `media/` was not complete before.
    use_source: bool,
    /// The last try failed: ask again, even if the choice is remembered.
    failed: bool,
    job: Option<JobId>,
    /// The check whose result counts.
    check: u64,
}

impl Entry {
    fn new(media: &MediaSource, status: MediaStatus, source: Option<PathBuf>) -> Entry {
        Entry {
            path: media.path.clone(),
            fingerprint: media.fingerprint.clone(),
            status,
            source,
            mode: None,
            can_link: None,
            use_source: false,
            failed: false,
            job: None,
            check: 0,
        }
    }

    fn describes(&self, media: &MediaSource) -> bool {
        self.path == media.path && self.fingerprint == media.fingerprint
    }

    fn is_on_its_way(&self) -> bool {
        matches!(self.status, MediaStatus::Copying(_) | MediaStatus::Linking)
    }

    /// The file to play.
    fn file(&self, folder: &ProjectFolder) -> Option<PathBuf> {
        let in_project = match self.status {
            MediaStatus::Ready => true,
            MediaStatus::Checking => !self.use_source,
            MediaStatus::Pending | MediaStatus::Linking | MediaStatus::Copying(_) => false,
            MediaStatus::Missing | MediaStatus::Changed => return None,
        };
        if in_project {
            folder.resolve(&self.path).ok()
        } else {
            self.source.clone()
        }
    }
}

/// One entry per media item of the project.
#[derive(Default)]
pub(super) struct MediaTable {
    entries: HashMap<MediaId, Entry>,
    /// Items whose import was undone, for a redo.
    undone: HashMap<MediaId, Entry>,
    /// Undone items whose finished copy is being removed.
    cleaning: HashMap<MediaId, RelPath>,
    paths: Arc<HashMap<MediaId, PathBuf>>,
    checks: u64,
}

/// The result of checking one file.
#[derive(Clone, Debug)]
pub struct Checked {
    media: MediaId,
    check: u64,
    state: MediaState,
    can_link: bool,
}

impl MediaTable {
    pub(super) fn status(&self, media: MediaId) -> Option<MediaStatus> {
        self.entries.get(&media).map(|entry| entry.status)
    }

    pub(super) fn paths(&self) -> Arc<HashMap<MediaId, PathBuf>> {
        Arc::clone(&self.paths)
    }

    pub(super) fn pending(&self, project: &Project) -> Option<PendingImports> {
        let mut can_link = false;
        let mut files = Vec::new();
        for media in project.media.values() {
            if let Some(entry) = self.entries.get(&media.id)
                && entry.status == MediaStatus::Pending
            {
                files.push((media.id, media.name.clone()));
                can_link |= entry.can_link == Some(true);
            }
        }
        (!files.is_empty()).then_some(PendingImports { files, can_link })
    }

    /// A new import, before its media item is added to the project.
    pub(super) fn add_pending(&mut self, media: &MediaSource, source: PathBuf) {
        let entry = Entry::new(media, MediaStatus::Pending, Some(source));
        self.entries.insert(media.id, entry);
    }

    pub(super) fn forget(&mut self, media: MediaId) {
        self.entries.remove(&media);
    }

    /// The file of a missing item was imported again. `false` if the item isn't missing.
    pub(super) fn found_again(&mut self, media: MediaId, source: PathBuf) -> bool {
        match self.entries.get_mut(&media) {
            Some(entry) if entry.status == MediaStatus::Missing => {
                entry.status = MediaStatus::Pending;
                entry.source = Some(source);
                entry.can_link = None;
                true
            }
            _ => false,
        }
    }
}

impl AppState {
    fn entry(&mut self, media: MediaId) -> Option<&mut Entry> {
        self.project.as_mut()?.media.entries.get_mut(&media)
    }

    pub(super) fn media_name(&self, media: MediaId) -> String {
        self.content()
            .and_then(|project| project.media.get(&media))
            .map_or_else(|| "a file".to_owned(), |media| media.name.clone())
    }

    /// Call after every status change: tells the UI, and the engine if a file has to be read elsewhere.
    fn media_changed(&mut self) {
        self.touch(UiUpdate::MediaStatus);
        self.touch(UiUpdate::Imports);
        if self.refresh_paths() {
            self.push_timeline();
        }
    }

    fn refresh_paths(&mut self) -> bool {
        let Some(project) = &mut self.project else {
            return false;
        };
        let folder = &project.folder;
        let entries = project.media.entries.iter();
        let paths: HashMap<MediaId, PathBuf> = entries
            .filter_map(|(id, entry)| Some((*id, entry.file(folder)?)))
            .collect();
        let changed = *project.media.paths != paths;
        if changed {
            project.media.paths = Arc::new(paths);
        }
        changed
    }

    /// Brings the table in line with the project's media list, after an edit, undo, redo or reload. The caller
    /// sends the timeline to the engine.
    pub(super) fn reconcile_media(&mut self) {
        let Some(project) = &mut self.project else {
            return;
        };
        let list = &project.editor.project().media;
        let table = &mut project.media;

        let ids = table.entries.keys().copied();
        let gone: Vec<MediaId> = ids.filter(|id| !list.contains_key(id)).collect();
        for id in &gone {
            if let Some(entry) = table.entries.remove(id) {
                if let (Some(job), Some(jobs)) = (entry.job, &self.jobs) {
                    jobs.cancel(job);
                }
                table.undone.insert(*id, entry);
            }
        }

        let mut to_check = Vec::new();
        for (id, media) in list {
            if table.entries.get(id).is_some_and(|e| e.describes(media)) {
                continue;
            }
            let before = table.entries.remove(id).or_else(|| table.undone.remove(id));
            let mut entry = match before {
                Some(mut entry) if entry.describes(media) => {
                    entry.use_source = entry.status != MediaStatus::Ready;
                    // Its copy was cancelled. If that came too late, the job's result still counts.
                    entry.job = None;
                    entry
                }
                _ => Entry::new(media, MediaStatus::Checking, None),
            };
            entry.status = MediaStatus::Checking;
            if entry.source.is_none() {
                entry.source = media.imported_from.as_ref().map(PathBuf::from);
            }
            table.entries.insert(*id, entry);
            to_check.push(*id);
        }
        self.refresh_paths();
        if !gone.is_empty() || !to_check.is_empty() {
            self.touch(UiUpdate::MediaStatus);
            self.touch(UiUpdate::Imports);
        }
        self.check(to_check);
    }

    /// Looks at all files again that aren't being copied or linked.
    pub(super) fn check_all_media(&mut self) {
        let entries = self.project.iter().flat_map(|p| &p.media.entries);
        let ids = entries
            .filter(|(_, entry)| !entry.is_on_its_way())
            .map(|(id, _)| *id)
            .collect();
        self.check(ids);
    }

    /// Checks files in the background. The status stays as it is until the result is there.
    fn check(&mut self, ids: Vec<MediaId>) {
        let Some(project) = &mut self.project else {
            return;
        };
        project.media.checks += 1;
        let check = project.media.checks;
        // Only these files, in a project of their own.
        let mut subset = Project::new("");
        for id in ids {
            if project.media.cleaning.contains_key(&id) {
                continue; // Checked when the clean-up is done.
            }
            if let Some(entry) = project.media.entries.get_mut(&id)
                && let Some(media) = project.editor.project().media.get(&id)
            {
                entry.check = check;
                subset.media.insert(id, media.clone());
            }
        }
        if subset.media.is_empty() {
            return;
        }
        self.spawn_in_folder(move |folder| {
            let media_dir = folder.media_dir();
            let states = check_media(&subset, folder);
            let checked = states.into_iter().map(|(media, state)| {
                let source = subset.media[&media].imported_from.as_deref();
                Checked {
                    media,
                    check,
                    state,
                    can_link: state == MediaState::PendingImport
                        && source.is_some_and(|s| same_filesystem(s.as_ref(), &media_dir)),
                }
            });
            FolderResult::MediaChecked(checked.collect())
        });
    }

    pub(super) fn media_checked(&mut self, checked: Vec<Checked>) {
        let remembered = self.import_mode();
        let is_open = self.is_open();
        let mut start = Vec::new();
        for result in checked {
            let Some(entry) = self.entry(result.media) else {
                continue;
            };
            if entry.check != result.check || entry.is_on_its_way() {
                continue;
            }
            entry.status = match result.state {
                MediaState::Ok => MediaStatus::Ready,
                MediaState::Missing => MediaStatus::Missing,
                MediaState::Changed => MediaStatus::Changed,
                MediaState::PendingImport => MediaStatus::Pending,
            };
            if entry.status == MediaStatus::Pending {
                entry.can_link = Some(result.can_link);
                let mode = entry.mode.or(remembered);
                if let Some(mode) = mode.filter(|_| is_open && !entry.failed)
                    && (mode == ImportMode::Copy || result.can_link)
                {
                    start.push((result.media, mode));
                }
            }
        }
        for (media, mode) in start {
            self.start_transfer(media, mode);
        }
        self.media_changed();
    }

    /// Goes on with files just added: uses the remembered choice, or finds out whether linking is possible.
    pub(super) fn start_imports(&mut self, new: Vec<MediaId>) {
        if new.is_empty() {
            return;
        }
        if let Some(mode) = self.import_mode() {
            for media in new {
                self.start_transfer(media, mode);
            }
        } else {
            let sources: Vec<(MediaId, PathBuf)> = new
                .into_iter()
                .filter_map(|id| Some((id, self.entry(id)?.source.clone()?)))
                .collect();
            self.spawn_in_folder(move |folder| {
                let media_dir = folder.media_dir();
                let answers = sources
                    .iter()
                    .map(|(id, source)| (*id, same_filesystem(source, &media_dir)));
                FolderResult::CanLink(answers.collect())
            });
        }
        self.media_changed();
    }

    pub(super) fn can_link_known(&mut self, answers: Vec<(MediaId, bool)>) {
        for (media, can_link) in answers {
            if let Some(entry) = self.entry(media) {
                entry.can_link = Some(can_link);
            }
        }
        self.touch(UiUpdate::Imports);
    }

    pub(super) fn choose_import_mode(&mut self, mode: ImportMode, remember: bool) {
        if !self.is_open() {
            return;
        }
        if remember && let Some(project) = &mut self.project {
            project.session.import_mode = Some(mode);
            self.save_session();
            self.touch(UiUpdate::Settings);
        }
        self.clear_notices(|key| *key == NoticeKey::Transfer);
        let entries = self.project.iter().flat_map(|p| &p.media.entries);
        let waiting: Vec<MediaId> = entries
            .filter(|(_, entry)| {
                entry.status == MediaStatus::Pending
                    && (mode == ImportMode::Copy || entry.can_link != Some(false))
            })
            .map(|(id, _)| *id)
            .collect();
        for media in waiting {
            self.start_transfer(media, mode);
        }
        self.media_changed();
    }

    /// The caller calls `media_changed` afterwards.
    fn start_transfer(&mut self, media: MediaId, mode: ImportMode) {
        let Some(project) = &mut self.project else {
            return;
        };
        let Some(entry) = project.media.entries.get_mut(&media) else {
            return;
        };
        let (Some(source), Ok(dest)) = (entry.source.clone(), project.folder.resolve(&entry.path))
        else {
            return;
        };
        entry.mode = Some(mode);
        entry.failed = false;
        match (mode, &self.jobs) {
            (ImportMode::Copy, Some(jobs)) => {
                let job = jobs.submit(Job::Copy { source, dest });
                entry.job = Some(job);
                entry.status = MediaStatus::Copying(0.0);
                self.transfers.insert(job, media);
            }
            (ImportMode::Copy, None) => {}
            (ImportMode::Link, _) => {
                entry.status = MediaStatus::Linking;
                self.spawn_in_folder(move |_| FolderResult::Linked {
                    media,
                    result: hard_link_into(&source, &dest),
                });
            }
        }
    }

    pub(super) fn linked(&mut self, media: MediaId, result: Result<(), ImportError>) {
        let name = self.media_name(media);
        let Some(entry) = self
            .entry(media)
            .filter(|entry| entry.status == MediaStatus::Linking)
        else {
            // Undone meanwhile. The link takes no space and helps a redo.
            return;
        };
        let only_copy = match &result {
            Err(ImportError::OtherFilesystem) => true,
            Err(ImportError::Io(err)) => matches!(
                err.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
            ),
            _ => false,
        };
        match result {
            Ok(()) => entry.status = MediaStatus::Ready,
            Err(err) if only_copy => {
                entry.status = MediaStatus::Pending;
                entry.can_link = Some(false);
                entry.failed = true;
                self.transfer_notice(format!(
                    "{name} can't be linked, but it can be copied: {err}"
                ));
            }
            // Something is there already. If it is this very file, all is well.
            Err(ImportError::DestinationExists(_)) => self.check_after_failure(media),
            Err(err) => {
                self.check_after_failure(media);
                self.transfer_notice(format!("Can't link {name}: {err}"));
            }
        }
        self.media_changed();
    }

    fn check_after_failure(&mut self, media: MediaId) {
        if let Some(entry) = self.entry(media) {
            entry.status = MediaStatus::Checking;
            entry.use_source = true;
            entry.failed = true;
            entry.job = None;
        }
        self.check(vec![media]);
    }

    fn transfer_notice(&mut self, text: String) {
        let key = Some(NoticeKey::Transfer);
        self.notify(key, NoticeArea::Media, NoticeLevel::Warning, text);
    }

    /// Something happened to a copy.
    pub(super) fn transfer_event(&mut self, job: JobId, kind: JobEventKind) {
        let Some(&media) = self.transfers.get(&job) else {
            return;
        };
        match kind {
            JobEventKind::Status(_) => return,
            JobEventKind::Progress(progress) => {
                if let Some(entry) = self.entry(media).filter(|entry| entry.job == Some(job)) {
                    entry.status = MediaStatus::Copying(progress);
                    self.touch(UiUpdate::MediaStatus);
                }
                return;
            }
            _ => {}
        }
        self.transfers.remove(&job);
        let name = self.media_name(media);
        let copied = matches!(kind, JobEventKind::Done(JobResult::Copied(_)));
        let Some(entry) = self.entry(media) else {
            if copied {
                self.remove_undone_copy(media);
            }
            return;
        };
        if copied {
            // Also for a job from before an undo and redo: the file is there now.
            let other = entry.job.take().filter(|other| *other != job);
            entry.status = MediaStatus::Ready;
            if let (Some(other), Some(jobs)) = (other, &self.jobs) {
                jobs.cancel(other);
            }
        } else if entry.job == Some(job) {
            entry.job = None;
            if let JobEventKind::Failed(reason) = kind {
                self.check_after_failure(media);
                self.transfer_notice(format!("{name}: {reason}"));
            } else {
                entry.status = MediaStatus::Pending;
                entry.mode = None;
            }
        }
        self.media_changed();
    }

    /// A copy was finished just before its cancellation got through. Deletes it again, but only if the file is
    /// surely the one the job made.
    fn remove_undone_copy(&mut self, media: MediaId) {
        let Some(project) = self.project.as_mut().filter(|p| !p.saved) else {
            return;
        };
        let Some(entry) = project.media.undone.get(&media) else {
            return;
        };
        let (path, expected) = (entry.path.clone(), entry.fingerprint.clone());
        project.media.cleaning.insert(media, path.clone());
        self.spawn_in_folder(move |folder| {
            if let Ok(file) = folder.resolve(&path) {
                // The job creates the file under an unused name, with this content and a single name.
                let is_ours = std::fs::symlink_metadata(&file).is_ok_and(|meta| {
                    meta.is_file() && meta.nlink() == 1 && meta.len() == expected.size
                }) && fingerprint(&file).is_ok_and(|found| found == expected);
                if is_ours {
                    let _ = std::fs::remove_file(&file);
                }
            }
            FolderResult::CleanedUp(media)
        });
    }

    pub(super) fn cleaned_up(&mut self, media: MediaId) {
        if let Some(project) = &mut self.project {
            project.media.cleaning.remove(&media);
        }
        // Only finds something to do if the import was redone meanwhile.
        self.check(vec![media]);
    }

    /// The names in `media/` that a new import must not use, although not all of them exist yet.
    pub(super) fn taken_paths(&self) -> BTreeSet<RelPath> {
        let Some(project) = &self.project else {
            return BTreeSet::new();
        };
        let in_project = project.editor.project().media.values();
        // Cancelled copies can still be finishing.
        let copying = self.transfers.values();
        let undone = copying.filter_map(|id| project.media.undone.get(id));
        in_project
            .map(|media| media.path.clone())
            .chain(undone.map(|entry| entry.path.clone()))
            .chain(project.media.cleaning.values().cloned())
            .collect()
    }

    pub(super) fn is_media_id_used(&self, id: MediaId) -> bool {
        let mut reading = self.imports.iter().flat_map(|batch| &batch.items);
        reading.any(|item| item.media == id)
            || self.project.as_ref().is_some_and(|p| {
                p.media.entries.contains_key(&id) || p.media.undone.contains_key(&id)
            })
    }
}
