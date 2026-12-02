#![forbid(unsafe_code)]
//! CutThisShitOut desktop app.
//!
//! Developer flags (not shown to users): `--ui-demo` shows an inline bar; `--render-png <path>` renders
//! the window to a PNG from inside the app and quits.

mod panels;
mod paths;
mod theme;
mod widgets;
mod window;

use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

const APP_ID: &str = "org.cutthisshitout.App";

/// Command-line flags, read by hand so GTK does not have to know about them.
struct Flags {
    ui_demo: bool,
    render_png: Option<PathBuf>,
}

fn parse_flags() -> Flags {
    let mut flags = Flags {
        ui_demo: false,
        render_png: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ui-demo" => flags.ui_demo = true,
            "--render-png" => match args.next() {
                Some(path) => flags.render_png = Some(PathBuf::from(path)),
                None => {
                    eprintln!("--render-png needs a file path");
                    std::process::exit(2);
                }
            },
            other => eprintln!("ignoring unknown argument {other}"),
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
    glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
        let result = render_png(&window, &path);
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

fn main() -> glib::ExitCode {
    let flags = parse_flags();
    let app = gtk::Application::builder().application_id(APP_ID).build();

    app.connect_startup(|_| load_style());
    app.connect_activate(move |app| {
        let window = window::build(app, flags.ui_demo);
        if let Some(path) = &flags.render_png {
            // Fixed size so the PNG does not depend on how the compositor tiles the window.
            window.set_resizable(false);
            window.set_size_request(1280, 720);
            render_png_later(&window, path.clone(), app);
        }
    });

    // Our own flags are already parsed; keep them away from GTK.
    app.run_with_args::<&str>(&[])
}
