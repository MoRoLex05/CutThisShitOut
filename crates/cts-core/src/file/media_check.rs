//! Recognising media files, and checking them when a project opens (ADR 0004, section 5).

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use super::folder::ProjectFolder;
use crate::id::MediaId;
use crate::model::{Fingerprint, MediaKind, MediaSource, Project, QuickHash};

/// How much of the start and of the end of a file is hashed.
const SAMPLE: u64 = 1024 * 1024;

/// The size and quick hash of a file. Takes milliseconds even for huge files.
///
/// The hash is BLAKE3 over: the size as 8 little-endian bytes, the first MiB, the last MiB. For files
/// shorter than 2 MiB these two parts overlap. Folders and special files (pipes, devices) are refused.
pub fn fingerprint(path: &Path) -> io::Result<Fingerprint> {
    // Checked before opening, because opening a pipe would wait for a writer.
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let sample = size.min(SAMPLE);
    let mut buffer = vec![0; sample as usize];

    let mut hasher = blake3::Hasher::new();
    hasher.update(&size.to_le_bytes());
    file.read_exact(&mut buffer)?;
    hasher.update(&buffer);
    file.seek(SeekFrom::Start(size - sample))?;
    file.read_exact(&mut buffer)?;
    hasher.update(&buffer);
    Ok(Fingerprint {
        size,
        quick_hash: QuickHash::from_bytes(*hasher.finalize().as_bytes()),
    })
}

/// What the disk says about one media item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaState {
    /// The file is there and is the one that was imported.
    Ok,
    /// The file is not there, or cannot be read.
    Missing,
    /// A different file is in its place.
    Changed,
    /// Not in `media/` yet, but the original at `imported_from` is still there and matches: the user hasn't
    /// chosen copy or link, or the copy was interrupted.
    PendingImport,
}

/// Checks every media file of the project, in id order. Reads up to 2 MiB per file, so call it on a
/// background thread.
///
/// Photo folders ([`MediaKind::ImageSequence`]) are only checked for existence.
pub fn check_media(project: &Project, folder: &ProjectFolder) -> Vec<(MediaId, MediaState)> {
    project
        .media
        .iter()
        .map(|(id, media)| (*id, check_one(media, folder)))
        .collect()
}

fn check_one(media: &MediaSource, folder: &ProjectFolder) -> MediaState {
    let Ok(path) = folder.resolve(&media.path) else {
        return MediaState::Missing;
    };
    let meta = match fs::metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return if original_matches(media) {
                MediaState::PendingImport
            } else {
                MediaState::Missing
            };
        }
        Err(_) => return MediaState::Missing,
    };
    if matches!(media.kind, MediaKind::ImageSequence { .. }) {
        return if meta.is_dir() {
            MediaState::Ok
        } else {
            MediaState::Changed
        };
    }
    if !meta.is_file() || meta.len() != media.fingerprint.size {
        return MediaState::Changed;
    }
    match fingerprint(&path) {
        Ok(found) if found == media.fingerprint => MediaState::Ok,
        Ok(_) => MediaState::Changed,
        Err(_) => MediaState::Missing,
    }
}

fn original_matches(media: &MediaSource) -> bool {
    media.imported_from.as_deref().is_some_and(|original| {
        let original = Path::new(original);
        original.is_absolute()
            && fs::metadata(original).is_ok_and(|meta| meta.len() == media.fingerprint.size)
            && fingerprint(original).is_ok_and(|found| found == media.fingerprint)
    })
}
