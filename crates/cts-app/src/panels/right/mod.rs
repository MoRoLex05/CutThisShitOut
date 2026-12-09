//! Right context panel ("edit what's selected"). A stub for now; task A9 fills it.

use gtk::prelude::*;

/// Builds the empty right panel.
pub fn build() -> gtk::Box {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    panel.add_css_class("side-panel");
    panel.set_size_request(240, -1);

    let hint = gtk::Label::new(Some("Select a clip to edit it"));
    hint.add_css_class("placeholder");
    hint.set_vexpand(true);
    hint.set_wrap(true);
    panel.append(&hint);
    panel
}
