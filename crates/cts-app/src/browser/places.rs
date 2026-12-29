//! The row of quick places above the file list: Home, Videos, Pictures, Downloads, Project media.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;

use crate::paths;

type GoHandler = Rc<RefCell<Option<Box<dyn Fn(PathBuf)>>>>;

/// The places bar. Cloning gives another handle to the same widgets.
#[derive(Clone)]
pub struct Places {
    widget: gtk::FlowBox,
    project_button: gtk::Button,
    project_path: Rc<RefCell<Option<PathBuf>>>,
    on_go: GoHandler,
}

impl Places {
    pub fn new() -> Self {
        let widget = gtk::FlowBox::new();
        widget.add_css_class("browser-places");
        widget.set_selection_mode(gtk::SelectionMode::None);
        widget.set_homogeneous(false);
        widget.set_min_children_per_line(1);
        widget.set_max_children_per_line(3);
        widget.set_column_spacing(2);
        widget.set_row_spacing(2);

        let on_go: GoHandler = Rc::new(RefCell::new(None));

        let fixed = [
            ("Home", "user-home-symbolic", paths::home_dir()),
            ("Videos", "folder-videos-symbolic", paths::videos_dir()),
            (
                "Pictures",
                "folder-pictures-symbolic",
                paths::pictures_dir(),
            ),
            (
                "Downloads",
                "folder-download-symbolic",
                paths::downloads_dir(),
            ),
        ];
        for (label, icon, path) in fixed {
            let button = place_button(label, icon);
            let handler = on_go.clone();
            button.connect_clicked(move |_| {
                if let Some(go) = handler.borrow().as_ref() {
                    go(path.clone());
                }
            });
            widget.append(&button);
        }

        let project_path: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
        let project_button = place_button("Project media", "folder-symbolic");
        {
            let handler = on_go.clone();
            let target = project_path.clone();
            project_button.connect_clicked(move |_| {
                let path = target.borrow().clone();
                if let (Some(path), Some(go)) = (path, handler.borrow().as_ref()) {
                    go(path);
                }
            });
        }
        widget.append(&project_button);
        set_place_visible(&project_button, false);

        Self {
            widget,
            project_button,
            project_path,
            on_go,
        }
    }

    pub fn widget(&self) -> &gtk::FlowBox {
        &self.widget
    }

    /// Shows the "Project media" place for this folder, or hides it with `None` (no project open).
    pub fn set_project_media(&self, folder: Option<PathBuf>) {
        set_place_visible(&self.project_button, folder.is_some());
        *self.project_path.borrow_mut() = folder;
    }

    /// Called with the folder to open when a place is clicked.
    pub fn connect_go(&self, handler: impl Fn(PathBuf) + 'static) {
        *self.on_go.borrow_mut() = Some(Box::new(handler));
    }
}

fn place_button(label: &str, icon: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&gtk::Label::new(Some(label)));
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.add_css_class("flat");
    button.add_css_class("place-button");
    button
}

/// Hides the button together with the `FlowBoxChild` GTK wraps around it.
fn set_place_visible(button: &gtk::Button, visible: bool) {
    button.set_visible(visible);
    if let Some(parent) = button.parent() {
        parent.set_visible(visible);
    }
}
