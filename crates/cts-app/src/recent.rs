//! The list of recently opened projects (`state_dir()/recent.json`).

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};

use cts_core::file::PROJECT_FILE;
use cts_core::fs::atomic_write;
use gtk::gio;

use crate::app::{App, Phase, UiUpdate};
use crate::paths;
use crate::window::Ui;

/// How many projects are remembered.
const LIMIT: usize = 10;

pub fn file() -> PathBuf {
    paths::state_dir().join("recent.json")
}

/// Everything in the file, newest first. A missing or broken file gives an empty list.
fn read(file: &Path) -> Vec<PathBuf> {
    std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<PathBuf>>(&bytes).ok())
        .unwrap_or_default()
}

/// Whether there is a project in this folder. Reads the disk: not for the UI thread.
pub fn is_project(folder: &Path) -> bool {
    folder.join(PROJECT_FILE).is_file()
}

/// The recent projects that still exist. Reads the disk: not for the UI thread.
pub fn load(file: &Path) -> Vec<PathBuf> {
    let mut list = read(file);
    list.retain(|folder| is_project(folder));
    list.truncate(LIMIT);
    list
}

/// Puts a project at the front of the list. Folders that are gone for now stay in the file, in case their
/// drive comes back.
pub fn add(file: &Path, project: &Path) -> io::Result<()> {
    let mut list = read(file);
    list.retain(|folder| folder != project);
    list.insert(0, project.to_owned());
    list.truncate(LIMIT);
    let bytes = serde_json::to_vec_pretty(&list)?; // Fails for a path that isn't UTF-8.
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    atomic_write(file, &bytes)
}

pub fn install(app: &App, _ui: &Ui) {
    let last: RefCell<Option<PathBuf>> = RefCell::default();
    app.subscribe(&[UiUpdate::Phase], move |app| {
        let open = app.with_state(|s| {
            let project = s.project.as_ref().filter(|_| s.phase() == Phase::Open);
            project.map(|p| p.folder.path().to_owned())
        });
        if *last.borrow() == open {
            return;
        }
        last.replace(open.clone());
        if let Some(folder) = open {
            // Lost history is not worth a message.
            drop(gio::spawn_blocking(move || {
                if let Err(err) = add(&file(), &folder) {
                    eprintln!("cannot remember the project: {err}");
                }
            }));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::TestDir;

    fn project(dir: &Path, name: &str) -> PathBuf {
        let folder = dir.join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(PROJECT_FILE), b"{}").unwrap();
        folder
    }

    #[test]
    fn newest_first_without_doubles() {
        let dir = TestDir::new();
        let file = dir.path().join("state/recent.json");
        let (a, b) = (project(dir.path(), "a"), project(dir.path(), "b"));
        for folder in [&a, &b, &a] {
            add(&file, folder).unwrap();
        }
        assert_eq!(load(&file), [a, b]);
    }

    #[test]
    fn folders_that_are_gone_are_skipped_but_kept() {
        let dir = TestDir::new();
        let file = dir.path().join("recent.json");
        let (a, b) = (project(dir.path(), "a"), project(dir.path(), "b"));
        add(&file, &a).unwrap();
        add(&file, &b).unwrap();
        std::fs::rename(&a, dir.path().join("away")).unwrap();
        assert_eq!(load(&file), std::slice::from_ref(&b));
        std::fs::rename(dir.path().join("away"), &a).unwrap();
        assert_eq!(load(&file), [b, a]);
    }

    #[test]
    fn a_broken_or_missing_file_is_an_empty_list() {
        let dir = TestDir::new();
        let file = dir.path().join("recent.json");
        assert!(load(&file).is_empty());
        std::fs::write(&file, b"{ not json").unwrap();
        assert!(load(&file).is_empty());
        let a = project(dir.path(), "a");
        add(&file, &a).unwrap();
        assert_eq!(load(&file), [a]);
    }

    #[test]
    fn the_list_is_limited() {
        let dir = TestDir::new();
        let file = dir.path().join("recent.json");
        for i in 0..LIMIT + 3 {
            add(&file, &project(dir.path(), &i.to_string())).unwrap();
        }
        let list = load(&file);
        assert_eq!(list.len(), LIMIT);
        assert_eq!(list[0], dir.path().join((LIMIT + 2).to_string()));
    }
}
