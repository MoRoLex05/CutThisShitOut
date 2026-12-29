//! List or cards, remembered between starts (`state_dir()/browser-view`), like the recent projects.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use cts_core::fs::atomic_write;

use crate::paths;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    List,
    #[default]
    Cards,
}

impl View {
    /// In the file, and as the target of the `win.browser-view` action.
    pub fn name(self) -> &'static str {
        match self {
            View::List => "list",
            View::Cards => "cards",
        }
    }

    /// Anything unknown is the default.
    pub fn from_name(name: &str) -> View {
        if name == View::List.name() {
            View::List
        } else {
            View::default()
        }
    }
}

pub fn file() -> PathBuf {
    paths::state_dir().join("browser-view")
}

/// A missing or broken file gives the default. Reads the disk: not for the UI thread.
pub fn load(file: &Path) -> View {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    View::from_name(text.trim())
}

/// Writes to the disk: not for the UI thread.
pub fn save(file: &Path, view: View) -> io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    atomic_write(file, view.name().as_bytes())
}

/// Saves the choices one after the other, so that the last one stays. Cloning gives another handle.
#[derive(Clone, Default)]
pub struct Remember {
    latest: Arc<Mutex<View>>,
    writing: Arc<Mutex<()>>,
}

impl Remember {
    /// Returns at once. The returned function writes the latest choice: not for the UI thread.
    pub fn choose(&self, view: View, file: PathBuf) -> impl FnOnce() -> io::Result<()> + use<> {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = view;
        let this = self.clone();
        move || {
            let _turn = this.writing.lock().unwrap_or_else(PoisonError::into_inner);
            let latest = *this.latest.lock().unwrap_or_else(PoisonError::into_inner);
            save(&file, latest)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::TestDir;

    #[test]
    fn the_last_choice_stays_however_the_writes_are_ordered() {
        let dir = TestDir::new();
        let file = dir.path().join("browser-view");
        let remember = Remember::default();
        let first = remember.choose(View::List, file.clone());
        let second = remember.choose(View::Cards, file.clone());
        second().unwrap();
        first().unwrap();
        assert_eq!(load(&file), View::Cards);
    }

    #[test]
    fn the_view_is_remembered_and_a_bad_file_gives_the_default() {
        let dir = TestDir::new();
        let file = dir.path().join("state/browser-view");
        assert_eq!(load(&file), View::Cards);
        for view in [View::List, View::Cards] {
            save(&file, view).unwrap();
            assert_eq!(load(&file), view);
        }
        std::fs::write(&file, [0xff, 0x00]).unwrap();
        assert_eq!(load(&file), View::Cards);
        std::fs::write(&file, "grid").unwrap();
        assert_eq!(load(&file), View::Cards);
    }
}
