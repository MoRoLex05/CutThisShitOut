//! `InlineBar`: a message bar inside the window. Never a separate window (ADR 0001).
//!
//! Built by chaining: `InlineBar::new("Copy or link?").button("Copy", || ..).checkbox("Remember")`.
//! Put `bar.widget()` at the top of a panel or above the timeline; call `dismiss()` to hide it.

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
    close: gtk::Button,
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
        // A long file name must not widen the panel.
        message.set_wrap_mode(gtk::pango::WrapMode::WordChar);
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
            close,
        };
        // Weak: the button is inside `root`, so a strong handle would keep the bar alive for ever.
        let root = bar.root.downgrade();
        bar.close.connect_clicked(move |_| {
            if let Some(root) = root.upgrade() {
                root.set_visible(false);
            }
        });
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

    /// The button that was added `index`-th, for tooltips and greying out.
    pub fn button_at(&self, index: usize) -> Option<gtk::Button> {
        let mut child = self.buttons.first_child();
        for _ in 0..index {
            child = child?.next_sibling();
        }
        child?.downcast().ok()
    }

    /// The checkbox, for example to untick it.
    pub fn checkbox_widget(&self) -> &gtk::CheckButton {
        &self.checkbox
    }

    /// Shows a checkbox with this label.
    pub fn checkbox(self, label: &str) -> Self {
        self.checkbox.set_label(Some(label));
        self.checkbox.set_visible(true);
        self
    }

    /// Also runs `f` when the user clicks the close button.
    pub fn on_close(self, f: impl Fn() + 'static) -> Self {
        self.close.connect_clicked(move |_| f());
        self
    }

    /// Hides the close button, for a question that has to be answered.
    pub fn without_close(self) -> Self {
        self.close.set_visible(false);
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

    /// Hides the bar.
    pub fn dismiss(&self) {
        self.root.set_visible(false);
    }

    /// Shows the bar again after [`dismiss`](Self::dismiss).
    pub fn show(&self) {
        self.root.set_visible(true);
    }

    /// The widget to put into a layout.
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }
}
