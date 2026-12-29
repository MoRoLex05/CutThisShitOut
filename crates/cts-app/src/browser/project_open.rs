//! Project folders in the file browser: telling them apart, and opening one on double click.

use std::path::Path;

use cts_core::file::PROJECT_FILE;
use gtk::prelude::*;
use gtk::{gio, glib};

use crate::app::{App, AppAction};
use crate::window::Ui;

/// Whether this folder holds a project. Asks the disk without blocking.
pub async fn is_project(dir: &Path) -> bool {
    gio::File::for_path(dir.join(PROJECT_FILE))
        .query_info_future(
            "standard::type",
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await
        .is_ok_and(|info| info.file_type() == gio::FileType::Regular)
}

pub fn install(app: &App, ui: &Ui) {
    let app = app.clone();
    ui.browser.connect_project_requested(move |dir| {
        app.dispatch(AppAction::OpenProject(dir));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::TestDir;

    #[test]
    fn only_folders_with_a_project_file() {
        let dir = TestDir::new();
        let ask = |path: &Path| glib::MainContext::new().block_on(is_project(path));
        assert!(!ask(dir.path()));
        std::fs::create_dir(dir.path().join(PROJECT_FILE)).unwrap();
        assert!(!ask(dir.path()), "a folder of that name");
        std::fs::remove_dir(dir.path().join(PROJECT_FILE)).unwrap();
        std::fs::write(dir.path().join(PROJECT_FILE), b"{}").unwrap();
        assert!(ask(dir.path()));
    }
}
