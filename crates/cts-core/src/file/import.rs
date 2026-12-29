//! Getting files into `media/` by copy or hard link (ADR 0004, "Copy or link").
//!
//! Neither ever replaces an existing file, not even one that appears while a copy is running.
//!
//! **Hard links share content.** A link is a second name for the same data, so a program that edits the
//! original *in place* also changes the project's file (and the other way round). Programs that save by
//! writing a new file and renaming it are harmless, and so is deleting the original. After an in-place edit
//! [`super::check_media`] usually reports the file as changed.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::folder::{MEDIA_DIR, ProjectFolder};
use crate::fs::sync_folder;
use crate::model::RelPath;

/// Added to the name of a file while it is being copied. More specific than `.tmp`, because leftovers are
/// deleted from `media/` on open, and the user may have real files ending in `.tmp` there.
pub(super) const COPY_SUFFIX: &str = ".cts-copy.tmp";

/// Longest file name Linux filesystems allow, in bytes.
const NAME_MAX: usize = 255;
/// Copied between two looks at the cancel flag.
const CHUNK: usize = 256 * 1024;
/// Flushed to disk this often, so that the final sync is short and cancelling stays quick.
const SYNC_EVERY: u64 = 16 * 1024 * 1024;

/// Why a file could not be brought into the project.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("the copy was cancelled")]
    Cancelled,
    #[error("{} already exists", .0.display())]
    DestinationExists(PathBuf),
    #[error("the file is on another drive, so it can only be copied, not linked")]
    OtherFilesystem,
    #[error("{} is not a regular file", .0.display())]
    NotAFile(PathBuf),
    #[error("{} changed while it was being copied", .0.display())]
    SourceChanged(PathBuf),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Picks the path a new file gets in the project: `media/<name>`, or `media/<stem> (2).<ext>` and so on if
/// that name is in use.
///
/// `taken` must hold the paths that are promised but may not be on disk yet: those of all media in the
/// project (an import can be waiting for the copy/link answer), plus those already planned in the same import.
pub fn plan_media_name(
    folder: &ProjectFolder,
    taken: &BTreeSet<RelPath>,
    original: &Path,
) -> io::Result<RelPath> {
    let name = clean_name(original);
    for number in 1u32.. {
        let candidate = RelPath::new(format!("{MEDIA_DIR}/{}", numbered(&name, number)));
        if taken.contains(&candidate) {
            continue;
        }
        // Not `exists()`: a broken symlink occupies the name too.
        match fs::symlink_metadata(folder.path().join(candidate.as_str())) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(err) => return Err(err),
            Ok(_) => {}
        }
    }
    Err(io::Error::other("no free file name left"))
}

/// The original's file name without control characters, and never one that open would clean up.
fn clean_name(original: &Path) -> String {
    let name = match original.file_name() {
        Some(name) => name.to_string_lossy(),
        None => "media".into(),
    };
    let mut name: String = name
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    if name.ends_with(COPY_SUFFIX) {
        name.push('_');
    }
    name
}

/// `clip.mp4` → `clip (2).mp4`. Shortens the part before the extension if the name would get too long.
fn numbered(name: &str, number: u32) -> String {
    let (stem, extension) = match name.rfind('.') {
        // A leading dot is a hidden file, and a very long "extension" isn't one.
        Some(dot) if dot > 0 && name.len() - dot <= 20 => name.split_at(dot),
        _ => (name, ""),
    };
    let suffix = match number {
        1 => String::new(),
        n => format!(" ({n})"),
    };
    let mut room = NAME_MAX - COPY_SUFFIX.len() - suffix.len() - extension.len();
    if room < stem.len() {
        while !stem.is_char_boundary(room) {
            room -= 1;
        }
    }
    let stem = stem.get(..room).unwrap_or(stem);
    format!("{stem}{suffix}{extension}")
}

/// Whether both paths are on the same filesystem, which hard links need. Both must exist: ask about the
/// project's `media/` folder, not the future file. `false` if either can't be looked up.
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

/// Makes `dest` a hard link to `src`: instant, and no extra disk space. See the module notes for the risk.
///
/// If `src` is a symlink, the file it points to is linked. The system can refuse to link files owned by
/// someone else; that is an [`ImportError::Io`] with `PermissionDenied`, and copying still works.
pub fn hard_link_into(src: &Path, dest: &Path) -> Result<(), ImportError> {
    // Linking a symlink would put a second symlink into the project instead of the file.
    let src = fs::canonicalize(src)?;
    if !fs::metadata(&src)?.is_file() {
        return Err(ImportError::NotAFile(src));
    }
    let dest_folder = parent_of(dest);
    if !same_filesystem(&src, dest_folder) && dest_folder.is_dir() {
        return Err(ImportError::OtherFilesystem);
    }
    fs::hard_link(&src, dest).map_err(|err| match err.kind() {
        io::ErrorKind::AlreadyExists => ImportError::DestinationExists(dest.to_owned()),
        io::ErrorKind::CrossesDevices => ImportError::OtherFilesystem,
        _ => ImportError::Io(err),
    })?;
    sync_folder(dest_folder)?;
    Ok(())
}

/// Copies `src` to `dest`, which must not exist.
///
/// The copy is written under a temporary name and only appears as `dest` when it is complete and on disk.
/// `progress` gets the number of bytes copied so far. Setting `cancel` stops the copy. After a cancel or an
/// error nothing is left behind, unless the only thing that failed was the last folder sync.
pub fn copy_into(
    src: &Path,
    dest: &Path,
    mut progress: impl FnMut(u64),
    cancel: &AtomicBool,
) -> Result<(), ImportError> {
    if !fs::metadata(src)?.is_file() {
        return Err(ImportError::NotAFile(src.to_owned()));
    }
    // Only to fail early. `publish_new` is what guarantees that nothing is replaced.
    if fs::symlink_metadata(dest).is_ok() {
        return Err(ImportError::DestinationExists(dest.to_owned()));
    }
    let mut source = File::open(src)?;
    let before = source.metadata()?;

    let (mut file, temp) = TempFile::create(copy_temp_path(dest))?;
    // Same privacy as the original, but always readable and writable for the owner.
    file.set_permissions(Permissions::from_mode((before.mode() & 0o666) | 0o600))?;

    let mut buffer = vec![0; CHUNK];
    let mut copied = 0u64;
    let mut unsynced = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ImportError::Cancelled);
        }
        let count = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        };
        file.write_all(&buffer[..count])?;
        copied += count as u64;
        unsynced += count as u64;
        if unsynced >= SYNC_EVERY {
            file.sync_data()?;
            unsynced = 0;
        }
        progress(copied);
    }
    let after = source.metadata()?;
    let same_time = (before.mtime(), before.mtime_nsec()) == (after.mtime(), after.mtime_nsec());
    if copied != before.len() || after.len() != before.len() || !same_time {
        return Err(ImportError::SourceChanged(src.to_owned()));
    }
    file.sync_all()?;
    drop(file);
    if cancel.load(Ordering::Relaxed) {
        return Err(ImportError::Cancelled);
    }

    publish_new(&temp.path, dest)?;
    drop(temp);
    sync_folder(parent_of(dest))?;
    Ok(())
}

/// A file we created, removed again when this is dropped. After a rename there is nothing left to remove.
struct TempFile {
    path: PathBuf,
}

impl TempFile {
    /// Fails if the name exists: it could belong to another copy that is still running.
    fn create(path: PathBuf) -> io::Result<(File, TempFile)> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok((file, TempFile { path }))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn copy_temp_path(dest: &Path) -> PathBuf {
    let mut path = OsString::from(dest);
    path.push(COPY_SUFFIX);
    PathBuf::from(path)
}

/// Gives the finished file `temp` its real name `dest`, on the same filesystem, without ever replacing something
/// (then: [`ImportError::DestinationExists`]). A plain rename would replace. `temp` may still exist afterwards.
pub fn publish_new(temp: &Path, dest: &Path) -> Result<(), ImportError> {
    // Linking fails if the name is taken, in one step. The caller then removes the temporary name.
    match fs::hard_link(temp, dest) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            Err(ImportError::DestinationExists(dest.to_owned()))
        }
        // USB sticks with FAT or exFAT have no hard links.
        Err(_) => publish_by_reserving(temp, dest),
    }
}

/// Claims the name with an empty file of our own, then renames over that.
fn publish_by_reserving(temp: &Path, dest: &Path) -> Result<(), ImportError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|err| match err.kind() {
            io::ErrorKind::AlreadyExists => ImportError::DestinationExists(dest.to_owned()),
            _ => ImportError::Io(err),
        })?;
    fs::rename(temp, dest).map_err(|err| {
        // Only while it is still empty, so nothing with content is ever deleted.
        if fs::symlink_metadata(dest).is_ok_and(|meta| meta.is_file() && meta.len() == 0) {
            let _ = fs::remove_file(dest);
        }
        ImportError::Io(err)
    })
}

fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_numbered_before_the_extension() {
        assert_eq!(numbered("clip.mp4", 1), "clip.mp4");
        assert_eq!(numbered("clip.mp4", 3), "clip (3).mp4");
        assert_eq!(numbered("clip", 2), "clip (2)");
        assert_eq!(numbered(".hidden", 2), ".hidden (2)");
    }

    #[test]
    fn long_names_leave_room_for_the_temporary_suffix() {
        let name = format!("{}.mp4", "ä".repeat(125));
        for number in [1, 2, 1000] {
            let result = numbered(&name, number);
            assert!(result.len() + COPY_SUFFIX.len() <= NAME_MAX);
            assert!(result.ends_with(".mp4"));
        }
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name(Path::new("/a/b\nc.mp4")), "b_c.mp4");
        assert_eq!(clean_name(Path::new("/")), "media");
        assert_eq!(clean_name(Path::new("x.cts-copy.tmp")), "x.cts-copy.tmp_");
    }

    #[test]
    fn publishing_without_hard_links_never_replaces() {
        let dir = std::env::temp_dir().join(format!("cts-core-publish-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let (temp, dest) = (dir.join("t"), dir.join("d"));
        fs::write(&temp, b"new").unwrap();
        publish_by_reserving(&temp, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(!temp.exists());

        fs::write(&temp, b"other").unwrap();
        let err = publish_by_reserving(&temp, &dest).unwrap_err();
        assert!(matches!(err, ImportError::DestinationExists(_)));
        assert_eq!(fs::read(&dest).unwrap(), b"new");

        // A failed rename removes the reservation.
        let free = dir.join("free");
        assert!(publish_by_reserving(&dir.join("no-such-file"), &free).is_err());
        assert!(!free.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
