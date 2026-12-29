//! The start view, shown in `ui.start_slot` while no project is open, and the shortcuts for the project's life.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use cts_core::file::PROJECT_FILE;
use gtk::prelude::*;
use gtk::{gio, glib};

use crate::app::{App, AppAction, Phase, UiUpdate};
use crate::window::Ui;
use crate::{paths, recent};

/// The project folders directly in `dir`, the last changed first. Reads the disk: not for the UI thread.
fn find_projects(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|entry| {
            let folder = entry.ok()?.path();
            let meta = std::fs::metadata(folder.join(PROJECT_FILE)).ok()?;
            let changed = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            meta.is_file().then_some((changed, folder))
        })
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, folder)| folder).collect()
}

/// The two lists of the start view. A project is shown once.
fn lists(recent_file: &Path, projects_dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let recent = recent::load(recent_file);
    let mut others = find_projects(projects_dir);
    others.retain(|folder| !recent.contains(folder));
    (recent, others)
}

/// A heading with a list of projects under it; hidden while empty.
struct Section {
    root: gtk::Box,
    list: gtk::ListBox,
}

impl Section {
    fn new(app: &App, heading: &str) -> Section {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let label = gtk::Label::new(Some(heading));
        label.add_css_class("panel-title");
        label.set_xalign(0.0);
        let list = gtk::ListBox::new();
        list.add_css_class("start-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let app = app.clone();
        list.connect_row_activated(move |_, row| {
            // The row's tooltip is its full path.
            if let Some(path) = row.tooltip_text() {
                app.dispatch(AppAction::OpenProject(PathBuf::from(path.as_str())));
            }
        });
        root.append(&label);
        root.append(&list);
        root.set_visible(false);
        Section { root, list }
    }

    fn fill(&self, folders: &[PathBuf]) {
        self.list.remove_all();
        for folder in folders {
            self.list.append(&row(folder));
        }
        self.root.set_visible(!folders.is_empty());
    }
}

fn row(folder: &Path) -> gtk::ListBoxRow {
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    let parent = folder.parent().unwrap_or(folder);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.append(&gtk::Image::from_icon_name(
        "applications-multimedia-symbolic",
    ));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    for (words, dim) in [(name, false), (parent.as_os_str(), true)] {
        let label = gtk::Label::new(Some(&words.to_string_lossy()));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        label.set_max_width_chars(40);
        if dim {
            label.add_css_class("placeholder");
        }
        text.append(&label);
    }
    content.append(&text);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    // Only folders with a UTF-8 path can be opened from here.
    row.set_tooltip_text(folder.to_str());
    row.set_sensitive(folder.to_str().is_some());
    row
}

/// The window actions of the project's life, with their shortcuts.
fn install_actions(app: &App, ui: &Ui) {
    let add = |name: &str, accel: &str, action: AppAction| {
        let entry = gio::SimpleAction::new(name, None);
        let app = app.clone();
        entry.connect_activate(move |_, _| app.dispatch(action.clone()));
        ui.window.add_action(&entry);
        ui.gtk_app
            .set_accels_for_action(&format!("win.{name}"), &[accel]);
        entry
    };
    add("new-project", "<Control>n", AppAction::NewProject);
    add("quit", "<Control>q", AppAction::Quit);
    let close = add("close-project", "<Control>w", AppAction::CloseProject);
    app.subscribe(&[UiUpdate::Phase], move |app| {
        close.set_enabled(app.with_state(|s| s.phase()) == Phase::Open);
    });

    let button = gtk::Button::from_icon_name("go-home-symbolic");
    button.set_action_name(Some("win.close-project"));
    button.set_tooltip_text(Some("Close project (Ctrl+W)"));
    ui.toolbar.prepend(&button);
}

pub fn install(app: &App, ui: &Ui) {
    install_actions(app, ui);

    let column = gtk::Box::new(gtk::Orientation::Vertical, 14);
    column.add_css_class("start-view");
    column.set_halign(gtk::Align::Center);
    column.set_size_request(420, -1);

    let title = gtk::Label::new(Some("CutThisShitOut"));
    title.add_css_class("start-title");
    let new = gtk::Button::with_label("New project");
    new.add_css_class("suggested");
    new.set_halign(gtk::Align::Center);
    new.set_action_name(Some("win.new-project"));
    new.set_tooltip_text(Some("New project (Ctrl+N)"));
    let busy = gtk::Label::new(Some("Opening…"));
    busy.add_css_class("placeholder");
    let recent = Rc::new(Section::new(app, "Recent"));
    let others = Rc::new(Section::new(app, "Other projects"));
    let hint = gtk::Label::new(Some(
        "A project anywhere else opens when you double-click its folder in the file browser.\n\
         New project: Ctrl+N · Close project: Ctrl+W · Quit: Ctrl+Q",
    ));
    hint.add_css_class("placeholder");
    hint.set_wrap(true);
    hint.set_max_width_chars(44);
    hint.set_justify(gtk::Justification::Center);
    for widget in [title.upcast_ref::<gtk::Widget>(), new.upcast_ref()] {
        column.append(widget);
    }
    column.append(&busy);
    column.append(&recent.root);
    column.append(&others.root);
    column.append(&hint);

    let scroller = gtk::ScrolledWindow::new();
    scroller.set_child(Some(&column));
    scroller.set_vexpand(true);
    scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
    ui.start_slot.append(&scroller);

    let shown = Cell::new(false);
    let generation = Rc::new(Cell::new(0u32));
    app.subscribe(&[UiUpdate::Phase], move |app| {
        let phase = app.with_state(|s| s.phase());
        busy.set_visible(phase == Phase::Opening);
        recent.root.set_sensitive(phase == Phase::NoProject);
        others.root.set_sensitive(phase == Phase::NoProject);
        let now = phase == Phase::NoProject;
        if shown.replace(now) == now || !now {
            return;
        }
        // Read the folders anew each time the start view comes back.
        generation.set(generation.get() + 1);
        let (mine, generation) = (generation.get(), Rc::clone(&generation));
        let (recent, others) = (Rc::clone(&recent), Rc::clone(&others));
        let new = new.clone();
        glib::spawn_future_local(async move {
            let found =
                gio::spawn_blocking(|| lists(&recent::file(), &paths::projects_dir())).await;
            if let Ok((latest, rest)) = found
                && generation.get() == mine
            {
                recent.fill(&latest);
                others.fill(&rest);
                new.grab_focus();
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::TestDir;

    fn project(dir: &Path, name: &str) -> PathBuf {
        let folder = dir.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(PROJECT_FILE), b"{}").unwrap();
        folder
    }

    #[test]
    fn only_project_folders_are_found_and_recent_ones_not_twice() {
        let dir = TestDir::new();
        let projects = dir.path().join("projects");
        let (a, b) = (project(&projects, "a"), project(&projects, "b"));
        std::fs::create_dir(projects.join("not one")).unwrap();
        std::fs::write(projects.join("file"), b"").unwrap();
        let elsewhere = project(dir.path(), "elsewhere");
        let file = dir.path().join("recent.json");
        recent::add(&file, &a).unwrap();
        recent::add(&file, &elsewhere).unwrap();

        let (latest, others) = lists(&file, &projects);
        assert_eq!(latest, [elsewhere, a]);
        assert_eq!(others, [b]);
    }

    #[test]
    fn a_missing_projects_folder_is_empty() {
        let dir = TestDir::new();
        assert!(find_projects(&dir.path().join("nowhere")).is_empty());
    }
}
