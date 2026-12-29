//! The preview area in `ui.preview_slot`: the picture, a card over it when the file is missing, and the controls.

mod paintable;
#[cfg(test)]
mod perf_tests;
mod presenter;
#[cfg(test)]
mod tests;
mod transport;

use std::cell::Cell;
use std::rc::Rc;

use cts_core::model::ClipContent;
use cts_core::time::Time;
use gtk::prelude::*;

use crate::app::{App, AppState, MediaStatus, UiUpdate};
use crate::playhead_sync::while_playing;
use crate::window::Ui;

pub use presenter::on_screen_at;

pub fn install(app: &App, ui: &Ui) {
    let picture = gtk::Picture::new();
    picture.set_content_fit(gtk::ContentFit::Contain);
    picture.set_can_shrink(true);
    // Takes no input, so that nothing changes when a frame appears.
    picture.set_can_target(false);

    // Draws nothing. It gives the overlay its size and reports changes of it.
    let area = gtk::DrawingArea::new();
    area.set_size_request(160, 90);
    area.set_hexpand(true);
    area.set_vexpand(true);
    presenter::report_size(app, &area);

    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&area));
    overlay.add_overlay(&picture);
    overlay.add_overlay(&missing_card(app));
    ui.preview_slot.append(&overlay);

    transport::install(app, ui);
    presenter::install(app, &picture);
}

/// Says which file is missing while the playhead is on a clip of it. The engine draws a crossed-out card below.
fn missing_card(app: &App) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    card.add_css_class("missing-card");
    card.set_halign(gtk::Align::Center);
    card.set_valign(gtk::Align::Center);
    card.set_can_target(false);
    let title = gtk::Label::new(None);
    title.add_css_class("panel-title");
    let name = gtk::Label::new(None);
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    name.set_max_width_chars(40);
    card.append(&title);
    card.append(&name);

    let any_missing = Rc::new(Cell::new(false));
    let show = {
        let (card, any_missing) = (card.clone(), Rc::clone(&any_missing));
        move |app: &App, time: Time| {
            let missing = any_missing
                .get()
                .then(|| app.with_state(|s| missing_at(s, time)))
                .flatten();
            if let Some((status, file)) = &missing {
                title.set_text(match status {
                    MediaStatus::Changed => "File was replaced by a different one",
                    _ => "File is missing",
                });
                name.set_text(file);
            }
            card.set_visible(missing.is_some());
        }
    };
    let update = show.clone();
    let changes = [
        UiUpdate::Project,
        UiUpdate::MediaStatus,
        UiUpdate::Playhead,
        UiUpdate::Playback,
    ];
    app.subscribe(&changes, move |app| {
        any_missing.set(app.with_state(|s| !s.missing_media().is_empty()));
        update(app, app.with_state(AppState::position));
    });
    while_playing(app, &card, show);
    card
}

/// The file of the picture at `time`, if it can't be played because it is missing or was replaced.
fn missing_at(state: &AppState, time: Time) -> Option<(MediaStatus, String)> {
    let top = state
        .sequence()?
        .active_at(time)
        .into_iter()
        .rfind(|item| matches!(item.content, ClipContent::Visual { .. }))?;
    let media = top.media()?;
    let status = state.media_status(media)?;
    let is_missing = matches!(status, MediaStatus::Missing | MediaStatus::Changed);
    let name = state.content()?.media.get(&media)?.name.clone();
    is_missing.then_some((status, name))
}
