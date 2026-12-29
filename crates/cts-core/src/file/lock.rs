//! The lock that keeps two windows from opening the same project (ADR 0004, `project.lock`).

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Name of the lock file inside the project folder.
pub const LOCK_FILE: &str = "project.lock";

/// Holds the operating system's lock on `project.lock`. Dropping it removes the file and releases the lock.
/// After a crash the system releases the lock by itself; the leftover empty file is simply locked again.
#[derive(Debug)]
pub(super) struct ProjectLock {
    file: File,
    path: PathBuf,
}

impl ProjectLock {
    /// Takes the lock without waiting. `Ok(None)` means someone else holds it.
    pub(super) fn acquire(folder: &Path) -> io::Result<Option<ProjectLock>> {
        let path = folder.join(LOCK_FILE);
        loop {
            // Never truncated and never written to, so a foreign file of this name is not damaged.
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(err)) => return Err(err),
            }
            // The previous owner may have removed the file between our open and our lock. Then we locked a
            // file nobody else can find any more, and the next app would happily lock a new one. Try again.
            if is_file_at(&file, &path)? {
                return Ok(Some(ProjectLock { file, path }));
            }
        }
    }
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        // Removed while still locked; `acquire` copes with that. Only if it is really our empty lock file:
        // the folder may have been moved and something else put in its place.
        let empty = self.file.metadata().is_ok_and(|meta| meta.len() == 0);
        if empty && is_file_at(&self.file, &self.path).unwrap_or(false) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Whether `path` still names the open `file`.
fn is_file_at(file: &File, path: &Path) -> io::Result<bool> {
    let ours = file.metadata()?;
    match fs::metadata(path) {
        Ok(there) => Ok(ours.dev() == there.dev() && ours.ino() == there.ino()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}
