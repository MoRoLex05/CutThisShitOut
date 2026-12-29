//! Keeps the timeline widget in step with the state. The playhead only while it stands still.

use std::cell::Cell;
use std::sync::Arc;

use cts_core::model::Project;

use super::hit::DEFAULT_ZOOM;
use crate::app::{App, AppAction, Phase, UiUpdate};
use crate::window::Ui;

pub fn install(app: &App, ui: &Ui) {
    let timeline = ui.timeline.clone();
    app.subscribe(&[UiUpdate::Project], move |app| {
        let project = app.with_state(|s| s.content_arc());
        timeline.set_project(project.unwrap_or_else(|| Arc::new(Project::new(""))));
    });

    let timeline = ui.timeline.clone();
    app.subscribe(&[UiUpdate::Selection], move |app| {
        timeline.set_selection(app.with_state(|s| s.selection.clone()));
    });

    let timeline = ui.timeline.clone();
    app.subscribe(&[UiUpdate::Playhead], move |app| {
        timeline.set_playhead(app.with_state(|s| s.playhead));
    });

    let timeline = ui.timeline.clone();
    app.subscribe(&[UiUpdate::MediaStatus, UiUpdate::Project], move |app| {
        let missing = app.with_state(|s| s.missing_media());
        timeline.set_missing_media(missing.into_iter().map(|(id, _)| id).collect());
    });

    // Zoom and scroll as they were when the project was closed.
    let timeline = ui.timeline.clone();
    let was_open = Cell::new(false);
    app.subscribe(&[UiUpdate::Phase], move |app| {
        let is_open = app.with_state(|s| matches!(s.phase(), Phase::Open | Phase::Closing));
        if is_open && !was_open.replace(is_open) {
            let view = app.with_state(|s| s.session().map(|v| (v.zoom, v.scroll)));
            if let Some((zoom, scroll)) = view {
                timeline.set_zoom(zoom.unwrap_or(DEFAULT_ZOOM));
                timeline.set_scroll(scroll);
            }
        }
        was_open.set(is_open);
    });
    let app = app.clone();
    ui.timeline.connect_view_changed(move |timeline| {
        app.dispatch(AppAction::SetView {
            zoom: timeline.zoom(),
            scroll: timeline.scroll(),
        });
    });
}
