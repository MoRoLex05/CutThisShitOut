//! The project folder: creating, opening, and every file the app rewrites in it (ADR 0004, ADR 0006).

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::format::{PathError, check_rel_path, save_bytes};
use super::import::COPY_SUFFIX;
use super::lock::ProjectLock;
use crate::fs::{TEMP_SUFFIX, atomic_write};
use crate::model::{Project, ProjectJsonError, RelPath};
use crate::time::Time;

/// Name of the project file inside the project folder.
pub const PROJECT_FILE: &str = "project.ctso.json";

pub(super) const MEDIA_DIR: &str = "media";
const BACKUPS_DIR: &str = "backups";
const PROXIES_DIR: &str = "proxies";
const CACHE_DIR: &str = "cache";
const SESSION_FILE: &str = "session.json";
const BACKUP_PREFIX: &str = "project.";
const BACKUP_SUFFIX: &str = ".ctso.json";

/// Everything in a project folder except `history/`, which phase 2 adds. Parents come first.
const SUB_FOLDERS: [&str; 7] = [
    MEDIA_DIR,
    BACKUPS_DIR,
    PROXIES_DIR,
    CACHE_DIR,
    "cache/index",
    "cache/thumbs",
    "cache/waveforms",
];

/// Why a project folder could not be created or opened.
#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error("this project is already open")]
    AlreadyOpen,
    #[error("{} is not a project folder: it has no {PROJECT_FILE}", .0.display())]
    NotAProject(PathBuf),
    #[error(transparent)]
    Json(#[from] ProjectJsonError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// An open project folder. Holds the project's lock until it is dropped.
///
/// The writing functions take `&self`, but two writes to the same file must not run at the same time (see
/// [`atomic_write`]). The saver thread is meant to be the only writer.
#[derive(Debug)]
pub struct ProjectFolder {
    path: PathBuf,
    _lock: ProjectLock,
}

impl ProjectFolder {
    /// Creates a new project folder in `parent` (which is created too if needed), with an empty project file.
    ///
    /// An existing folder is never reused: if `name` is taken, the folder is called `<name> (2)` and so on,
    /// so look at [`path`](Self::path) for the result. The project inside is called `name` either way.
    pub fn create(parent: &Path, name: &str) -> Result<ProjectFolder, FolderError> {
        let bytes = save_bytes(&Project::new(name))?;
        let parent = std::path::absolute(parent)?;
        fs::create_dir_all(&parent)?;
        let path = create_unused_folder(&parent, &folder_name(name))?;
        Self::fill_new(&path, &bytes).inspect_err(|_| remove_unfinished(&path))
    }

    fn fill_new(path: &Path, project: &[u8]) -> Result<ProjectFolder, FolderError> {
        let lock = ProjectLock::acquire(path)?.ok_or(FolderError::AlreadyOpen)?;
        let folder = ProjectFolder {
            path: path.to_owned(),
            _lock: lock,
        };
        folder.create_sub_folders()?;
        atomic_write(&folder.project_file(), project)?;
        Ok(folder)
    }

    /// Opens an existing project folder: takes the lock, creates missing sub-folders and deletes temporary
    /// files left by a crash. A folder without a project file is refused and left untouched.
    ///
    /// Read the project itself with [`super::load`].
    pub fn open(path: &Path) -> Result<ProjectFolder, FolderError> {
        let path = std::path::absolute(path)?;
        match fs::metadata(path.join(PROJECT_FILE)) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(FolderError::NotAProject(path)),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(FolderError::NotAProject(path));
            }
            Err(err) => return Err(err.into()),
        }
        let lock = ProjectLock::acquire(&path)?.ok_or(FolderError::AlreadyOpen)?;
        let folder = ProjectFolder { path, _lock: lock };
        folder.create_sub_folders()?;
        folder.remove_leftovers();
        Ok(folder)
    }

    /// The project folder, as an absolute path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The full path of `project.ctso.json`.
    pub fn project_file(&self) -> PathBuf {
        self.path.join(PROJECT_FILE)
    }

    /// The full path of the `media/` folder.
    pub fn media_dir(&self) -> PathBuf {
        self.path.join(MEDIA_DIR)
    }

    /// The full path of the `cache/` folder.
    pub fn cache_dir(&self) -> PathBuf {
        self.path.join(CACHE_DIR)
    }

    /// The full path of a file named in the project. Refuses paths that lead out of the folder.
    pub fn resolve(&self, path: &RelPath) -> Result<PathBuf, PathError> {
        check_rel_path(path)?;
        Ok(self.path.join(path.as_str()))
    }

    fn create_sub_folders(&self) -> io::Result<()> {
        SUB_FOLDERS
            .iter()
            .try_for_each(|name| ensure_folder(&self.path.join(name)))
    }

    /// Deletes what an interrupted save or copy left behind. Only called with the lock held, so none of it
    /// can be in use. Best effort: a leftover does no harm.
    fn remove_leftovers(&self) {
        let is_temp = |name: &str| name.ends_with(TEMP_SUFFIX);
        let _ = fs::remove_file(self.path.join(format!("{PROJECT_FILE}{TEMP_SUFFIX}")));
        remove_files(&self.path.join(BACKUPS_DIR), 0, &|name| {
            name.strip_suffix(TEMP_SUFFIX)
                .is_some_and(|name| parse_backup_name(name).is_some())
        });
        // Generated folders belong to the app. `media/` holds the user's files: only our own suffix there.
        remove_files(&self.path.join(CACHE_DIR), 2, &is_temp);
        remove_files(&self.path.join(PROXIES_DIR), 1, &is_temp);
        remove_files(&self.path.join(MEDIA_DIR), 1, &|name| {
            name.ends_with(COPY_SUFFIX)
        });
    }
}

/// Deletes regular files whose name matches, in `folder` and up to `depth` levels below. Never follows
/// symlinks, so it can't leave the project folder.
fn remove_files(folder: &Path, depth: u32, matches: &dyn Fn(&str) -> bool) {
    if !fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth > 0 {
            remove_files(&entry.path(), depth - 1, matches);
        } else if kind.is_file() && entry.file_name().to_str().is_some_and(matches) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Creates one folder level. Deliberately not `create_dir_all`: if the project folder was moved away while
/// open, saving must fail instead of starting a second, partial project at the old place.
fn ensure_folder(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        result => result,
    }
}

/// A usable folder name: no `/` or control characters, not empty, `.` or `..`, and not too long.
fn folder_name(name: &str) -> String {
    let mut clean: String = name
        .trim()
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .collect();
    let mut end = clean.len().min(200);
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    clean.truncate(end);
    match clean.as_str() {
        "" | "." | ".." => "Untitled".to_owned(),
        _ => clean,
    }
}

/// `create_dir` fails if the name exists, so this can't pick up a folder someone else made.
fn create_unused_folder(parent: &Path, name: &str) -> io::Result<PathBuf> {
    for number in 1u32.. {
        let path = match number {
            1 => parent.join(name),
            n => parent.join(format!("{name} ({n})")),
        };
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("no free folder name left"))
}

/// Takes back a folder whose creation failed half-way. `remove_dir` only removes empty folders, so
/// anything that isn't ours survives.
fn remove_unfinished(path: &Path) {
    for name in SUB_FOLDERS.iter().rev() {
        let _ = fs::remove_dir(path.join(name));
    }
    let _ = fs::remove_dir(path);
}

// ---------------------------------------------------------------------------------------------------------
// Project file

/// Identifies one state of the project file on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    /// `None` if the filesystem doesn't record it. Information only, see
    /// [`ProjectFolder::check_project_file`].
    pub modified: Option<SystemTime>,
    /// BLAKE3 of the whole content.
    pub hash: [u8; 32],
}

/// The BLAKE3 hash used in [`FileStamp`].
pub fn content_hash(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

/// The project file compared with what the app last read or wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectFileState {
    Unchanged,
    /// Someone else changed it. Holds the stamp of the new content.
    Changed(FileStamp),
    /// It was deleted, or the whole folder was moved.
    Missing,
}

/// Writing the project file failed.
#[derive(Debug, thiserror::Error)]
#[error("the project file could not be saved: {source}")]
pub struct WriteProjectError {
    pub source: io::Error,
    /// `None`: the old file is untouched. `Some`: the new content is in place, but may not survive a power
    /// cut yet. Remember this stamp and save again; otherwise the next check takes our own write for an
    /// outside edit.
    pub written: Option<FileStamp>,
}

impl ProjectFolder {
    /// Reads the project file with the stamp of exactly the bytes returned.
    pub fn read_project(&self) -> io::Result<(Vec<u8>, FileStamp)> {
        let mut file = File::open(self.project_file())?;
        let modified = file.metadata()?.modified().ok();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let stamp = FileStamp {
            size: bytes.len() as u64,
            modified,
            hash: content_hash(&bytes),
        };
        Ok((bytes, stamp))
    }

    /// Replaces the project file, whatever is in it. Call [`check_project_file`](Self::check_project_file)
    /// first, so an outside edit isn't lost.
    pub fn write_project(&self, bytes: &[u8]) -> Result<FileStamp, WriteProjectError> {
        let path = self.project_file();
        let stamp = || FileStamp {
            size: bytes.len() as u64,
            modified: fs::metadata(&path).and_then(|meta| meta.modified()).ok(),
            hash: content_hash(bytes),
        };
        match atomic_write(&path, bytes) {
            Ok(()) => Ok(stamp()),
            Err(source) => {
                let in_place = self
                    .read_project()
                    .is_ok_and(|(found, _)| found.as_slice() == bytes);
                Err(WriteProjectError {
                    source,
                    written: in_place.then(stamp),
                })
            }
        }
    }

    /// Compares the project file with the stamp of the last read or write.
    ///
    /// The content decides: it is always hashed (project files are small), so an edit that keeps size and
    /// time is noticed, and a `touch` or a git checkout of the same content is not a change.
    pub fn check_project_file(&self, last: &FileStamp) -> io::Result<ProjectFileState> {
        match self.read_project() {
            Ok((_, now)) if now.size == last.size && now.hash == last.hash => {
                Ok(ProjectFileState::Unchanged)
            }
            Ok((_, now)) => Ok(ProjectFileState::Changed(now)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(ProjectFileState::Missing),
            Err(err) => Err(err),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Session state

/// How new files get into `media/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    Copy,
    Link,
}

/// How the project was last looked at (`cache/session.json`). Never part of undo, and safe to delete.
///
/// Unlike the project file, unknown fields are ignored: losing view state is harmless.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    pub playhead: Time,
    /// Timeline zoom in pixels per second. `None` means the app's default.
    pub zoom: Option<f64>,
    /// The time at the left edge of the timeline.
    pub scroll: Time,
    /// Preview the original files instead of proxies.
    pub preview_original: bool,
    /// The remembered answer to "copy or link?". `None` means ask.
    pub import_mode: Option<ImportMode>,
    /// The last "fit under X MB" value.
    pub fit_mb: Option<u32>,
}

impl ProjectFolder {
    /// Reads `cache/session.json`. A missing or broken file gives the defaults, and so does a single value
    /// that makes no sense (a negative time, a zoom of 0).
    pub fn read_session(&self) -> SessionState {
        let mut session: SessionState = fs::read(self.cache_dir().join(SESSION_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        session.playhead = session.playhead.max(Time::default());
        session.scroll = session.scroll.max(Time::default());
        session.zoom = session.zoom.filter(|zoom| zoom.is_finite() && *zoom > 0.0);
        session
    }

    /// Replaces `cache/session.json`, recreating `cache/` if it was deleted.
    pub fn write_session(&self, session: &SessionState) -> io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(session)?;
        bytes.push(b'\n');
        ensure_folder(&self.cache_dir())?;
        atomic_write(&self.cache_dir().join(SESSION_FILE), &bytes)
    }
}

// ---------------------------------------------------------------------------------------------------------
// Backups

/// One rotating backup, `backups/project.<UTC time>.ctso.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    /// When it was made, from the file name.
    pub time: SystemTime,
}

impl ProjectFolder {
    /// Stores `bytes` as a new backup made at `now`. Never replaces an existing one: if the newest backup
    /// isn't older than `now` (the clock was set back), the new one is dated just after it, so it still
    /// counts as the newest.
    pub fn write_backup(&self, bytes: &[u8], now: SystemTime) -> io::Result<Backup> {
        self.write_backup_file(None, bytes, now)
    }

    /// The rotating backups, oldest first. Migration backups (`project.v1.<time>.ctso.json`) and files with
    /// other names are not listed.
    pub fn list_backups(&self) -> io::Result<Vec<Backup>> {
        self.backups_of(None)
    }

    /// Deletes the oldest rotating backups until `keep` are left (at least 1). Returns the deleted paths.
    pub fn prune_backups(&self, keep: usize) -> io::Result<Vec<PathBuf>> {
        let mut backups = self.list_backups()?;
        backups.truncate(backups.len().saturating_sub(keep.max(1)));
        let mut deleted = Vec::new();
        for backup in backups {
            fs::remove_file(&backup.path)?;
            deleted.push(backup.path);
        }
        Ok(deleted)
    }

    /// Keeps the file as it was before a format upgrade. Reuses an earlier backup with the same content, so
    /// opening an old project repeatedly doesn't fill the folder.
    pub(super) fn write_migration_backup(
        &self,
        bytes: &[u8],
        version: u32,
        now: SystemTime,
    ) -> io::Result<PathBuf> {
        ensure_folder(&self.path.join(BACKUPS_DIR))?;
        for backup in self.backups_of(Some(version))? {
            if fs::read(&backup.path).is_ok_and(|old| old == bytes) {
                return Ok(backup.path);
            }
        }
        Ok(self.write_backup_file(Some(version), bytes, now)?.path)
    }

    fn write_backup_file(
        &self,
        version: Option<u32>,
        bytes: &[u8],
        now: SystemTime,
    ) -> io::Result<Backup> {
        let folder = self.path.join(BACKUPS_DIR);
        ensure_folder(&folder)?;
        let mut millis = to_millis(now);
        if let Some(newest) = self.backups_of(version)?.last() {
            millis = millis.max(to_millis(newest.time) + 1);
        }
        let path = folder.join(backup_name(version, millis));
        // Something unlisted (a folder, a symlink) can still have the name; `atomic_write` would replace a link.
        if fs::symlink_metadata(&path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists", path.display()),
            ));
        }
        atomic_write(&path, bytes)?;
        Ok(Backup {
            path,
            time: from_millis(millis),
        })
    }

    fn backups_of(&self, version: Option<u32>) -> io::Result<Vec<Backup>> {
        let entries = match fs::read_dir(self.path.join(BACKUPS_DIR)) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut backups = Vec::new();
        for entry in entries {
            let entry = entry?;
            let parsed = entry.file_name().to_str().and_then(parse_backup_name);
            if let Some((found, millis)) = parsed
                && found == version
                && entry.file_type()?.is_file()
            {
                backups.push(Backup {
                    path: entry.path(),
                    time: from_millis(millis),
                });
            }
        }
        backups.sort_by_key(|backup| backup.time);
        Ok(backups)
    }
}

const DAY_MS: u64 = 86_400_000;
/// 9000-01-01. Later times are not used in names, so the year always has four digits.
const END_MS: u64 = 2_567_655 * DAY_MS;

fn to_millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis())
        .unwrap_or(END_MS - 1)
        .min(END_MS - 1)
}

fn from_millis(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

/// `project.2026-12-28T10-15-30-123Z.ctso.json`, or `project.v1.2026-….ctso.json` before a migration. UTC,
/// so names sort by age across time zones and clock changes.
fn backup_name(version: Option<u32>, millis: u64) -> String {
    let (year, month, day) = civil_from_days(millis / DAY_MS);
    let ms = millis % DAY_MS;
    let version = version.map(|v| format!("v{v}.")).unwrap_or_default();
    format!(
        "{BACKUP_PREFIX}{version}{year:04}-{month:02}-{day:02}T{:02}-{:02}-{:02}-{:03}Z{BACKUP_SUFFIX}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// The reverse of [`backup_name`]. Only accepts names it could have produced, because matching files may
/// get deleted.
fn parse_backup_name(name: &str) -> Option<(Option<u32>, u64)> {
    let middle = name
        .strip_prefix(BACKUP_PREFIX)?
        .strip_suffix(BACKUP_SUFFIX)?;
    let (version, stamp) = match middle.strip_prefix('v') {
        Some(rest) => {
            let (version, stamp) = rest.split_once('.')?;
            (Some(version.parse().ok()?), stamp)
        }
        None => (None, middle),
    };
    let parts: Vec<u64> = stamp
        .strip_suffix('Z')?
        .split(['-', 'T'])
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    let &[year, month, day, hour, minute, second, ms] = parts.as_slice() else {
        return None;
    };
    if !(1970..9000).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 || ms > 999 {
        return None;
    }
    let millis = days_from_civil(year, month, day) * DAY_MS
        + ((hour * 60 + minute) * 60 + second) * 1000
        + ms;
    // Catches everything else: missing zeros, 31 February, signs.
    (backup_name(version, millis) == name).then_some((version, millis))
}

/// Calendar date of a day counted from 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153; // 0 = March
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

/// The reverse of [`civil_from_days`], for years from 1970.
fn days_from_civil(year: u64, month: u64, day: u64) -> u64 {
    let year = year - u64::from(month <= 2);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let year_of_era = year % 400;
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    year / 400 * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_names_are_correct_and_round_trip() {
        assert_eq!(
            backup_name(None, 951_782_400_000),
            "project.2000-02-29T00-00-00-000Z.ctso.json"
        );
        assert_eq!(
            backup_name(Some(3), 1_798_452_930_123),
            "project.v3.2026-12-28T10-15-30-123Z.ctso.json"
        );
        assert!(backup_name(None, END_MS - 1).starts_with("project.8999-12-31T23-59-59-999Z"));
        for day in (0..END_MS / DAY_MS).step_by(13) {
            let millis = day * DAY_MS + 12_345_678;
            assert_eq!(
                parse_backup_name(&backup_name(None, millis)),
                Some((None, millis))
            );
        }
    }

    #[test]
    fn foreign_names_are_not_backups() {
        for name in [
            "project.ctso.json",
            "project.old.ctso.json",
            "project.2026-12-28.ctso.json",
            "project.2026-02-31T10-15-30-123Z.ctso.json",
            "project.2026-12-28T10-15-30-+23Z.ctso.json",
            "project.2026-12-28T10-15-30-123Z.ctso.json.bak",
            "my project.2026-12-28T10-15-30-123Z.ctso.json",
        ] {
            assert_eq!(parse_backup_name(name), None, "{name}");
        }
    }

    #[test]
    fn folder_names_are_cleaned() {
        assert_eq!(folder_name("cat meme"), "cat meme");
        assert_eq!(folder_name("a/b\nc"), "a_b_c");
        assert_eq!(folder_name("../x"), ".._x");
        assert_eq!(folder_name(" .. "), "Untitled");
        assert_eq!(folder_name(""), "Untitled");
        assert!(folder_name(&"ä".repeat(300)).len() <= 200);
    }
}
