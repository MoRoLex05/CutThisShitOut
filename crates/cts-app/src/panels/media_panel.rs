//! Left media panel. A placeholder until the file browser (later wave) arrives.

use gtk::prelude::*;

/// The panel plus the slot where inline bars appear at its top.
pub struct MediaPanel {
    pub root: gtk::Box,
    pub bar_slot: gtk::Box,
}

/// Builds the media panel.
pub fn build() -> MediaPanel {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("side-panel");
    root.set_size_request(260, -1);

    let title = gtk::Label::new(Some("Media"));
    title.add_css_class("panel-title");
    title.set_xalign(0.0);

    let bar_slot = gtk::Box::new(gtk::Orientation::Vertical, 6);
    bar_slot.add_css_class("bar-slot");

    let hint = gtk::Label::new(Some("Your files will appear here"));
    hint.add_css_class("placeholder");
    hint.set_vexpand(true);
    hint.set_wrap(true);

    root.append(&title);
    root.append(&bar_slot);
    root.append(&hint);
    MediaPanel { root, bar_slot }
}
