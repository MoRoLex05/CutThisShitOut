//! The project folder on disk (ADR 0004): creating, opening and locking it, loading and saving the project
//! file, session state, backups, media checks and importing files.
//!
//! The rules that protect the user's data:
//!
//! - The project file, backups and session state are only written through [`crate::fs::atomic_write`].
//! - Nothing here overwrites or deletes a file it did not create. Imports never replace an existing file, and
//!   opening a project only deletes leftovers whose names only this app uses.
//! - Everything that writes needs a [`ProjectFolder`], and having one means holding the project's lock.

mod folder;
mod format;
mod import;
mod lock;
mod media_check;
mod migrate;

pub use folder::{
    Backup, FileStamp, FolderError, ImportMode, PROJECT_FILE, ProjectFileState, ProjectFolder,
    SessionState, WriteProjectError, content_hash,
};
pub use format::{LoadError, LoadReport, PathError, check_rel_path, load, save_bytes};
pub use import::{
    ImportError, copy_into, hard_link_into, plan_media_name, publish_new, same_filesystem,
};
pub use lock::LOCK_FILE;
pub use media_check::{MediaState, check_media, fingerprint};
pub use migrate::MigrationError;
