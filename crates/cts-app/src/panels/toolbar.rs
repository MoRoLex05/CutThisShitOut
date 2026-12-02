//! The toolbar above the timeline: the few actions used constantly.
//!
//! Each button triggers a `win.*` action, and each action has a keyboard shortcut that the tooltip shows
//! (set in `window.rs`). Actions the editor does not implement yet are registered but disabled.

use gtk::prelude::*;

/// One toolbar entry: action name (without `win.`), icon, label, shortcut (GTK accelerator syntax).
pub struct Entry {
    pub action: &'static str,
    pub icon: &'static str,
    pub label: &'static str,
    pub accel: &'static str,
    pub tooltip: &'static str,
}

/// Left-hand group. Order is the order on screen.
pub const EDIT_ENTRIES: [Entry; 5] = [
    Entry {
        action: "split",
        icon: "edit-cut-symbolic",
        label: "Split",
        accel: "s",
        tooltip: "Split at playhead",
    },
    Entry {
        action: "delete",
        icon: "edit-delete-symbolic",
        label: "Delete",
        accel: "Delete",
        tooltip: "Delete selection",
    },
    Entry {
        action: "detach-audio",
        icon: "audio-volume-muted-symbolic",
        label: "Detach audio",
        accel: "<Control><Shift>d",
        tooltip: "Detach audio from the clip",
    },
    Entry {
        action: "undo",
        icon: "edit-undo-symbolic",
        label: "Undo",
        accel: "<Control>z",
        tooltip: "Undo",
    },
    Entry {
        action: "redo",
        icon: "edit-redo-symbolic",
        label: "Redo",
        accel: "<Control><Shift>z",
        tooltip: "Redo",
    },
];

/// The snap toggle (a stateful boolean action, on by default).
pub const SNAP: Entry = Entry {
    action: "snap",
    icon: "snap-symbolic",
    label: "Snap",
    accel: "n",
    tooltip: "Snap to clip edges",
};

/// Right-hand button.
pub const EXPORT: Entry = Entry {
    action: "export",
    icon: "document-send-symbolic",
    label: "Export",
    accel: "<Control>e",
    tooltip: "Export the video",
};

fn tooltip_with_shortcut(entry: &Entry) -> String {
    match gtk::accelerator_parse(entry.accel) {
        Some((key, mods)) => format!(
            "{} ({})",
            entry.tooltip,
            gtk::accelerator_get_label(key, mods)
        ),
        None => entry.tooltip.to_string(),
    }
}

fn content(entry: &Entry) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.append(&gtk::Image::from_icon_name(entry.icon));
    row.append(&gtk::Label::new(Some(entry.label)));
    row
}

/// Builds the toolbar.
pub fn build() -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    bar.add_css_class("toolbar-row");

    for entry in &EDIT_ENTRIES {
        let button = gtk::Button::new();
        button.set_child(Some(&content(entry)));
        button.set_action_name(Some(&format!("win.{}", entry.action)));
        button.set_tooltip_text(Some(&tooltip_with_shortcut(entry)));
        bar.append(&button);
    }

    let snap = gtk::ToggleButton::new();
    snap.set_child(Some(&content(&SNAP)));
    snap.set_action_name(Some("win.snap"));
    snap.set_tooltip_text(Some(&tooltip_with_shortcut(&SNAP)));
    bar.append(&snap);

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    bar.append(&spacer);

    let export = gtk::Button::new();
    export.set_child(Some(&content(&EXPORT)));
    export.add_css_class("suggested");
    export.set_action_name(Some("win.export"));
    export.set_tooltip_text(Some(&tooltip_with_shortcut(&EXPORT)));
    bar.append(&export);
    bar
}
