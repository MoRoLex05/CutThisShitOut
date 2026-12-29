//! The folders and supported files in the current folder, as a list or as cards.
//!
//! The folder is read in the background with gio (`enumerate_children` + `next_files`, in batches) and
//! entries are added as each batch arrives, so the window stays responsive for big folders. After that the folder
//! is watched. Both views show the same model and selection; only the one on screen has it.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cts_engine::pictures::CardKey;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use super::kind::{FileKind, file_kind, is_hidden};
use super::project_open;
use super::thumbs::{Card, Thumbs};
use super::view::View;

/// How many directory entries gio hands over per round trip.
const BATCH_SIZE: i32 = 200;

const ATTRIBUTES: &str = "standard::name,standard::type,standard::size,time::modified,time::modified-usec,\
                          thumbnail::path,thumbnail::is-valid";

type FolderHandler = Box<dyn Fn(PathBuf)>;
type FilesHandler = Box<dyn Fn(Vec<PathBuf>)>;

struct Inner {
    store: gio::ListStore,
    list: gtk::ListView,
    grid: gtk::GridView,
    view: Cell<View>,
    thumbs: Thumbs,
    /// Watches the folder.
    monitor: RefCell<Option<gio::FileMonitor>>,
    /// While the folder is being read: what the monitor reported, looked at again afterwards.
    changed_while_reading: RefCell<Option<BTreeSet<PathBuf>>>,
    refreshes: RefCell<Newest>,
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

/// The file widget. Cloning gives another handle to the same list.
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
        let thumbs = Thumbs::default();
        let factory = entry_factory(View::List, dir.clone(), thumbs.clone());
        let list = gtk::ListView::new(None::<gtk::SingleSelection>, Some(factory));
        list.add_css_class("browser-list");
        list.set_single_click_activate(false);
        let factory = entry_factory(View::Cards, dir.clone(), thumbs.clone());
        let grid = gtk::GridView::new(Some(selection.clone()), Some(factory));
        grid.add_css_class("browser-cards");
        grid.set_single_click_activate(false);
        grid.set_min_columns(2);
        grid.set_max_columns(3);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&grid));
        scroller.set_vexpand(true);
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        thumbs.watch(&scroller);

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
                grid,
                view: Cell::new(View::Cards),
                thumbs,
                monitor: RefCell::new(None),
                changed_while_reading: RefCell::new(None),
                refreshes: RefCell::default(),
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

    pub fn thumbs(&self) -> &Thumbs {
        &self.inner.thumbs
    }

    /// The folder has been read completely.
    #[cfg(test)]
    pub fn is_listed(&self) -> bool {
        self.inner.changed_while_reading.borrow().is_none()
    }

    /// Switches between list and cards, keeping the selection and the keyboard focus.
    pub fn set_view(&self, view: View) {
        let inner = &self.inner;
        if inner.view.replace(view) == view {
            return;
        }
        let focused = self.has_focus();
        match view {
            View::List => {
                inner.grid.set_model(None::<&gtk::SingleSelection>);
                inner.list.set_model(Some(&inner.selection));
                inner.scroller.set_child(Some(&inner.list));
                inner.thumbs.clear();
            }
            View::Cards => {
                inner.list.set_model(None::<&gtk::SingleSelection>);
                inner.grid.set_model(Some(&inner.selection));
                inner.scroller.set_child(Some(&inner.grid));
            }
        }
        let selected = inner.selection.selected();
        if selected != gtk::INVALID_LIST_POSITION {
            self.scroll_to(selected, focused);
        }
    }

    /// Shows an entry and, if asked, gives it the keyboard focus.
    fn scroll_to(&self, position: u32, with_focus: bool) {
        let mut flags = gtk::ListScrollFlags::SELECT;
        if with_focus {
            flags |= gtk::ListScrollFlags::FOCUS;
        }
        match self.inner.view.get() {
            View::List => self.inner.list.scroll_to(position, flags, None),
            View::Cards => self.inner.grid.scroll_to(position, flags, None),
        }
    }

    /// Called with the folder when a folder row is activated (double click or Enter).
    pub fn connect_folder_activated(&self, handler: impl Fn(PathBuf) + 'static) {
        *self.inner.on_folder.borrow_mut() = Some(Box::new(handler));
    }

    /// Called with the files when a file row is activated (double click or Enter).
    pub fn connect_files_activated(&self, handler: impl Fn(Vec<PathBuf>) + 'static) {
        *self.inner.on_files.borrow_mut() = Some(Box::new(handler));
    }

    /// Notes any scroll, click or key press on the entries so a running load stops moving the view.
    /// The controllers only set a flag and never consume the event.
    fn watch_user_input(&self) {
        let scroller = &self.inner.scroller;

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.inner);
        scroll.connect_scroll(move |_, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.user_moved.set(true);
            }
            glib::Propagation::Proceed
        });
        scroller.add_controller(scroll);

        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.inner);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.user_moved.set(true);
            }
        });
        scroller.add_controller(click);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.inner);
        keys.connect_key_pressed(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                inner.user_moved.set(true);
            }
            glib::Propagation::Proceed
        });
        scroller.add_controller(keys);
    }

    fn connect_activate(&self) {
        let weak = Rc::downgrade(&self.inner);
        let activate = move |position| {
            if let Some(inner) = weak.upgrade() {
                activate(&inner, position);
            }
        };
        let on_list = activate.clone();
        (self.inner.list).connect_activate(move |_, position| on_list(position));
        (self.inner.grid).connect_activate(move |_, position| activate(position));
    }

    /// Starts reading `dir` in the background and replaces the rows with its content.
    pub fn load(&self, dir: &Path) {
        let inner = &self.inner;
        let generation = inner.generation.get() + 1;
        inner.generation.set(generation);
        inner.user_moved.set(false);
        *inner.dir.borrow_mut() = dir.to_path_buf();
        // Watched before it is read, so that no change falls between the two.
        inner.changed_while_reading.replace(Some(BTreeSet::new()));
        *inner.refreshes.borrow_mut() = Newest::default();
        self.watch_folder(&gio::File::for_path(dir), generation);
        inner.store.remove_all();
        inner.thumbs.clear();
        self.set_status(Some("Loading..."));

        let keep_focus = self.has_focus();
        let this = self.clone();
        let dir = dir.to_path_buf();
        glib::spawn_future_local(async move {
            this.read_folder(&dir, generation, keep_focus).await;
        });
    }

    fn has_focus(&self) -> bool {
        let scroller = &self.inner.scroller;
        scroller
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|widget| widget.is_ancestor(scroller))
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
                    self.inner.monitor.take();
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
                    self.inner.monitor.take();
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
                    // Batches arrive unsorted, so GTK may have picked another one.
                    self.scroll_to(0, keep_focus && !focused);
                    focused = true;
                }
            }
        }

        self.show_count();
        let changed = self.inner.changed_while_reading.take();
        for path in changed.into_iter().flatten() {
            self.refresh(gio::File::for_path(path), generation);
        }
    }

    fn show_count(&self) {
        let empty = self.inner.store.n_items() == 0;
        self.set_status(empty.then_some("No folders or supported media files here"));
    }

    /// Keeps the entries up to date with the folder.
    fn watch_folder(&self, folder: &gio::File, generation: u32) {
        let flags = gio::FileMonitorFlags::WATCH_MOVES;
        // Without a monitor the folder is as it was when it was opened.
        self.inner.monitor.take();
        let Ok(monitor) = folder.monitor_directory(flags, gio::Cancellable::NONE) else {
            return;
        };
        let weak = Rc::downgrade(&self.inner);
        monitor.connect_changed(move |_, file, other, event| {
            use gio::FileMonitorEvent as Event;
            // A file that is being written reports `ChangesDoneHint` once it is finished.
            let relevant = matches!(
                event,
                Event::ChangesDoneHint
                    | Event::Created
                    | Event::Deleted
                    | Event::Renamed
                    | Event::MovedIn
                    | Event::MovedOut
                    | Event::AttributeChanged
            );
            if let Some(inner) = weak.upgrade().filter(|_| relevant) {
                let listing = Listing { inner };
                for file in [Some(file), other].into_iter().flatten() {
                    match &mut *listing.inner.changed_while_reading.borrow_mut() {
                        Some(changed) => changed.extend(file.path()),
                        None => listing.refresh(file.clone(), generation),
                    }
                }
            }
        });
        self.inner.monitor.replace(Some(monitor));
    }

    /// Looks at one file again and adds, replaces or removes its entry.
    fn refresh(&self, file: gio::File, generation: u32) {
        if !self.is_current(generation) {
            return;
        }
        let (Some(path), Some(name)) = (file.path(), file.basename()) else {
            return;
        };
        // A move reports the other folder's file too.
        if path.parent() != Some(self.inner.dir.borrow().as_path()) {
            return;
        }
        let ticket = self.inner.refreshes.borrow_mut().ask(path.clone());
        let this = self.clone();
        glib::spawn_future_local(async move {
            let info = file
                .query_info_future(
                    ATTRIBUTES,
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::LOW,
                )
                .await;
            // Another folder by now, or a later question about this file is on its way.
            if !this.is_current(generation)
                || !this.inner.refreshes.borrow_mut().take(&path, ticket)
            {
                return;
            }
            let store = &this.inner.store;
            let entry = |at| store.item(at).and_downcast::<gio::FileInfo>();
            let old = (0..store.n_items()).find(|at| entry(*at).is_some_and(|e| e.name() == name));
            match (old, info.ok().filter(is_listed)) {
                (Some(at), Some(info)) => {
                    let version = |i: &gio::FileInfo| (i.file_type(), version(i));
                    if entry(at).is_some_and(|e| version(&e) != version(&info)) {
                        store.splice(at, 1, &[info]);
                    }
                }
                (Some(at), None) => store.remove(at),
                (None, Some(info)) => store.append(&info),
                (None, None) => {}
            }
            this.show_count();
        });
    }
}

/// Which question about a file is the latest: answers can arrive out of order.
#[derive(Default)]
struct Newest {
    tickets: HashMap<PathBuf, u64>,
    count: u64,
}

impl Newest {
    fn ask(&mut self, path: PathBuf) -> u64 {
        self.count += 1;
        self.tickets.insert(path, self.count);
        self.count
    }

    /// Whether the answer with this ticket counts.
    fn take(&mut self, path: &Path, ticket: u64) -> bool {
        let newest = self.tickets.get(path) == Some(&ticket);
        if newest {
            self.tickets.remove(path);
        }
        newest
    }
}

/// What Enter or a double click on an entry does.
fn activate(inner: &Inner, position: u32) {
    let item = inner.selection.item(position);
    let Some(info) = item.and_downcast::<gio::FileInfo>() else {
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
}

/// Size and time of the last change.
fn version(info: &gio::FileInfo) -> (u64, (u64, u32)) {
    let modified = (
        info.attribute_uint64("time::modified"),
        info.attribute_uint32("time::modified-usec"),
    );
    (info.attribute_uint64("standard::size"), modified)
}

/// What the card of a video or picture file asks for. `None` for everything else.
fn thumbnail_card(info: &gio::FileInfo, path: PathBuf) -> Option<Card> {
    let kind = file_kind(&path);
    if info.file_type() != gio::FileType::Regular
        || !matches!(kind, Some(FileKind::Video | FileKind::Image))
    {
        return None;
    }
    // Asked for only if it is there: GIO warns about reading an attribute that isn't set.
    let valid = info.has_attribute("thumbnail::is-valid") && info.boolean("thumbnail::is-valid");
    let desktop = (valid && info.has_attribute("thumbnail::path"))
        .then(|| info.attribute_byte_string("thumbnail::path"))
        .flatten()
        .map(|path| PathBuf::from(path.as_str()));
    let (size, modified) = version(info);
    let key = CardKey {
        path,
        size,
        modified,
    };
    Some(Card { key, desktop })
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

/// The icon, the name and, on a card, the place for the thumbnail.
struct Parts {
    image: gtk::Image,
    name: gtk::Label,
    picture: Option<gtk::Picture>,
}

/// Finds the parts of what [`entry_widget`] built.
fn parts(entry: &gtk::Widget) -> Option<Parts> {
    let first = entry.first_child()?;
    let name = entry.last_child().and_downcast()?;
    let (image, picture) = match first.downcast::<gtk::Overlay>() {
        Ok(frame) => {
            let image = frame.child()?;
            let picture = image.next_sibling().and_downcast::<gtk::Picture>()?;
            (image, Some(picture))
        }
        Err(image) => (image, None),
    };
    Some(Parts {
        image: image.downcast().ok()?,
        name,
        picture,
    })
}

/// A row (icon, name) or a card (picture or icon, name below).
fn entry_widget(view: View) -> gtk::Box {
    let image = gtk::Image::new();
    let name = gtk::Label::new(None);
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    match view {
        View::List => {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("browser-row");
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_max_width_chars(24);
            row.append(&image);
            row.append(&name);
            row
        }
        View::Cards => {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
            card.add_css_class("browser-card");
            name.set_max_width_chars(12);
            image.set_pixel_size(40);
            // The icon's size is the card's: the picture only fills it, whole, whatever its shape.
            image.set_size_request(96, 72);
            let picture = gtk::Picture::new();
            picture.set_content_fit(gtk::ContentFit::Contain);
            let frame = gtk::Overlay::new();
            frame.set_child(Some(&image));
            frame.add_overlay(&picture);
            card.append(&frame);
            card.append(&name);
            card
        }
    }
}

/// Builds rows or cards, and for files a drag source that offers a `gdk::FileList`.
fn entry_factory(
    view: View,
    dir: Rc<RefCell<PathBuf>>,
    thumbs: Thumbs,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let bound_dir = dir.clone();

    factory.connect_setup(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let entry = entry_widget(view);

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
        entry.add_controller(drag);

        list_item.set_child(Some(&entry));
    });

    let bound_thumbs = thumbs.clone();
    factory.connect_bind(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(info) = list_item.item().and_downcast::<gio::FileInfo>() else {
            return;
        };
        let Some(entry) = list_item.child() else {
            return;
        };
        let Some(parts) = parts(&entry) else {
            return;
        };
        entry.set_tooltip_text(Some(&info.name().to_string_lossy()));
        parts.image.set_icon_name(Some(icon_for(&info)));
        parts.name.set_text(&info.name().to_string_lossy());
        let path = bound_dir.borrow().join(info.name());
        if info.file_type() == gio::FileType::Directory {
            mark_project(list_item, &entry, path, &info);
        } else if let Some(picture) = parts.picture
            && let Some(card) = thumbnail_card(&info, path)
        {
            bound_thumbs.bind(list_item, card, &entry, parts.image, picture);
        }
    });

    factory.connect_unbind(move |_, object| {
        if let Some(list_item) = object.downcast_ref::<gtk::ListItem>() {
            thumbs.unbind(list_item);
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
        if let Some(parts) = parts(&row) {
            (parts.image).set_icon_name(Some("applications-multimedia-symbolic"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_latest_answer_about_a_file_counts() {
        let mut newest = Newest::default();
        let a = Path::new("a");
        let first = newest.ask(a.to_owned());
        let second = newest.ask(a.to_owned());
        let other = newest.ask(PathBuf::from("b"));
        assert!(newest.take(a, second));
        assert!(!newest.take(a, first), "arrived late");
        assert!(newest.take(Path::new("b"), other));
    }
}
