//! Left icon bar. Only "Media" works in the MVP; the rest are visible but disabled.

use gtk::prelude::*;

/// (icon name from the Adwaita icon theme, label, active in the MVP)
const ENTRIES: [(&str, &str, bool); 5] = [
    ("video-x-generic-symbolic", "Media", true),
    ("insert-text-symbolic", "Text", false),
    ("emoji-people-symbolic", "Stickers and GIFs", false),
    ("audio-x-generic-symbolic", "Music", false),
    ("media-playlist-shuffle-symbolic", "Transitions", false),
];

/// Builds the icon bar.
pub fn build() -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Vertical, 4);
    bar.add_css_class("icon-bar");

    for (icon, label, active) in ENTRIES {
        let button = gtk::Button::from_icon_name(icon);
        button.add_css_class("icon-bar-button");
        if active {
            button.add_css_class("active");
            button.set_tooltip_text(Some(label));
        } else {
            button.set_sensitive(false);
            button.set_tooltip_text(Some(&format!("{label}: coming later")));
        }
        bar.append(&button);
    }
    bar
}
