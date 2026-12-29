//! File names in the output folder, the temporary folder of a running export, and giving a finished file its
//! real name.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use cts_core::file::{ImportError, publish_new};

use super::preset::Preset;

/// Longest file name in bytes that leaves room for the rest of the name on every Linux filesystem (255).
const MAX_PROJECT_NAME: usize = 200;

/// The first free name for an export: `Holiday - 1080p.mp4`, then `Holiday - 1080p (2).mp4` and so on.
pub fn output_path(out_dir: &Path, project_name: &str, preset: Preset) -> PathBuf {
    let mut number = 1;
    loop {
        let path = numbered(out_dir, project_name, preset, number);
        // Not `exists()`: a broken symlink occupies the name too. Other errors show up when writing.
        if fs::symlink_metadata(&path).is_err() || number == u32::MAX {
            return path;
        }
        number += 1;
    }
}

fn numbered(out_dir: &Path, project_name: &str, preset: Preset, number: u32) -> PathBuf {
    let name = clean(project_name);
    let (label, extension) = (preset.file_label(), preset.extension());
    out_dir.join(match number {
        1 => format!("{name} - {label}.{extension}"),
        _ => format!("{name} - {label} ({number}).{extension}"),
    })
}

/// A project name as part of a file name: no `/` or control characters, not hidden, not empty, not too long.
fn clean(name: &str) -> String {
    let mut clean: String = name
        .trim()
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .collect();
    if clean.starts_with('.') {
        clean.replace_range(..1, "_");
    }
    let mut end = clean.len().min(MAX_PROJECT_NAME);
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    clean.truncate(end);
    if clean.is_empty() {
        "Untitled".to_owned()
    } else {
        clean
    }
}

/// Moves the finished `file` to a free name in `out_dir` and returns it. Never replaces a file, not even one
/// that appeared a moment ago.
pub(super) fn publish(
    file: &Path,
    out_dir: &Path,
    project_name: &str,
    preset: Preset,
) -> io::Result<PathBuf> {
    File::open(file)?.sync_all()?;
    loop {
        let path = output_path(out_dir, project_name, preset);
        match publish_new(file, &path) {
            Ok(()) => {
                // It can still be a second name of the finished file.
                let _ = fs::remove_file(file);
                return Ok(path);
            }
            // Someone took the name after we looked.
            Err(ImportError::DestinationExists(_)) => {}
            Err(ImportError::Io(err)) => return Err(err),
            Err(err) => return Err(io::Error::other(err)),
        }
    }
}

/// The file in a [`WorkDir`] whose lock (`flock`) is held as long as the export runs. The system releases it
/// when the program dies, which is how the next export recognises an abandoned folder.
const LOCK_FILE: &str = "cts-export.lock";
/// Its name until it is locked, so that nobody ever sees an unlocked [`LOCK_FILE`] of a running export.
const NEW_LOCK_FILE: &str = "cts-export.lock.new";

/// A folder of our own inside the output folder, so that the finished file only has to be renamed. Deleted
/// with everything in it when dropped, or by the next export if the program was killed.
pub(super) struct WorkDir {
    path: PathBuf,
    /// Keeps the lock. `None` if the filesystem has no locks; such a folder is never cleaned up by others.
    _lock: Option<File>,
}

impl WorkDir {
    /// Creates the output folder as well, if needed.
    pub(super) fn create(out_dir: &Path) -> io::Result<WorkDir> {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        fs::create_dir_all(out_dir)?;
        remove_abandoned(out_dir);
        loop {
            let number = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = out_dir.join(work_dir_name(std::process::id(), number));
            // Fails if the name exists, so this never adopts a folder that isn't ours.
            match fs::create_dir(&path) {
                Ok(()) => {
                    let _lock = lock_new(&path).ok();
                    return Ok(WorkDir { path, _lock });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
    }

    pub(super) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        remove_work_dir(&self.path);
    }
}

fn work_dir_name(process: u32, number: u32) -> String {
    format!("cts-export-{process}-{number}.tmp")
}

/// True for exactly the names [`work_dir_name`] makes.
fn is_work_dir_name(name: &str) -> bool {
    let numbers = name
        .strip_prefix("cts-export-")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .and_then(|rest| rest.split_once('-'));
    let Some((process, number)) = numbers else {
        return false;
    };
    match (process.parse(), number.parse()) {
        // Making the name again rules out other spellings, such as `+7` or `007`.
        (Ok(process), Ok(number)) => work_dir_name(process, number) == name,
        _ => false,
    }
}

/// Creates and locks the lock file of the new folder `work_dir`.
fn lock_new(work_dir: &Path) -> io::Result<File> {
    let new = work_dir.join(NEW_LOCK_FILE);
    let file = File::create_new(&new)?;
    file.try_lock()?;
    fs::rename(&new, work_dir.join(LOCK_FILE))?;
    Ok(file)
}

/// Deletes the folders that killed exports left in `out_dir`. This is the user's folder: whatever isn't
/// certainly ours and abandoned stays, and so does anything that can't be read or deleted.
fn remove_abandoned(out_dir: &Path) {
    let Ok(entries) = fs::read_dir(out_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let has_our_name = entry.file_name().to_str().is_some_and(is_work_dir_name);
        // The type of the entry itself: a symlink to a folder is not a folder.
        if !has_our_name || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        if let Some(_lock) = lock_abandoned(&path) {
            remove_work_dir(&path);
        }
    }
}

/// The lock of an abandoned work folder. `None` if its export still runs or it may not be ours.
fn lock_abandoned(work_dir: &Path) -> Option<File> {
    // We only ever put plain files in there.
    for entry in fs::read_dir(work_dir).ok()? {
        if !entry.ok()?.file_type().ok()?.is_file() {
            return None;
        }
    }
    let path = work_dir.join(LOCK_FILE);
    let there = fs::symlink_metadata(&path).ok()?;
    if !there.is_file() || there.len() != 0 {
        return None;
    }
    let file = File::open(&path).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Deletes the lock file last, so that a folder that is only half deleted is still recognised.
fn remove_work_dir(path: &Path) {
    for entry in fs::read_dir(path).into_iter().flatten().flatten() {
        if entry.file_name() != LOCK_FILE {
            let _ = fs::remove_file(entry.path());
        }
    }
    let _ = fs::remove_dir_all(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_names_become_file_names() {
        assert_eq!(clean("Holiday 2026"), "Holiday 2026");
        assert_eq!(clean("../../etc/a\nb"), "_._.._etc_a_b");
        assert_eq!(clean("  "), "Untitled");
        assert_eq!(clean(".."), "_.");
        assert_eq!(clean(&"ä".repeat(300)).len(), MAX_PROJECT_NAME);
        let longest = numbered(
            Path::new("/x"),
            &"a".repeat(999),
            Preset::Mp4Original,
            u32::MAX,
        );
        assert!(longest.file_name().unwrap().len() <= 255);
    }

    /// An empty folder for one test.
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cts-export-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        dir
    }

    /// A folder like a killed export leaves it: with a lock file that nobody has locked.
    fn abandoned(path: &Path) {
        fs::create_dir(path).unwrap();
        fs::write(path.join(LOCK_FILE), "").unwrap();
        fs::write(path.join("video.mp4"), "half a video").unwrap();
    }

    #[test]
    fn abandoned_work_folders_are_removed_and_live_ones_kept() {
        let out = test_dir("abandoned");
        let live = WorkDir::create(&out).unwrap();
        fs::write(live.file("video.mp4"), "x").unwrap();
        assert!(live.path.join(LOCK_FILE).is_file());
        assert!(!live.path.join(NEW_LOCK_FILE).exists());
        let stale = out.join("cts-export-4000000000-3.tmp");
        abandoned(&stale);

        let next = WorkDir::create(&out).unwrap();
        assert!(!stale.exists());
        assert!(live.file("video.mp4").is_file());
        assert!(next.path.is_dir());

        // Its lock released, but not deleted: what the end of a killed program leaves.
        let mut live = live;
        live._lock = None;
        remove_abandoned(&out);
        assert!(!live.path.exists());
        assert!(next.path.is_dir());
        drop((live, next));
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn everything_that_may_not_be_ours_is_kept() {
        let out = test_dir("lookalikes");
        let no_lock = out.join("cts-export-4000000000-1.tmp");
        fs::create_dir(&no_lock).unwrap();
        fs::write(no_lock.join("holiday.mp4"), "x").unwrap();
        // Its export was about to lock it.
        let starting = out.join("cts-export-4000000000-2.tmp");
        fs::create_dir(&starting).unwrap();
        fs::write(starting.join(NEW_LOCK_FILE), "").unwrap();
        let with_folder = out.join("cts-export-4000000000-3.tmp");
        abandoned(&with_folder);
        fs::create_dir(with_folder.join("photos")).unwrap();
        let foreign_lock = out.join("cts-export-4000000000-4.tmp");
        abandoned(&foreign_lock);
        fs::write(foreign_lock.join(LOCK_FILE), "text").unwrap();
        let other_name = out.join("cts-export-4000000000-05.tmp");
        abandoned(&other_name);

        // A symlink with our name, to a folder that looks abandoned.
        let target = test_dir("symlink-target").join("folder");
        abandoned(&target);
        let link = out.join("cts-export-4000000000-6.tmp");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // A folder whose lock file is a symlink.
        let linked_lock = out.join("cts-export-4000000000-7.tmp");
        fs::create_dir(&linked_lock).unwrap();
        std::os::unix::fs::symlink(target.join(LOCK_FILE), linked_lock.join(LOCK_FILE)).unwrap();
        let file = out.join("cts-export-4000000000-8.tmp");
        fs::write(&file, "x").unwrap();

        drop(WorkDir::create(&out).unwrap());
        for path in [
            &no_lock.join("holiday.mp4"),
            &starting,
            &with_folder.join("video.mp4"),
            &foreign_lock.join("video.mp4"),
            &other_name.join("video.mp4"),
            &link.join("video.mp4"),
            &target.join("video.mp4"),
            &linked_lock,
            &file,
        ] {
            assert!(path.exists(), "{}", path.display());
        }
        fs::remove_dir_all(&out).unwrap();
        fs::remove_dir_all(target.parent().unwrap()).unwrap();
    }

    #[test]
    fn work_folder_names_are_matched_exactly() {
        assert!(is_work_dir_name(&work_dir_name(1234, 0)));
        for name in [
            "cts-export-1-2.tmp.mp4",
            "my cts-export-1-2.tmp",
            "cts-export-1.tmp",
            "cts-export-1-2-3.tmp",
            "cts-export-01-2.tmp",
            "cts-export-1-+2.tmp",
            "cts-export-x-2.tmp",
            "cts-export-99999999999-2.tmp",
            "cts-export--.tmp",
        ] {
            assert!(!is_work_dir_name(name), "{name}");
        }
    }

    #[test]
    fn publishing_numbers_and_never_replaces() {
        let out = std::env::temp_dir().join(format!("cts-export-naming-{}", std::process::id()));
        let work = WorkDir::create(&out).unwrap();
        let expect = ["a - meme.gif", "a - meme (2).gif", "a - meme (3).gif"];
        for (number, name) in expect.into_iter().enumerate() {
            let file = work.file("x");
            fs::write(&file, number.to_string()).unwrap();
            let path = publish(&file, &out, "a", Preset::MemeGif).unwrap();
            assert_eq!(path, out.join(name));
        }
        for (number, name) in expect.into_iter().enumerate() {
            assert_eq!(
                fs::read(out.join(name)).unwrap(),
                number.to_string().as_bytes()
            );
        }
        drop(work);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 3);
        fs::remove_dir_all(&out).unwrap();
    }
}
