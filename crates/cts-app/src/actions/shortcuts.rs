//! The keyboard shortcuts of the editing actions. While a text field has the focus they are switched off, so
//! that S, M, N, Delete and Ctrl+Z type and edit text as usual.

use gtk::prelude::*;

use crate::app::App;
use crate::panels::toolbar;
use crate::window::Ui;

/// Shortcuts of actions that have no toolbar button.
pub(super) const MUTE: &str = "m";
pub(super) const CONTEXT_MENU: [&str; 2] = ["Menu", "<Shift>F10"];

/// Every action handled here, with its accelerators. Space and the arrows belong to the transport controls,
/// Ctrl+E to the export panel.
fn shortcuts() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut all: Vec<(&str, Vec<&str>)> = toolbar::EDIT_ENTRIES
        .iter()
        .chain([&toolbar::SNAP])
        .map(|entry| (entry.action, vec![entry.accel]))
        .collect();
    all.push(("mute", vec![MUTE]));
    all.push(("context-menu", CONTEXT_MENU.to_vec()));
    all
}

fn apply(app: &gtk::Application, on: bool) {
    for (action, accels) in shortcuts() {
        let accels = if on { accels } else { Vec::new() };
        app.set_accels_for_action(&format!("win.{action}"), &accels);
    }
}

/// Entries, spin buttons and text views.
fn takes_text(widget: &gtk::Widget) -> bool {
    widget.is::<gtk::Editable>() || widget.is::<gtk::TextView>()
}

pub fn install(_app: &App, ui: &Ui) {
    apply(&ui.gtk_app, true);
    let gtk_app = ui.gtk_app.clone();
    ui.window.connect_focus_widget_notify(move |window| {
        let typing = GtkWindowExt::focus(window).is_some_and(|w| takes_text(&w));
        apply(&gtk_app, !typing);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_unique_and_leave_the_transport_and_export_keys_alone() {
        let accels: Vec<&str> = shortcuts().into_iter().flat_map(|(_, a)| a).collect();
        let unique: std::collections::HashSet<_> = accels.iter().collect();
        assert_eq!(unique.len(), accels.len());
        for taken in ["space", "Left", "Right", "<Control>e"] {
            assert!(!accels.contains(&taken));
        }
    }
}
