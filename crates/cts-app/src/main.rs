#![forbid(unsafe_code)]
//! CutThisShitOut desktop app.
//!
//! `cts-app <project folder>` opens that project.
//!
//! Developer flags (not shown to users): `--no-audio` never touches the sound device; `--ui-demo` shows an inline bar; `--render-png <path>` renders
//! the window to a PNG from inside the app and quits (implies `--no-audio`); `--browse-dir <path>` starts the file browser in that
//! folder instead of the Videos folder (for screenshots and tests, so real folders are not read);
//! `--timeline-demo <project folder>` shows that project read-only in the timeline.

mod actions;
mod app;
mod bars;
mod browser;
mod import;
mod panels;
mod paths;
mod playhead_sync;
mod preview;
mod recent;
mod start_view;
mod theme;
mod timeline;
mod widgets;
mod window;

use std::cell::OnceCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::app::{App, AppAction, Config};
use crate::window::Ui;

const APP_ID: &str = "org.cutthisshitout.App";

/// Command-line flags, read by hand so GTK does not have to know about them.
struct Flags {
    ui_demo: bool,
    render_png: Option<PathBuf>,
    browse_dir: Option<PathBuf>,
    timeline_demo: Option<PathBuf>,
    no_audio: bool,
    project: Option<PathBuf>,
}

fn parse_flags() -> Flags {
    let mut flags = Flags {
        ui_demo: false,
        render_png: None,
        browse_dir: None,
        timeline_demo: None,
        no_audio: false,
        project: None,
    };
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_string_lossy().as_ref() {
            "--ui-demo" => flags.ui_demo = true,
            "--no-audio" => flags.no_audio = true,
            "--render-png" => match args.next() {
                Some(path) => flags.render_png = Some(PathBuf::from(path)),
                None => {
                    eprintln!("--render-png needs a file path");
                    std::process::exit(2);
                }
            },
            "--browse-dir" => match args.next() {
                Some(path) => flags.browse_dir = Some(PathBuf::from(path)),
                None => {
                    eprintln!("--browse-dir needs a folder path");
                    std::process::exit(2);
                }
            },
            "--timeline-demo" => match args.next() {
                Some(path) => flags.timeline_demo = Some(PathBuf::from(path)),
                None => {
                    eprintln!("--timeline-demo needs a project folder");
                    std::process::exit(2);
                }
            },
            other if other.starts_with("--") => eprintln!("ignoring unknown argument {other}"),
            _ => flags.project = Some(PathBuf::from(arg)),
        }
    }
    flags
}

/// Loads our resources, our icons and our CSS. CSS goes in at USER priority (the highest), which is above the
/// user's GTK theme (THEME priority) and above their own ~/.config/gtk-4.0/gtk.css (added earlier at the same priority).
fn load_style() {
    gio::resources_register_include!("cts.gresource").expect("bundled resources are valid");

    let Some(display) = gdk::Display::default() else {
        return;
    };
    gtk::IconTheme::for_display(&display).add_resource_path("/org/cutthisshitout/icons");

    // Also darkens any stock widget we forgot to style: asks for the dark variant.
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_interface_color_scheme(gtk::InterfaceColorScheme::Dark);
    }

    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/org/cutthisshitout/style.css");
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER,
    );
}

/// Draws the window's own widget tree into a PNG, then quits. No screen capture involved.
fn render_png_later(window: &gtk::ApplicationWindow, path: PathBuf, app: &gtk::Application) {
    let window = window.clone();
    let app = app.clone();
    glib::spawn_future_local(async move {
        glib::timeout_future(std::time::Duration::from_millis(800)).await;
        let mut result = render_png(&window, &path);
        // While a new layout is pending there is nothing to draw.
        for _ in 0..20 {
            if result.is_ok() {
                break;
            }
            glib::timeout_future(std::time::Duration::from_millis(50)).await;
            result = render_png(&window, &path);
        }
        match result {
            Ok(()) => println!("wrote {}", path.display()),
            Err(e) => eprintln!("render-png failed: {e}"),
        }
        app.quit();
    });
}

fn render_png(window: &gtk::ApplicationWindow, path: &std::path::Path) -> Result<(), String> {
    let (w, h) = (window.width(), window.height());
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    let node = snapshot.to_node().ok_or("nothing to draw")?;
    let renderer = window
        .native()
        .and_then(|n| n.renderer())
        .ok_or("window has no renderer")?;
    let texture = renderer.render_texture(&node, None);
    texture.save_to_png(path).map_err(|e| e.to_string())
}

/// Lets every feature add its part. The order decides the order of widgets that share a slot.
fn install_features(app: &App, ui: &Ui) {
    bars::external_change::install(app, ui);
    bars::tools_missing::install(app, ui);
    bars::notices::install(app, ui);
    recent::install(app, ui);
    start_view::install(app, ui);
    browser::project_open::install(app, ui);
    import::install(app, ui);
    preview::install(app, ui);
    timeline::bind::install(app, ui);
    playhead_sync::install(app, ui);
    actions::install(app, ui);
    panels::right::install(app, ui);
    timeline::drag::install(app, ui);
    timeline::drop::install(app, ui);
    timeline::ghost::install(app, ui);
}

fn main() -> glib::ExitCode {
    let flags = parse_flags();
    // Every start is a process of its own; the project's lock keeps two of them apart.
    let gtk_app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let running: Rc<OnceCell<App>> = Rc::default();

    gtk_app.connect_startup(|_| load_style());
    let slot = Rc::clone(&running);
    gtk_app.connect_activate(move |gtk_app| {
        if slot.get().is_some() {
            return;
        }
        let audio = !flags.no_audio && flags.render_png.is_none();
        let app = match App::new(Config::from_system(audio)) {
            Ok(app) => app,
            Err(err) => {
                eprintln!("cannot start: {err}");
                gtk_app.quit();
                return;
            }
        };
        let start_dir = flags.browse_dir.clone().unwrap_or_else(paths::videos_dir);
        let ui = window::build(gtk_app, start_dir);
        window::install(&app, &ui);
        install_features(&app, &ui);
        app.start();
        let _ = slot.set(app.clone());

        if flags.ui_demo {
            ui.add_demo_bar();
        }
        if let Some(folder) = &flags.timeline_demo {
            ui.show_editor(true);
            timeline::show_demo(&ui.timeline, folder.clone());
        }
        if let Some(folder) = &flags.project {
            app.dispatch(AppAction::OpenProject(folder.clone()));
        }
        if let Some(path) = &flags.render_png {
            // Fixed size so the PNG does not depend on how the compositor tiles the window.
            ui.window.set_resizable(false);
            ui.window.set_size_request(1280, 720);
            render_png_later(&ui.window, path.clone(), gtk_app);
        }
        ui.window.present();
    });

    // Our own flags are already parsed; keep them away from GTK.
    let code = gtk_app.run_with_args::<&str>(&[]);
    if let Some(app) = running.get() {
        app.shutdown();
    }
    code
}
