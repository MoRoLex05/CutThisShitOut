//! The main window: icon bar | media panel | preview | right panel, then toolbar and timeline below. Without a
//! project, the start view takes the place of everything but the media panel.

use std::path::PathBuf;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::app::{App, AppAction, Phase, UiUpdate};
use crate::browser::Browser;
use crate::panels::{icon_bar, media_panel, toolbar};
use crate::timeline::Timeline;
use crate::widgets::inline_bar::InlineBar;

/// The window and the places where features put their widgets. Cloning gives the same widgets.
#[derive(Clone)]
pub struct Ui {
    pub gtk_app: gtk::Application,
    pub window: gtk::ApplicationWindow,
    /// The whole left panel, for example as a drop target.
    pub media_panel: gtk::Box,
    pub browser: Browser,
    /// Message bars at the top of the media panel.
    pub media_bars: gtk::Box,
    /// Vertical; visible while no project is open.
    pub start_slot: gtk::Box,
    /// Vertical; the area for the picture and its controls.
    pub preview_slot: gtk::Box,
    /// Vertical; the right panel.
    pub right_slot: gtk::Box,
    /// Message bars above the toolbar and the timeline. Also visible in the start view.
    pub timeline_bars: gtk::Box,
    pub toolbar: gtk::Box,
    pub timeline: Timeline,
    /// "start" or "editor".
    center: gtk::Stack,
    /// Toolbar and timeline.
    bottom: gtk::Box,
}

/// Timeline zoom, on the keyboard as well as Ctrl+scroll.
fn install_zoom_actions(
    window: &gtk::ApplicationWindow,
    app: &gtk::Application,
    timeline: &Timeline,
) {
    let zoom: [(&str, &[&str], f64); 2] = [
        (
            "zoom-in",
            &["<Control>plus", "<Control>equal", "<Control>KP_Add"],
            1.0,
        ),
        (
            "zoom-out",
            &["<Control>minus", "<Control>KP_Subtract"],
            -1.0,
        ),
    ];
    for (name, accels, steps) in zoom {
        let action = gio::SimpleAction::new(name, None);
        let timeline = timeline.clone();
        action.connect_activate(move |_, _| timeline.zoom_step(steps));
        window.add_action(&action);
        app.set_accels_for_action(&format!("win.{name}"), accels);
    }
}

fn slot(class: Option<&str>) -> gtk::Box {
    let slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    if let Some(class) = class {
        slot.add_css_class(class);
    }
    slot
}

/// Builds the window without showing it. The file browser starts in `start_dir`.
pub fn build(app: &gtk::Application, start_dir: PathBuf) -> Ui {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("CutThisShitOut")
        .default_width(1280)
        .default_height(720)
        .build();

    let media = media_panel::build(start_dir);
    media.root.set_hexpand(false);

    let start_slot = slot(None);
    let preview_slot = slot(Some("preview-area"));
    preview_slot.set_hexpand(true);
    preview_slot.set_vexpand(true);
    let right_slot = slot(Some("side-panel"));
    right_slot.set_size_request(240, -1);
    right_slot.set_hexpand(false);
    let editor = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    editor.append(&preview_slot);
    editor.append(&right_slot);

    let center = gtk::Stack::new();
    center.add_named(&start_slot, Some("start"));
    center.add_named(&editor, Some("editor"));
    center.set_hexpand(true);
    center.set_vexpand(true);

    let panels = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    panels.append(&icon_bar::build());
    panels.append(&media.root);
    panels.append(&center);

    let timeline_bars = gtk::Box::new(gtk::Orientation::Vertical, 6);
    timeline_bars.add_css_class("bar-slot");
    let top = slot(None);
    top.append(&panels);
    top.append(&timeline_bars);

    let timeline = Timeline::new();
    timeline.set_vexpand(true);
    timeline.set_hexpand(true);
    install_zoom_actions(&window, app, &timeline);

    let toolbar = toolbar::build();
    let bottom = slot(None);
    bottom.append(&toolbar);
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

    Ui {
        gtk_app: app.clone(),
        window,
        media_panel: media.root,
        browser: media.browser,
        media_bars: media.bar_slot,
        start_slot,
        preview_slot,
        right_slot,
        timeline_bars,
        toolbar,
        timeline,
        center,
        bottom,
    }
}

impl Ui {
    pub fn show_editor(&self, visible: bool) {
        let page = if visible { "editor" } else { "start" };
        self.center.set_visible_child_name(page);
        self.bottom.set_visible(visible);
    }

    /// Developer flag `--ui-demo`.
    pub fn add_demo_bar(&self) {
        let bar = InlineBar::new("Copy the files into the project, or link them?")
            .checkbox("Remember my choice")
            .with_progress()
            .button("Copy", || {})
            .button("Link", || {});
        bar.set_progress(0.4);
        self.media_bars.append(bar.widget());
    }
}

/// Start view or editor, the title, the browser's project folder, and closing the window.
pub fn install(app: &App, ui: &Ui) {
    let this = ui.clone();
    app.subscribe(&[UiUpdate::Phase], move |app| {
        let (phase, media, name) = app.with_state(|s| {
            (
                s.phase(),
                s.project.as_ref().map(|p| p.folder.media_dir()),
                s.content().map(|project| project.name.clone()),
            )
        });
        this.show_editor(matches!(phase, Phase::Open | Phase::Closing));
        this.browser.set_project_media(media);
        this.window.set_title(Some(&match name {
            Some(name) => format!("{name} – CutThisShitOut"),
            None => "CutThisShitOut".to_owned(),
        }));
    });

    let quitter = app.clone();
    ui.window.connect_close_request(move |_| {
        // The window stays until everything is saved.
        quitter.dispatch(AppAction::Quit);
        glib::Propagation::Stop
    });
    let gtk_app = ui.gtk_app.clone();
    app.subscribe(&[UiUpdate::Quit], move |app| {
        if app.with_state(|s| s.quit) {
            gtk_app.quit();
        }
    });
}
