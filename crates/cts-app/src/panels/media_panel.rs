//! Left media panel: the file browser, plus the slot where inline bars appear.

use std::path::PathBuf;

use gtk::prelude::*;

use crate::browser::Browser;

/// The panel, the slot where inline bars appear at its top, and the file browser inside it.
pub struct MediaPanel {
    pub root: gtk::Box,
    pub bar_slot: gtk::Box,
    pub browser: Browser,
}

/// Builds the media panel; the browser starts in `start_dir`.
pub fn build(start_dir: PathBuf) -> MediaPanel {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("side-panel");
    root.set_size_request(300, -1);

    let title = gtk::Label::new(Some("Media"));
    title.add_css_class("panel-title");
    title.set_xalign(0.0);

    let bar_slot = gtk::Box::new(gtk::Orientation::Vertical, 6);
    bar_slot.add_css_class("bar-slot");

    let browser = Browser::new(start_dir);

    root.append(&title);
    root.append(&bar_slot);
    root.append(browser.widget());
    MediaPanel {
        root,
        bar_slot,
        browser,
    }
}
