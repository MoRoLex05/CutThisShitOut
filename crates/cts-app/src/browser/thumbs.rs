//! Thumbnails of the cards. Only cards on screen ask for one, after scrolling has calmed down.
//!
//! [`Cards`] is the bookkeeping: which card shows which file, what has arrived and what to ask for. [`Thumbs`]
//! holds the widgets and talks to GTK.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cts_engine::pictures::{CardKey, Made, PICTURE_SIZE, PicturesEvent, Wanted};
use gtk::gdk_pixbuf::Pixbuf;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::widgets::{CALM, Debounce, texture_of};

/// Textures kept, the least recently used go first. At most [`PICTURE_SIZE`] x 4 = 230 kB each, so 59 MB; GTK keeps
/// about 100 cards bound, so this must stay well above that.
const MAX_TEXTURES: usize = 256;
/// A file is only given to the picture service once it has been left alone this long: one that is written in
/// bursts would be tried after every pause.
const SETTLED: Duration = Duration::from_secs(3);
/// Cards this far above or below the view are asked for too, in pixels.
const MARGIN: f32 = 100.0;

/// What a bound card wants to show.
#[derive(Clone, Debug)]
pub struct Card {
    /// The version of the file. A file that changes gets a new key, and with it another try.
    pub key: CardKey,
    /// The desktop's own thumbnail, if it has an up-to-date one.
    pub desktop: Option<PathBuf>,
}

/// What to do about the cards on screen that have no picture yet.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// For the picture service, in screen order.
    pub make: Vec<CardKey>,
    /// Desktop thumbnails to load.
    pub load: Vec<(CardKey, PathBuf)>,
    /// Some file was changed too recently: ask again after this long.
    pub wait: Option<Duration>,
}

/// What is known about one version of a file. Nothing is known about one that isn't listed.
enum State {
    /// The desktop's thumbnail is being read.
    Loading,
    /// It couldn't be read: the service makes the picture instead.
    NoDesktop,
    /// No picture can be made.
    Failed,
    Ready {
        texture: gdk::Texture,
        used: u64,
    },
}

/// How long until a file changed at `modified` counts as settled. `None` if it does. Both times since 1970.
fn settles_in(modified: (u64, u32), now: Duration) -> Option<Duration> {
    let (seconds, microseconds) = modified;
    let modified = Duration::new(seconds, microseconds.saturating_mul(1000));
    let wait = modified.checked_add(SETTLED)?.checked_sub(now)?;
    // Much later than now is a wrong clock, not a file that is being written.
    (!wait.is_zero() && wait <= 2 * SETTLED).then_some(wait)
}

#[derive(Default)]
pub struct Cards {
    /// By slot, one for each list item of the view.
    bound: HashMap<usize, Card>,
    files: HashMap<CardKey, State>,
    clock: u64,
}

impl Cards {
    pub fn bind(&mut self, slot: usize, card: Card) {
        self.bound.insert(slot, card);
    }

    pub fn unbind(&mut self, slot: usize) {
        self.bound.remove(&slot);
    }

    /// The picture for the card in `slot`, if there is one.
    pub fn picture(&mut self, slot: usize) -> Option<gdk::Texture> {
        let key = &self.bound.get(&slot)?.key;
        let Some(State::Ready { texture, used }) = self.files.get_mut(key) else {
            return None;
        };
        self.clock += 1;
        *used = self.clock;
        Some(texture.clone())
    }

    /// The slots that show this version of a file right now.
    pub fn showing<'a>(&'a self, key: &'a CardKey) -> impl Iterator<Item = usize> + 'a {
        let bound = self.bound.iter();
        bound
            .filter(move |(_, card)| card.key == *key)
            .map(|(slot, _)| *slot)
    }

    /// `now` is the time since 1970.
    pub fn plan(&mut self, on_screen: &[usize], now: Duration) -> Plan {
        let mut plan = Plan::default();
        for slot in on_screen {
            let Some(Card { key, desktop }) = self.bound.get(slot) else {
                continue;
            };
            match (self.files.get(key), desktop) {
                (None, Some(file)) => {
                    plan.load.push((key.clone(), file.clone()));
                    self.files.insert(key.clone(), State::Loading);
                }
                (None | Some(State::NoDesktop), _) => match settles_in(key.modified, now) {
                    Some(wait) => plan.wait = Some(plan.wait.map_or(wait, |w| w.min(wait))),
                    None => plan.make.push(key.clone()),
                },
                (Some(State::Loading | State::Failed | State::Ready { .. }), _) => {}
            }
        }
        plan
    }

    fn insert(&mut self, key: CardKey, texture: gdk::Texture) {
        self.clock += 1;
        let used = self.clock;
        self.files.insert(key, State::Ready { texture, used });
        let ready = self.files.iter().filter_map(|(key, state)| match state {
            State::Ready { used, .. } => Some((*used, key)),
            _ => None,
        });
        if ready.clone().count() > MAX_TEXTURES
            && let Some(oldest) = ready.min_by_key(|(used, _)| *used).map(|(_, k)| k.clone())
        {
            self.files.remove(&oldest);
        }
    }

    /// The service's answer, `None` if no picture can be made.
    pub fn made(&mut self, key: &CardKey, texture: Option<gdk::Texture>) {
        match texture {
            Some(texture) => self.insert(key.clone(), texture),
            None => {
                self.files.insert(key.clone(), State::Failed);
            }
        }
    }

    /// The desktop's thumbnail has been read, or not.
    pub fn loaded(&mut self, key: &CardKey, texture: Option<gdk::Texture>) {
        match texture {
            Some(texture) => self.insert(key.clone(), texture),
            None => {
                self.files.insert(key.clone(), State::NoDesktop);
            }
        }
    }
}

/// Reads a desktop thumbnail, no larger than the picture service's pictures: they can be 1024 pixels wide. Reads the
/// disk: not for the UI thread.
fn read_thumbnail(file: &Path) -> Option<gdk::Texture> {
    let (max_width, max_height) = (PICTURE_SIZE.0 as i32, PICTURE_SIZE.1 as i32);
    let (_, width, height) = Pixbuf::file_info(file)?;
    let pixbuf = if width > max_width || height > max_height {
        Pixbuf::from_file_at_scale(file, max_width, max_height, true)
    } else {
        Pixbuf::from_file(file)
    }
    .ok()?;
    let format = if pixbuf.has_alpha() {
        gdk::MemoryFormat::R8g8b8a8
    } else {
        gdk::MemoryFormat::R8g8b8
    };
    let stride = pixbuf.rowstride() as usize;
    let bytes = pixbuf.read_pixel_bytes();
    let texture = gdk::MemoryTexture::new(pixbuf.width(), pixbuf.height(), format, &bytes, stride);
    Some(texture.upcast())
}

struct Widgets {
    item: glib::WeakRef<gtk::ListItem>,
    card: glib::WeakRef<gtk::Widget>,
    image: gtk::Image,
    picture: gtk::Picture,
}

type WantedHandler = Box<dyn Fn(Vec<CardKey>)>;

#[derive(Default)]
struct Inner {
    cards: RefCell<Cards>,
    widgets: RefCell<HashMap<usize, Widgets>>,
    /// Where the cards scroll.
    viewport: glib::WeakRef<gtk::ScrolledWindow>,
    timer: Debounce,
    /// The service has a wish list of ours that isn't empty.
    sent: Cell<bool>,
    on_wanted: RefCell<Option<WantedHandler>>,
}

/// Cloning gives another handle.
#[derive(Clone, Default)]
pub struct Thumbs(Rc<Inner>);

fn slot_of(item: &gtk::ListItem) -> usize {
    item.as_ptr() as usize
}

/// Shows the picture instead of the type icon.
fn show(widgets: &Widgets, texture: &gdk::Texture) {
    widgets.picture.set_paintable(Some(texture));
    // Not hidden: the icon's size is what gives the card its size.
    widgets.image.set_opacity(0.0);
}

impl Thumbs {
    /// Follows scrolling and resizing of `viewport`.
    pub fn watch(&self, viewport: &gtk::ScrolledWindow) {
        self.0.viewport.set(Some(viewport));
        let adjustment = viewport.vadjustment();
        let this = self.downgrade();
        adjustment.connect_value_changed(move |_| Thumbs::with(&this, Thumbs::schedule));
        let this = self.downgrade();
        adjustment.connect_changed(move |_| Thumbs::with(&this, Thumbs::schedule));
    }

    fn downgrade(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    fn with(weak: &Weak<Inner>, act: impl FnOnce(&Thumbs)) {
        if let Some(inner) = weak.upgrade() {
            act(&Thumbs(inner));
        }
    }

    /// Gets the whole list of files to make pictures of, most important first.
    pub fn connect_wanted(&self, handler: impl Fn(Vec<CardKey>) + 'static) {
        self.0.on_wanted.replace(Some(Box::new(handler)));
        self.schedule();
    }

    /// A card for a video or picture file has appeared. The type icon stays until there is a picture.
    pub fn bind(
        &self,
        item: &gtk::ListItem,
        card: Card,
        widget: &gtk::Widget,
        image: gtk::Image,
        picture: gtk::Picture,
    ) {
        let slot = slot_of(item);
        let widgets = Widgets {
            item: item.downgrade(),
            card: widget.downgrade(),
            image,
            picture,
        };
        let mut cards = self.0.cards.borrow_mut();
        cards.bind(slot, card);
        match cards.picture(slot) {
            Some(texture) => show(&widgets, &texture),
            None => self.schedule(),
        }
        self.0.widgets.borrow_mut().insert(slot, widgets);
    }

    /// The card goes on to another file, or none.
    pub fn unbind(&self, item: &gtk::ListItem) {
        let slot = slot_of(item);
        if let Some(widgets) = self.0.widgets.borrow_mut().remove(&slot) {
            widgets.picture.set_paintable(gdk::Paintable::NONE);
            widgets.image.set_opacity(1.0);
            self.0.cards.borrow_mut().unbind(slot);
            self.schedule();
        }
    }

    /// Nothing is wanted any more: another folder, the list view, or the browser is out of sight.
    pub fn clear(&self) {
        self.0.timer.cancel();
        self.send(Vec::new());
    }

    /// Asks again, once nothing has changed for a moment.
    pub fn schedule(&self) {
        self.ask_after(CALM);
    }

    fn ask_after(&self, delay: Duration) {
        let this = self.downgrade();
        let ask = move || Thumbs::with(&this, Thumbs::ask);
        self.0.timer.run_after(delay, ask);
    }

    fn send(&self, keys: Vec<CardKey>) {
        let empty = keys.is_empty();
        if empty && !self.0.sent.get() {
            return;
        }
        self.0.sent.set(!empty);
        if let Some(handler) = &*self.0.on_wanted.borrow() {
            handler(keys);
        }
    }

    /// The slots of the cards in sight, in the order of the files.
    fn on_screen(&self) -> Vec<usize> {
        let Some(viewport) = self.0.viewport.upgrade() else {
            return Vec::new();
        };
        let height = viewport.height() as f32;
        let mut found: Vec<(u32, usize)> = Vec::new();
        for (slot, widgets) in self.0.widgets.borrow().iter() {
            // GTK keeps more cards than are in sight.
            let visible = widgets.card.upgrade().is_some_and(|card| {
                card.is_mapped()
                    && card.compute_bounds(&viewport).is_some_and(|bounds| {
                        bounds.y() < height + MARGIN && bounds.y() + bounds.height() > -MARGIN
                    })
            });
            if let Some(item) = widgets.item.upgrade().filter(|_| visible) {
                found.push((item.position(), *slot));
            }
        }
        found.sort_unstable();
        found.into_iter().map(|(_, slot)| slot).collect()
    }

    fn ask(&self) {
        let on_screen = self.on_screen();
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default();
        let plan = self.0.cards.borrow_mut().plan(&on_screen, now);
        for (key, file) in plan.load {
            self.load_desktop(key, file);
        }
        if let Some(wait) = plan.wait {
            self.ask_after(wait);
        }
        self.send(plan.make);
    }

    /// Reads a desktop thumbnail off the main thread.
    fn load_desktop(&self, key: CardKey, file: PathBuf) {
        let this = self.downgrade();
        glib::spawn_future_local(async move {
            let loaded = gio::spawn_blocking(move || read_thumbnail(&file)).await;
            let texture = loaded.ok().flatten();
            Thumbs::with(&this, |this| {
                let failed = texture.is_none();
                this.0.cards.borrow_mut().loaded(&key, texture);
                if failed {
                    this.schedule(); // The service makes it instead.
                } else {
                    this.arrived(&key);
                }
            });
        });
    }

    /// The files whose card shows a picture.
    #[cfg(test)]
    pub fn pictured(&self) -> Vec<PathBuf> {
        let cards = self.0.cards.borrow();
        let widgets = self.0.widgets.borrow();
        let shown = widgets
            .iter()
            .filter(|(_, w)| w.picture.paintable().is_some());
        let mut paths: Vec<PathBuf> = shown
            .filter_map(|(slot, _)| Some(cards.bound.get(slot)?.key.path.clone()))
            .collect();
        paths.sort();
        paths
    }

    /// Takes the service's answer for a card.
    pub fn picture_made(&self, event: &PicturesEvent) {
        let Wanted::Card(key) = &event.wanted else {
            return;
        };
        let texture = match &event.made {
            Made::Picture(frame) => Some(texture_of(frame)),
            Made::NotPossible => None,
            Made::Waveform { .. } => return,
        };
        self.0.cards.borrow_mut().made(key, texture);
        self.arrived(key);
    }

    /// Puts what has arrived on the cards that still want it.
    fn arrived(&self, key: &CardKey) {
        let mut cards = self.0.cards.borrow_mut();
        let slots: Vec<usize> = cards.showing(key).collect();
        let widgets = self.0.widgets.borrow();
        for slot in &slots {
            if let (Some(texture), Some(widgets)) = (cards.picture(*slot), widgets.get(slot)) {
                show(widgets, &texture);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::TestDir;

    const LATER: Duration = Duration::from_secs(1000);

    fn texture() -> gdk::Texture {
        let bytes = glib::Bytes::from_static(&[0; 4]);
        gdk::MemoryTexture::new(1, 1, gdk::MemoryFormat::R8g8b8a8, &bytes, 4).upcast()
    }

    fn key(name: &str, size: u64) -> CardKey {
        CardKey {
            path: PathBuf::from(name),
            size,
            modified: (1, 0),
        }
    }

    fn card(name: &str, size: u64) -> Card {
        Card {
            key: key(name, size),
            desktop: None,
        }
    }

    fn make(cards: &mut Cards, on_screen: &[usize]) -> Vec<CardKey> {
        cards.plan(on_screen, LATER).make
    }

    #[test]
    fn what_is_wanted_follows_the_bound_cards() {
        let mut cards = Cards::default();
        cards.bind(1, card("a", 1));
        cards.bind(2, card("b", 1));
        assert_eq!(make(&mut cards, &[2, 1]), [key("b", 1), key("a", 1)]);
        cards.unbind(2);
        assert_eq!(make(&mut cards, &[2, 1]), [key("a", 1)]);
        // Leaving a folder unbinds everything.
        cards.unbind(1);
        assert_eq!(cards.plan(&[1, 2], LATER), Plan::default());
    }

    #[test]
    fn a_late_picture_never_shows_on_a_reused_card() {
        let mut cards = Cards::default();
        cards.bind(1, card("a", 1));
        make(&mut cards, &[1]);
        cards.unbind(1);
        cards.bind(1, card("b", 1));
        cards.made(&key("a", 1), Some(texture()));
        assert_eq!(cards.showing(&key("a", 1)).count(), 0);
        assert!(cards.picture(1).is_none());
        // Back again, it is there without asking.
        cards.bind(1, card("a", 1));
        assert!(cards.picture(1).is_some());
        assert_eq!(cards.plan(&[1], LATER), Plan::default());
    }

    #[test]
    fn a_changed_file_gets_another_try() {
        let mut cards = Cards::default();
        cards.bind(1, card("a", 1));
        make(&mut cards, &[1]);
        cards.made(&key("a", 1), None);
        assert!(make(&mut cards, &[1]).is_empty());
        cards.bind(1, card("a", 2));
        assert_eq!(make(&mut cards, &[1]), [key("a", 2)]);
        // It changes again before the answer: that one is for the old version.
        cards.bind(1, card("a", 3));
        cards.made(&key("a", 2), Some(texture()));
        assert!(cards.picture(1).is_none());
        assert_eq!(make(&mut cards, &[1]), [key("a", 3)]);
    }

    #[test]
    fn a_file_that_was_just_written_waits_until_it_is_left_alone() {
        let mut cards = Cards::default();
        cards.bind(1, card("a", 1));
        let mut young = card("b", 1);
        young.key.modified = (100, 500_000);
        cards.bind(2, young.clone());
        let at = |millis| Duration::from_millis(millis);
        let plan = cards.plan(&[1, 2], at(101_000));
        assert_eq!(plan.make, [key("a", 1)]);
        assert_eq!(plan.wait, Some(at(2_500)));
        let plan = cards.plan(&[2], at(103_500));
        assert_eq!((plan.make, plan.wait), (vec![young.key], None));
        // A time far in the future doesn't hold a file back for ever.
        assert_eq!(settles_in((5000, 0), at(1_000)), None);
        assert_eq!(settles_in((u64::MAX, 999_999), at(1_000)), None);
    }

    #[test]
    fn the_desktop_thumbnail_goes_first() {
        let mut cards = Cards::default();
        let with = Card {
            desktop: Some(PathBuf::from("thumb.png")),
            ..card("a", 1)
        };
        cards.bind(1, with);
        let plan = cards.plan(&[1], LATER);
        assert_eq!(plan.load, [(key("a", 1), PathBuf::from("thumb.png"))]);
        assert!(plan.make.is_empty());
        assert_eq!(cards.plan(&[1], LATER), Plan::default(), "being loaded");
        cards.loaded(&key("a", 1), None);
        assert_eq!(make(&mut cards, &[1]), [key("a", 1)]);
    }

    #[test]
    fn large_desktop_thumbnails_are_scaled_down() {
        let dir = TestDir::new();
        let file = dir.path().join("thumb.png");
        for (size, expected) in [
            ((1024, 576), (320, 180)),
            ((576, 1024), (101, 180)),
            ((128, 72), (128, 72)),
        ] {
            let bytes = glib::Bytes::from_owned(vec![200; size.0 * size.1 * 4]);
            let format = gdk::MemoryFormat::R8g8b8a8;
            let (width, height) = (size.0 as i32, size.1 as i32);
            gdk::MemoryTexture::new(width, height, format, &bytes, size.0 * 4)
                .save_to_png(&file)
                .unwrap();
            let texture = read_thumbnail(&file).unwrap();
            assert_eq!((texture.width(), texture.height()), expected);
        }
        std::fs::write(&file, b"not a picture").unwrap();
        assert!(read_thumbnail(&file).is_none());
    }

    #[test]
    fn the_least_recently_used_texture_goes() {
        let mut cards = Cards::default();
        for i in 0..MAX_TEXTURES as u64 {
            cards.insert(key("a", i), texture());
        }
        cards.bind(1, card("a", 0));
        assert!(cards.picture(1).is_some());
        cards.made(&key("c", 0), None);
        cards.insert(key("b", 0), texture());
        assert_eq!(cards.files.len(), MAX_TEXTURES + 1);
        assert!(cards.files.contains_key(&key("a", 0)));
        assert!(!cards.files.contains_key(&key("a", 1)));
    }
}
