//! `InlineBar`: a message bar inside the window. Never a separate window (ADR 0001).
//!
//! Built by chaining: `InlineBar::new("Copy or link?").button("Copy", || ..).checkbox("Remember")`.
//! Put `bar.widget()` at the top of a panel or above the timeline; call `dismiss()` to hide it.

#![allow(dead_code)] // set_message, checkbox_active etc. get callers in A5/A6

use gtk::prelude::*;

/// Most buttons a bar may hold.
pub const MAX_BUTTONS: usize = 3;

/// A cheap-to-clone handle (GTK widgets are reference counted).
#[derive(Clone)]
pub struct InlineBar {
    root: gtk::Box,
    buttons: gtk::Box,
    message: gtk::Label,
    checkbox: gtk::CheckButton,
    progress: gtk::ProgressBar,
}

impl InlineBar {
    /// A bar with just a message and a close button.
    pub fn new(message: &str) -> Self {
        // Layout: message and close button on top; checkbox, progress and buttons below. Stacked so
        // the bar also works in a narrow side panel.
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("inline-bar");

        let message = gtk::Label::new(Some(message));
        message.set_wrap(true);
        message.set_xalign(0.0);
        message.set_hexpand(true);
        message.set_max_width_chars(28);

        let checkbox = gtk::CheckButton::new();
        checkbox.set_visible(false);

        let progress = gtk::ProgressBar::new();
        progress.set_visible(false);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);

        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.add_css_class("flat");
        close.set_tooltip_text(Some("Dismiss"));
        close.set_valign(gtk::Align::Start);

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        top.append(&message);
        top.append(&close);

        root.append(&top);
        root.append(&checkbox);
        root.append(&progress);
        root.append(&buttons);

        let bar = Self {
            root,
            buttons,
            message,
            checkbox,
            progress,
        };
        let handle = bar.clone();
        close.connect_clicked(move |_| handle.dismiss());
        bar
    }

    /// Adds a button. Panics beyond [`MAX_BUTTONS`]: a programming error, not a runtime one.
    pub fn button(self, label: &str, on_click: impl Fn() + 'static) -> Self {
        assert!(
            self.buttons.observe_children().n_items() < MAX_BUTTONS as u32,
            "too many buttons"
        );
        let button = gtk::Button::with_label(label);
        button.connect_clicked(move |_| on_click());
        self.buttons.append(&button);
        self
    }

    /// Shows a checkbox with this label.
    pub fn checkbox(self, label: &str) -> Self {
        self.checkbox.set_label(Some(label));
        self.checkbox.set_visible(true);
        self
    }

    /// Shows a progress bar (starts empty).
    pub fn with_progress(self) -> Self {
        self.progress.set_visible(true);
        self
    }

    /// Sets the progress bar, `0.0..=1.0`.
    pub fn set_progress(&self, fraction: f64) {
        self.progress.set_fraction(fraction.clamp(0.0, 1.0));
    }

    /// Changes the message text.
    pub fn set_message(&self, message: &str) {
        self.message.set_text(message);
    }

    /// Whether the checkbox is ticked.
    pub fn checkbox_active(&self) -> bool {
        self.checkbox.is_active()
    }

    /// Hides the bar.
    pub fn dismiss(&self) {
        self.root.set_visible(false);
    }

    /// The widget to put into a layout.
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }
}
