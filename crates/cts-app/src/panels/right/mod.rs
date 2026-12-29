//! Right context panel ("edit what's selected"), in `ui.right_slot`.
//!
//! Two pages: the info page shows the selected clip, or the project's settings while nothing is selected; the
//! export page is opened by the toolbar's Export button (Ctrl+E) and closed with Escape.

mod clip;
mod export;
mod project;

use gtk::prelude::*;

use crate::app::App;
use crate::window::Ui;

const INFO: &str = "info";
const EXPORT_PAGE: &str = "export";

pub fn install(app: &App, ui: &Ui) {
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    // Only the visible page decides the size.
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    ui.right_slot.append(&stack);

    let info = gtk::Box::new(gtk::Orientation::Vertical, 0);
    stack.add_named(&scrolled(&info), Some(INFO));
    project::install(app, &info);
    clip::install(app, ui, &info);
    export::install(app, ui, &stack);
}

/// A page that scrolls up and down and never makes the panel wider.
fn scrolled(content: &gtk::Box) -> gtk::ScrolledWindow {
    content.add_css_class("right-page");
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(content)
        .build()
}

fn title(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("panel-title");
    label.set_xalign(0.0);
    label
}

/// Text that wraps anywhere if it has to, so long file names stay readable in the narrow panel.
fn wrapped(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_natural_wrap_mode(gtk::NaturalWrapMode::Word);
    label.set_max_width_chars(24);
    label.set_width_chars(1);
    label
}

fn dim(text: &str) -> gtk::Label {
    let label = wrapped(text);
    label.add_css_class("placeholder");
    label
}
