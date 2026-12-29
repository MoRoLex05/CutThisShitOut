//! The cache files of thumbnails and waveforms: a 32-byte checksum, then the content.
//!
//! The checksum covers the format version and a key that names the source, so one comparison finds damaged files, files
//! of another source and files of an older format. All of them count as missing and are replaced.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cts_core::file::content_hash;
use cts_core::fs::atomic_write;
use cts_core::model::QuickHash;

/// Raise it when the content of the files changes: size or place of the pictures, layout of the peaks.
const FORMAT_VERSION: u8 = 1;

pub(super) type Key = [u8; 32];

fn checksum(key: &Key, content: &[u8]) -> [u8; 32] {
    content_hash(&[&[FORMAT_VERSION], &key[..], content].concat())
}

pub(super) fn read(file: &Path, key: &Key) -> Option<Vec<u8>> {
    let mut content = fs::read(file).ok()?;
    let found: [u8; 32] = *content.first_chunk()?;
    content.drain(..found.len());
    (found == checksum(key, &content)).then_some(content)
}

/// The folder must exist.
pub(super) fn write(file: &Path, key: &Key, content: &[u8]) -> io::Result<()> {
    atomic_write(file, &[&checksum(key, content), content].concat())
}

/// Whether `name` is that of a card picture (`<hash>.jpg`), or of what an interrupted [`write`] of one leaves behind.
fn is_card(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let name = name.strip_suffix(".tmp").unwrap_or(name);
    (name.strip_suffix(".jpg")).is_some_and(|hash| hash.parse::<QuickHash>().is_ok())
}

/// If the card pictures in `folder` need more than `limit` bytes, deletes the oldest until a quarter of the limit is
/// free. Returns how many bytes are left. Everything else in the folder is left alone and not counted, and so is the
/// whole folder if it is a symbolic link: it could lead to the user's own files.
pub(super) fn trim(folder: &Path, limit: u64) -> u64 {
    if !fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir()) {
        return 0;
    }
    let mut files: Vec<(SystemTime, u64, PathBuf)> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok().filter(|entry| is_card(&entry.file_name()))?;
            // Of a symbolic link itself, not of what it points to.
            let metadata = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            Some((metadata.modified().ok()?, metadata.len(), entry.path()))
        })
        .collect();
    let mut total = files.iter().map(|(_, size, _)| size).sum();
    if total > limit {
        files.sort();
        for (_, size, path) in files {
            if total <= limit / 4 * 3 {
                break;
            }
            if fs::remove_file(path).is_ok() {
                total -= size;
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::Duration;

    fn folder(name: &str) -> PathBuf {
        let name = format!("cts-pictures-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn only_the_same_source_and_undamaged_content_is_read() {
        let folder = folder("store");
        let file = folder.join("1.jpg");
        write(&file, &[1; 32], b"content").unwrap();
        assert_eq!(read(&file, &[1; 32]).unwrap(), b"content");
        assert_eq!(read(&file, &[2; 32]), None);
        let good = fs::read(&file).unwrap();
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 1;
        for bad in [&flipped[..], &good[..good.len() - 1], &good[..31], b""] {
            fs::write(&file, bad).unwrap();
            assert_eq!(read(&file, &[1; 32]), None);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    fn card_name(hash: [u8; 32]) -> String {
        format!("{}.jpg", QuickHash::from_bytes(hash))
    }

    /// 100 bytes, last changed `age` minutes ago.
    fn old_file(path: &Path, age: u64) {
        fs::write(path, [0; 100]).unwrap();
        let modified = SystemTime::now() - Duration::from_secs(age * 60);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn the_oldest_files_go_first() {
        let folder = folder("trim");
        let path = |age: u8| {
            // The last one is a leftover of an interrupted write.
            let end = if age == 9 { ".tmp" } else { "" };
            folder.join(card_name([age; 32]) + end)
        };
        for age in 0..10 {
            old_file(&path(age), age.into());
        }
        assert_eq!(trim(&folder, 1000), 1000);
        assert_eq!(trim(&folder, 800), 600);
        let left = |age: u8| path(age).exists();
        assert!((0..6).all(left) && !(6..10).any(left));
        assert_eq!(trim(&folder.join("missing"), 800), 0);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_card_pictures_are_counted_and_deleted() {
        let base = folder("foreign");
        let cards = base.join("cards");
        fs::create_dir(&cards).unwrap();
        let ours = card_name([0xab; 32]);
        let foreign = [
            "holiday.jpg".to_owned(),
            ours.to_uppercase(),
            ours[1..].to_owned(),
            format!("0{ours}"),
            ours.replace(".jpg", ".jpeg"),
            ours.replace(".jpg", ""),
            ours.replace(".jpg", ".tmp"),
            format!("{ours}.tmp.tmp"),
            format!("{ours}.bak"),
        ];
        for name in &foreign {
            old_file(&cards.join(name), 1000);
        }
        // Even under a name of ours: a folder with a file in it, and a link to a file elsewhere.
        let inner = cards.join(card_name([1; 32]));
        fs::create_dir(&inner).unwrap();
        old_file(&inner.join(&ours), 1000);
        let target = base.join("target.jpg");
        old_file(&target, 1000);
        let link = cards.join(card_name([2; 32]));
        symlink(&target, &link).unwrap();
        old_file(&cards.join(&ours), 1);

        // Reached through a link, nothing is deleted.
        let linked = base.join("linked");
        symlink(&cards, &linked).unwrap();
        assert_eq!(trim(&linked, 0), 0);
        assert!(cards.join(&ours).exists());

        assert_eq!(trim(&cards, 100), 100, "only ours counts");
        assert_eq!(trim(&cards, 0), 0);
        assert!(!cards.join(&ours).exists());
        assert!(foreign.iter().all(|name| cards.join(name).exists()));
        assert!(inner.join(&ours).exists() && target.exists());
        assert!(link.is_symlink());
        fs::remove_dir_all(base).unwrap();
    }
}
