//! The "copy or link?" bar in `ui.media_bars` (ADR 0004). It never blocks anything: the files are already in the
//! project and can be used while it is open.

use cts_core::file::ImportMode;
use gtk::prelude::*;

use crate::app::{App, AppAction, PendingImports, UiUpdate};
use crate::widgets::inline_bar::InlineBar;
use crate::window::Ui;

const LINK_TIP: &str = "Alt+L. A hard link: no extra space, but a program that edits the original in place \
                        changes the project's file too";
const NO_LINK_TIP: &str = "Can't link: the file is on another drive";

fn question(pending: &PendingImports) -> String {
    match pending.files.as_slice() {
        [(_, name)] => format!("Add \"{name}\" to the project"),
        files => format!("Add {} files to the project", files.len()),
    }
}

pub fn install(app: &App, ui: &Ui) {
    let mut bar = InlineBar::new("")
        .without_close()
        .checkbox("_Remember for this project");
    bar.checkbox_widget().set_use_underline(true);
    for (label, mode) in [
        ("_Copy into project", ImportMode::Copy),
        ("_Link (no extra space)", ImportMode::Link),
    ] {
        let app = app.clone();
        let remember = bar.checkbox_widget().clone();
        bar = bar.button(label, move || {
            app.dispatch(AppAction::ChooseImportMode {
                mode,
                remember: remember.is_active(),
            });
        });
    }
    let (Some(copy), Some(link)) = (bar.button_at(0), bar.button_at(1)) else {
        return;
    };
    copy.set_use_underline(true);
    link.set_use_underline(true);
    copy.set_tooltip_text(Some("Alt+C. The project keeps its own copy"));
    bar.dismiss();
    ui.media_bars.append(bar.widget());

    app.subscribe(&[UiUpdate::Imports], move |app| {
        let pending = app.with_state(|s| s.pending_imports());
        let Some(pending) = pending else {
            bar.checkbox_widget().set_active(false);
            bar.dismiss();
            return;
        };
        bar.set_message(&question(&pending));
        link.set_sensitive(pending.can_link);
        link.set_tooltip_text(Some(if pending.can_link {
            LINK_TIP
        } else {
            NO_LINK_TIP
        }));
        bar.show();
    });
}
