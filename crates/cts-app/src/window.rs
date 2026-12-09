//! The main window: icon bar | media panel | preview | right panel, then toolbar and timeline below.

use gtk::gio;
use gtk::prelude::*;

use crate::panels::{icon_bar, media_panel, right, toolbar};
use crate::widgets::inline_bar::InlineBar;

/// Window actions. Only `snap` does something yet; the rest wait for the editing tasks (A8) and are
/// disabled so the buttons show as "not available" instead of silently doing nothing.
fn install_actions(window: &gtk::ApplicationWindow, app: &gtk::Application) {
    let all = toolbar::EDIT_ENTRIES
        .iter()
        .chain([&toolbar::SNAP, &toolbar::EXPORT]);
    for entry in all {
        app.set_accels_for_action(&format!("win.{}", entry.action), &[entry.accel]);
    }

    for entry in toolbar::EDIT_ENTRIES.iter().chain([&toolbar::EXPORT]) {
        let action = gio::SimpleAction::new(entry.action, None);
        action.set_enabled(false);
        window.add_action(&action);
    }

    // Snap is on by default; the toggle flips the stored state.
    let snap = gio::SimpleAction::new_stateful("snap", None, &true.to_variant());
    snap.connect_activate(|action, _| {
        let on: bool = action.state().and_then(|s| s.get()).unwrap_or(true);
        action.set_state(&(!on).to_variant());
    });
    window.add_action(&snap);
}

/// Builds and shows the main window. `demo` adds an `InlineBar` example.
pub fn build(app: &gtk::Application, demo: bool) -> gtk::ApplicationWindow {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("CutThisShitOut")
        .default_width(1280)
        .default_height(720)
        .build();
    install_actions(&window, app);

    let media = media_panel::build();

    let preview = gtk::Label::new(Some("Preview"));
    preview.add_css_class("placeholder");
    preview.add_css_class("preview-area");
    preview.set_hexpand(true);
    preview.set_vexpand(true);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    media.root.set_hexpand(false);
    let right = right::build();
    right.set_hexpand(false);
    top.append(&icon_bar::build());
    top.append(&media.root);
    top.append(&preview);
    top.append(&right);

    let timeline = gtk::Label::new(Some("Timeline"));
    timeline.add_css_class("placeholder");
    timeline.add_css_class("timeline-area");
    timeline.set_vexpand(true);
    timeline.set_hexpand(true);

    let bottom = gtk::Box::new(gtk::Orientation::Vertical, 0);
    bottom.append(&toolbar::build());
    bottom.append(&timeline);

    let paned = gtk::Paned::new(gtk::Orientation::Vertical);
    paned.set_start_child(Some(&top));
    paned.set_end_child(Some(&bottom));
    paned.set_resize_start_child(true);
    paned.set_shrink_start_child(false);
    paned.set_resize_end_child(true);
    paned.set_shrink_end_child(false);
    paned.set_position(440);
    top.set_size_request(-1, 300);
    bottom.set_size_request(-1, 180);

    window.set_child(Some(&paned));

    if demo {
        let bar = InlineBar::new("Copy the files into the project, or link them?")
            .checkbox("Remember my choice")
            .with_progress()
            .button("Copy", || {})
            .button("Link", || {});
        bar.set_progress(0.4);
        media.bar_slot.append(bar.widget());
    }

    window.present();
    window
}
