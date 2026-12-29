//! The in-app file browser shown in the media panel: places, breadcrumb with "up" and the view switch, and the
//! files as a list or as cards with thumbnails.
//!
//! [`Browser::connect_import_requested`] gets the files opened with double click or Enter,
//! [`Browser::connect_project_requested`] the project folders.

mod kind;
mod listing;
mod places;
pub mod project_open;
mod thumbs;
mod view;
#[cfg(test)]
mod view_tests;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use cts_engine::pictures::PicturesEvent;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use listing::Listing;
use places::Places;
use view::{Remember, View};

use crate::app::{App, AppAction};
use crate::window::Ui;

type ImportHandler = Box<dyn Fn(&[PathBuf])>;
type ProjectHandler = Box<dyn Fn(PathBuf)>;

/// How many folders of the path the breadcrumb shows; the ones before are behind "…".
const CRUMBS: usize = 3;

struct Inner {
    root: gtk::Box,
    crumbs: gtk::Box,
    up_button: gtk::Button,
    places: Places,
    listing: Listing,
    current: RefCell<PathBuf>,
    import_handlers: RefCell<Vec<ImportHandler>>,
    project_handlers: RefCell<Vec<ProjectHandler>>,
}

/// The browser widget. Cloning gives another handle to the same browser.
#[derive(Clone)]
pub struct Browser {
    inner: Rc<Inner>,
}

impl Browser {
    /// Builds the browser and starts reading `start_dir` in the background.
    pub fn new(start_dir: PathBuf) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.set_vexpand(true);

        let places = Places::new();
        let listing = Listing::new();

        let up_button = gtk::Button::from_icon_name("go-up-symbolic");
        up_button.add_css_class("flat");
        up_button.set_tooltip_text(Some("Parent folder (Backspace)"));
        let crumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let crumb_scroller = gtk::ScrolledWindow::new();
        crumb_scroller.set_child(Some(&crumbs));
        crumb_scroller.set_hexpand(true);
        crumb_scroller.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        // Whenever the path gets longer than the panel, show its end.
        crumb_scroller.hadjustment().connect_changed(|adjustment| {
            adjustment.set_value(adjustment.upper() - adjustment.page_size());
        });
        let path_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        path_row.append(&up_button);
        path_row.append(&crumb_scroller);
        path_row.append(&view_switch());

        root.append(places.widget());
        root.append(&path_row);
        root.append(listing.scroller());
        root.append(listing.status_label());

        let browser = Self {
            inner: Rc::new(Inner {
                root,
                crumbs,
                up_button,
                places,
                listing,
                current: RefCell::new(PathBuf::new()),
                import_handlers: RefCell::new(Vec::new()),
                project_handlers: RefCell::new(Vec::new()),
            }),
        };
        browser.connect_signals();
        browser.open_folder(&start_dir);
        browser
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    /// The folder currently shown.
    pub fn current_folder(&self) -> PathBuf {
        self.inner.current.borrow().clone()
    }

    /// Shows the "Project media" place for the project's `media/` folder, or hides it with `None`.
    pub fn set_project_media(&self, folder: Option<PathBuf>) {
        self.inner.places.set_project_media(folder);
    }

    /// Registers a handler that receives the files the user asked to import (double click or Enter on a file).
    pub fn connect_import_requested(&self, handler: impl Fn(&[PathBuf]) + 'static) {
        self.inner
            .import_handlers
            .borrow_mut()
            .push(Box::new(handler));
    }

    /// Registers who opens a project folder that was double-clicked. Without one, it is browsed like any folder.
    pub fn connect_project_requested(&self, handler: impl Fn(PathBuf) + 'static) {
        self.inner
            .project_handlers
            .borrow_mut()
            .push(Box::new(handler));
    }

    fn activate_folder(&self, dir: PathBuf) {
        let browser = self.clone();
        let from = self.current_folder();
        glib::spawn_future_local(async move {
            let is_project = project_open::is_project(&dir).await;
            // The user went elsewhere while we looked.
            if browser.current_folder() != from {
                return;
            }
            let handlers = browser.inner.project_handlers.borrow();
            if is_project && !handlers.is_empty() {
                for handler in handlers.iter() {
                    handler(dir.clone());
                }
            } else {
                drop(handlers);
                browser.open_folder(&dir);
            }
        });
    }

    /// Opens a folder: updates the breadcrumb and starts the background read.
    pub fn open_folder(&self, dir: &Path) {
        *self.inner.current.borrow_mut() = dir.to_path_buf();
        self.inner.up_button.set_sensitive(dir.parent().is_some());
        self.rebuild_crumbs(dir);
        self.inner.listing.load(dir);
    }

    pub fn set_view(&self, view: View) {
        self.inner.listing.set_view(view);
    }

    /// Takes a finished card picture.
    pub fn picture_made(&self, event: &PicturesEvent) {
        self.inner.listing.thumbs().picture_made(event);
    }

    /// Opens the parent of the current folder, if there is one.
    pub fn go_up(&self) {
        let parent = self.inner.current.borrow().parent().map(Path::to_path_buf);
        if let Some(parent) = parent {
            self.open_folder(&parent);
        }
    }

    fn connect_signals(&self) {
        let inner = &self.inner;

        inner
            .places
            .connect_go(weak_call(&self.inner, |browser, dir: PathBuf| {
                browser.open_folder(&dir);
            }));
        inner
            .listing
            .connect_folder_activated(weak_call(&self.inner, |browser, dir: PathBuf| {
                browser.activate_folder(dir);
            }));
        inner.listing.connect_files_activated(weak_call(
            &self.inner,
            |browser, files: Vec<PathBuf>| {
                browser.request_import(&files);
            },
        ));

        // Out of sight, nothing needs pictures.
        let thumbs = inner.listing.thumbs().clone();
        inner.root.connect_unmap(move |_| thumbs.clear());
        let thumbs = inner.listing.thumbs().clone();
        inner.root.connect_map(move |_| thumbs.schedule());

        let weak = Rc::downgrade(&self.inner);
        inner.up_button.connect_clicked(move |_| {
            if let Some(browser) = upgrade(&weak) {
                browser.go_up();
            }
        });

        // Backspace or Alt+Up go to the parent folder while focus is anywhere inside the browser.
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&self.inner);
        keys.connect_key_pressed(move |_, key, _, state| {
            let alt_up = key == gdk::Key::Up && state.contains(gdk::ModifierType::ALT_MASK);
            let wants_up = key == gdk::Key::BackSpace || alt_up;
            if !wants_up {
                return glib::Propagation::Proceed;
            }
            if let Some(browser) = upgrade(&weak) {
                browser.go_up();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        inner.root.add_controller(keys);
    }

    fn request_import(&self, files: &[PathBuf]) {
        for handler in self.inner.import_handlers.borrow().iter() {
            handler(files);
        }
    }

    /// One flat button per path component; clicking one opens that folder.
    fn rebuild_crumbs(&self, dir: &Path) {
        let crumbs = &self.inner.crumbs;
        while let Some(child) = crumbs.first_child() {
            crumbs.remove(&child);
        }

        let folders: Vec<_> = dir.components().collect();
        let skipped = folders.len().saturating_sub(CRUMBS);
        let mut so_far = PathBuf::new();
        for (index, component) in folders.iter().enumerate() {
            so_far.push(component);
            // The last hidden folder stands behind "…".
            if index + 1 < skipped {
                continue;
            }
            let name = match component {
                _ if index < skipped => "…".to_string(),
                std::path::Component::RootDir => "/".to_string(),
                other => other.as_os_str().to_string_lossy().into_owned(),
            };
            let label = gtk::Label::new(Some(&name));
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_max_width_chars(12);
            let button = gtk::Button::new();
            button.set_child(Some(&label));
            button.set_tooltip_text(Some(&so_far.to_string_lossy()));
            button.add_css_class("flat");
            button.add_css_class("crumb");
            let target = so_far.clone();
            let weak = Rc::downgrade(&self.inner);
            button.connect_clicked(move |_| {
                if let Some(browser) = upgrade(&weak) {
                    browser.open_folder(&target);
                }
            });
            crumbs.append(&button);
        }
    }
}

/// The two buttons for list and cards. They follow the `win.browser-view` action.
fn view_switch() -> gtk::Box {
    let switch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    switch.add_css_class("linked");
    let buttons = [
        (View::List, "view-list-symbolic", "List (Ctrl+1)"),
        (
            View::Cards,
            "view-grid-symbolic",
            "Cards with thumbnails (Ctrl+2)",
        ),
    ];
    for (view, icon, tooltip) in buttons {
        let button = gtk::ToggleButton::new();
        button.set_icon_name(icon);
        button.add_css_class("flat");
        button.add_css_class("view-button");
        button.set_tooltip_text(Some(tooltip));
        button.set_action_name(Some("win.browser-view"));
        button.set_action_target_value(Some(&view.name().to_variant()));
        switch.append(&button);
    }
    switch
}

/// Cards ask the picture service for their thumbnails through the app.
fn connect_thumbnails(app: &App, browser: &Browser) {
    let wants = app.clone();
    let thumbs = browser.inner.listing.thumbs();
    thumbs.connect_wanted(move |keys| wants.dispatch(AppAction::WantCards(keys)));
    let browser = browser.clone();
    app.subscribe_pictures(move |event| browser.picture_made(event));
}

/// Thumbnails, and the choice between list and cards, which is remembered between starts.
pub fn install(app: &App, ui: &Ui) {
    connect_thumbnails(app, &ui.browser);

    let action = gio::SimpleAction::new_stateful(
        "browser-view",
        Some(glib::VariantTy::STRING),
        &View::default().name().to_variant(),
    );
    let chosen = Rc::new(Cell::new(false));
    let (browser, by_user) = (ui.browser.clone(), Rc::clone(&chosen));
    let remember = Remember::default();
    action.connect_activate(move |action, target| {
        let Some(name) = target.and_then(glib::Variant::str) else {
            return;
        };
        let view = View::from_name(name);
        by_user.set(true);
        let shown = action.state();
        if shown.as_ref().and_then(glib::Variant::str) == Some(view.name()) {
            return;
        }
        action.set_state(&view.name().to_variant());
        browser.set_view(view);
        // A lost choice is not worth a message.
        let save = remember.choose(view, view::file());
        drop(gio::spawn_blocking(move || {
            if let Err(err) = save() {
                eprintln!("cannot remember the browser view: {err}");
            }
        }));
    });
    ui.window.add_action(&action);
    for (view, accel) in [(View::List, "<Control>1"), (View::Cards, "<Control>2")] {
        let name = format!("win.browser-view::{}", view.name());
        ui.gtk_app.set_accels_for_action(&name, &[accel]);
    }

    let browser = ui.browser.clone();
    glib::spawn_future_local(async move {
        let Ok(view) = gio::spawn_blocking(|| view::load(&view::file())).await else {
            return;
        };
        if !chosen.get() {
            action.set_state(&view.name().to_variant());
            browser.set_view(view);
        }
    });
}

fn upgrade(weak: &Weak<Inner>) -> Option<Browser> {
    weak.upgrade().map(|inner| Browser { inner })
}

/// Wraps `action` in a closure that holds the browser only weakly, so widgets owned by the browser can call
/// back into it without keeping it alive forever.
fn weak_call<T: 'static>(
    inner: &Rc<Inner>,
    action: impl Fn(&Browser, T) + 'static,
) -> impl Fn(T) + 'static {
    let weak = Rc::downgrade(inner);
    move |value| {
        if let Some(browser) = upgrade(&weak) {
            action(&browser, value);
        }
    }
}
