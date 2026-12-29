//! The list of folders and supported files in the current folder.
//!
//! The folder is read in the background with gio (`enumerate_children` + `next_files`, in batches) and
//! rows are added to the list as each batch arrives, so the window stays responsive for big folders.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use super::kind::{FileKind, file_kind, is_hidden};
use super::project_open;

/// How many directory entries gio hands over per round trip.
const BATCH_SIZE: i32 = 200;

const ATTRIBUTES: &str = "standard::name,standard::type";

type FolderHandler = Box<dyn Fn(PathBuf)>;
type FilesHandler = Box<dyn Fn(Vec<PathBuf>)>;

struct Inner {
    store: gio::ListStore,
    list: gtk::ListView,
    selection: gtk::SingleSelection,
    status: gtk::Label,
    scroller: gtk::ScrolledWindow,
    /// The folder the rows belong to; rows only store the file name.
    dir: Rc<RefCell<PathBuf>>,
    /// Bumped on every `load`, so a slow read of an older folder can notice it is outdated.
    generation: Cell<u32>,
    /// Set when the user scrolls, clicks or presses a key in the list during a load; the load then stops
    /// moving the selection and the scroll position.
    user_moved: Cell<bool>,
    on_folder: RefCell<Option<FolderHandler>>,
    on_files: RefCell<Option<FilesHandler>>,
}

/// The file list widget. Cloning gives another handle to the same list.
#[derive(Clone)]
pub struct Listing {
    inner: Rc<Inner>,
}

impl Listing {
    pub fn new() -> Self {
        let store = gio::ListStore::new::<gio::FileInfo>();
        let sorter = gtk::CustomSorter::new(compare_entries);
        let sorted = gtk::SortListModel::new(Some(store.clone()), Some(sorter));
        let selection = gtk::SingleSelection::new(Some(sorted));

        let dir = Rc::new(RefCell::new(PathBuf::new()));
        let list = gtk::ListView::new(Some(selection.clone()), Some(row_factory(dir.clone())));
        list.add_css_class("browser-list");
        list.set_single_click_activate(false);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&list));
        scroller.set_vexpand(true);
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);

        let status = gtk::Label::new(None);
        status.add_css_class("placeholder");
        status.set_wrap(true);
        status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        // Text never decides how wide the panel is.
        status.set_max_width_chars(28);
        status.set_xalign(0.0);
        status.set_visible(false);

        let listing = Self {
            inner: Rc::new(Inner {
                store,
                list,
                selection,
                status,
                scroller,
                dir,
                generation: Cell::new(0),
                user_moved: Cell::new(false),
                on_folder: RefCell::new(None),
                on_files: RefCell::new(None),
            }),
        };
        listing.connect_activate();
        listing.watch_user_input();
        listing
    }

    pub fn scroller(&self) -> &gtk::ScrolledWindow {
        &self.inner.scroller
    }

    pub fn status_label(&self) -> &gtk::Label {
        &self.inner.status
    }

    /// Called with the folder when a folder row is activated (double click or Enter).
    pub fn connect_folder_activated(&self, handler: impl Fn(PathBuf) + 'static) {
        *self.inner.on_folder.borrow_mut() = Some(Box::new(handler));
    }

    /// Called with the files when a file row is activated (double click or Enter).
    pub fn connect_files_activated(&self, handler: impl Fn(Vec<PathBuf>) + 'static) {
        *self.inner.on_files.borrow_mut() = Some(Box::new(handler));
    }

    /// Notes any scroll, click or key press on the list so a running load stops moving the view.
    /// The controllers only set a flag and never consume the event.
    fn watch_user_input(&self) {
        let list = &self.inner.list;

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.inner);
        scroll.connect_scroll(move |_, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.user_moved.set(true);
            }
            glib::Propagation::Proceed
        });
        list.add_controller(scroll);

        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.inner);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.user_moved.set(true);
            }
        });
        list.add_controller(click);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.inner);
        keys.connect_key_pressed(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.user_moved.set(true);
            }
            glib::Propagation::Proceed
        });
        list.add_controller(keys);
    }

    fn connect_activate(&self) {
        let weak = Rc::downgrade(&self.inner);
        self.inner.list.connect_activate(move |_, position| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let Some(info) = inner
                .selection
                .item(position)
                .and_downcast::<gio::FileInfo>()
            else {
                return;
            };
            let path = inner.dir.borrow().join(info.name());
            if info.file_type() == gio::FileType::Directory {
                if let Some(handler) = inner.on_folder.borrow().as_ref() {
                    handler(path);
                }
            } else if let Some(handler) = inner.on_files.borrow().as_ref() {
                handler(vec![path]);
            }
        });
    }

    /// Starts reading `dir` in the background and replaces the rows with its content.
    pub fn load(&self, dir: &Path) {
        let inner = &self.inner;
        let generation = inner.generation.get() + 1;
        inner.generation.set(generation);
        inner.user_moved.set(false);
        *inner.dir.borrow_mut() = dir.to_path_buf();
        inner.store.remove_all();
        self.set_status(Some("Loading..."));

        let keep_focus = self.focus_is_in_list();
        let this = self.clone();
        let dir = dir.to_path_buf();
        glib::spawn_future_local(async move {
            this.read_folder(&dir, generation, keep_focus).await;
        });
    }

    fn focus_is_in_list(&self) -> bool {
        let list = &self.inner.list;
        list.root()
            .and_then(|root| root.focus())
            .is_some_and(|widget| {
                widget == *list.upcast_ref::<gtk::Widget>() || widget.is_ancestor(list)
            })
    }

    /// Selects and shows the first row (batches arrive unsorted, so GTK may have picked another one).
    fn show_top(&self, with_focus: bool) {
        let mut flags = gtk::ListScrollFlags::SELECT;
        if with_focus {
            flags |= gtk::ListScrollFlags::FOCUS;
        }
        self.inner.list.scroll_to(0, flags, None);
    }

    fn is_current(&self, generation: u32) -> bool {
        self.inner.generation.get() == generation
    }

    fn set_status(&self, text: Option<&str>) {
        let status = &self.inner.status;
        status.set_visible(text.is_some());
        status.set_text(text.unwrap_or(""));
        status.set_tooltip_text(None);
    }

    /// A short message; the system's error is only in the tooltip.
    fn set_error(&self, text: &str, detail: &str) {
        self.set_status(Some(text));
        self.inner.status.set_tooltip_text(Some(detail));
    }

    async fn read_folder(&self, dir: &Path, generation: u32, keep_focus: bool) {
        let folder = gio::File::for_path(dir);
        let enumerator = folder
            .enumerate_children_future(
                ATTRIBUTES,
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await;
        let enumerator = match enumerator {
            Ok(enumerator) => enumerator,
            Err(error) => {
                if self.is_current(generation) {
                    self.set_error("Cannot open this folder", error.message());
                }
                return;
            }
        };

        let mut focused = false;
        loop {
            let batch = enumerator
                .next_files_future(BATCH_SIZE, glib::Priority::LOW)
                .await;
            // Another folder was opened while we waited: stop quietly.
            if !self.is_current(generation) {
                return;
            }
            let infos = match batch {
                Ok(infos) => infos,
                Err(error) => {
                    self.set_error("Cannot read this folder", error.message());
                    return;
                }
            };
            if infos.is_empty() {
                break;
            }
            let wanted: Vec<gio::FileInfo> = infos.into_iter().filter(is_listed).collect();
            self.inner.store.extend_from_slice(&wanted);
            if !wanted.is_empty() {
                self.set_status(None);
                // Batches arrive unsorted, so keep the view at the top until the user takes over.
                if !self.inner.user_moved.get() {
                    self.show_top(keep_focus && !focused);
                    focused = true;
                }
            }
        }

        if self.inner.store.n_items() == 0 {
            self.set_status(Some("No folders or supported media files here"));
        } else {
            self.set_status(None);
        }
    }
}

/// True for folders and for files whose kind the editor supports; hidden entries never show.
fn is_listed(info: &gio::FileInfo) -> bool {
    let name = info.name();
    let Some(name) = name.to_str() else {
        return false;
    };
    if is_hidden(name) {
        return false;
    }
    match info.file_type() {
        gio::FileType::Directory => true,
        gio::FileType::Regular => file_kind(Path::new(name)).is_some(),
        _ => false,
    }
}

/// Folders first, then by name ignoring case.
fn compare_entries(a: &glib::Object, b: &glib::Object) -> gtk::Ordering {
    let (Some(a), Some(b)) = (
        a.downcast_ref::<gio::FileInfo>(),
        b.downcast_ref::<gio::FileInfo>(),
    ) else {
        return gtk::Ordering::Equal;
    };
    let a_is_folder = a.file_type() == gio::FileType::Directory;
    let b_is_folder = b.file_type() == gio::FileType::Directory;
    let order = b_is_folder.cmp(&a_is_folder).then_with(|| {
        let a_name = a.name().to_string_lossy().to_lowercase();
        let b_name = b.name().to_string_lossy().to_lowercase();
        // Names that differ only in case get a stable order from the exact name.
        a_name.cmp(&b_name).then_with(|| a.name().cmp(&b.name()))
    });
    match order {
        Ordering::Less => gtk::Ordering::Smaller,
        Ordering::Equal => gtk::Ordering::Equal,
        Ordering::Greater => gtk::Ordering::Larger,
    }
}

fn icon_for(info: &gio::FileInfo) -> &'static str {
    if info.file_type() == gio::FileType::Directory {
        return "folder-symbolic";
    }
    match file_kind(Path::new(&info.name())) {
        Some(FileKind::Video) => "video-x-generic-symbolic",
        Some(FileKind::Image) => "image-x-generic-symbolic",
        Some(FileKind::Audio) => "audio-x-generic-symbolic",
        None => "text-x-generic-symbolic",
    }
}

/// Builds the rows: an icon and a name, and for files a drag source that offers a `gdk::FileList`.
fn row_factory(dir: Rc<RefCell<PathBuf>>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let bound_dir = dir.clone();

    factory.connect_setup(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.add_css_class("browser-row");
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_max_width_chars(24);
        row.append(&gtk::Image::new());
        row.append(&name);

        let drag = gtk::DragSource::new();
        drag.set_actions(gdk::DragAction::COPY);
        let weak_item = list_item.downgrade();
        let dir = dir.clone();
        drag.connect_prepare(move |_, _, _| {
            let info = weak_item
                .upgrade()?
                .item()
                .and_downcast::<gio::FileInfo>()?;
            if info.file_type() == gio::FileType::Directory {
                return None;
            }
            let file = gio::File::for_path(dir.borrow().join(info.name()));
            let files = gdk::FileList::from_array(&[file]);
            Some(gdk::ContentProvider::for_value(&files.to_value()))
        });
        row.add_controller(drag);

        list_item.set_child(Some(&row));
    });

    factory.connect_bind(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(info) = list_item.item().and_downcast::<gio::FileInfo>() else {
            return;
        };
        let Some(row) = list_item.child() else {
            return;
        };
        row.set_tooltip_text(Some(&info.name().to_string_lossy()));
        if let Some(image) = row.first_child().and_downcast::<gtk::Image>() {
            image.set_icon_name(Some(icon_for(&info)));
        }
        if info.file_type() == gio::FileType::Directory {
            mark_project(list_item, &row, bound_dir.borrow().join(info.name()), &info);
        }
        if let Some(label) = row.last_child().and_downcast::<gtk::Label>() {
            label.set_text(&info.name().to_string_lossy());
        }
    });

    factory
}

/// Gives a folder row the project icon, once it is known that it holds a project.
fn mark_project(item: &gtk::ListItem, row: &gtk::Widget, path: PathBuf, info: &gio::FileInfo) {
    let (item, row, info) = (item.downgrade(), row.downgrade(), info.clone());
    glib::spawn_future_local(async move {
        if !project_open::is_project(&path).await {
            return;
        }
        // The row may show something else by now.
        let same = item
            .upgrade()
            .and_then(|item| item.item())
            .is_some_and(|shown| shown == *info.upcast_ref::<glib::Object>());
        let Some(row) = row.upgrade().filter(|_| same) else {
            return;
        };
        row.set_tooltip_text(Some("Project: double-click to open"));
        if let Some(image) = row.first_child().and_downcast::<gtk::Image>() {
            image.set_icon_name(Some("applications-multimedia-symbolic"));
        }
    });
}
