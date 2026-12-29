//! The bar that says how to install ffmpeg.

use std::cell::Cell;

use gtk::prelude::*;

use crate::app::{App, AppAction, UiUpdate};
use crate::widgets::inline_bar::InlineBar;
use crate::window::Ui;

pub fn install(app: &App, ui: &Ui) {
    let again = app.clone();
    let bar = InlineBar::new(
        "Exporting needs the ffmpeg program. Install it with: sudo pacman -S ffmpeg",
    )
    .button("Check again", move || {
        again.dispatch(AppAction::CheckFfmpeg)
    });
    bar.widget().add_css_class("warning");
    bar.dismiss();
    ui.timeline_bars.append(bar.widget());

    // Only on a change, so that a closed bar stays closed.
    let last = Cell::new(None);
    app.subscribe(&[UiUpdate::Tools], move |app| {
        let available = app.with_state(|s| s.ffmpeg_available);
        if last.replace(available) == available {
            return;
        }
        if available == Some(false) {
            bar.show();
        } else {
            bar.dismiss();
        }
    });
}
