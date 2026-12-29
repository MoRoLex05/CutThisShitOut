//! Bringing files into the project. The work is done in `app::imports` and `app::media_status`; this is the UI.

mod bar;
pub mod drop;
mod list;

pub use drop::MediaDrag;

use crate::app::{App, AppAction};
use crate::window::Ui;

pub fn install(app: &App, ui: &Ui) {
    let importer = app.clone();
    ui.browser.connect_import_requested(move |files| {
        importer.dispatch(AppAction::Import {
            paths: files.to_vec(),
            place_at: None,
        });
    });
    bar::install(app, ui);
    let list = list::install(app, ui);
    drop::install(app, &ui.media_panel, &list);
}
