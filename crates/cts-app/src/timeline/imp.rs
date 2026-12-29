//! The GObject side of the timeline widget: state, snapshot and input.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::OnceLock;

use cts_core::id::{ClipId, MediaId};
use cts_core::time::Time;
use gtk::glib::subclass::Signal;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, gsk};

use super::draw::{Cache, Painter};
use super::ghost::Ghost;
use super::hit::{self, HEADER_W, Hit, Lanes, View};
use super::pictures::{self, Store};
use crate::app::TimelineWant;
use crate::widgets::{CALM, Debounce};

/// Zoom factor of one wheel notch or key press.
const ZOOM_STEP: f64 = 1.25;
/// Pixels scrolled by one wheel notch.
const SCROLL_STEP: f64 = 60.0;

type WantedFn = Box<dyn Fn(Vec<TimelineWant>)>;

struct Content {
    node: Option<gsk::RenderNode>,
    size: (i32, i32),
}

#[derive(Default)]
pub struct Timeline {
    pub(super) lanes: RefCell<Lanes>,
    pub(super) selection: RefCell<HashSet<ClipId>>,
    pub(super) missing: RefCell<HashSet<MediaId>>,
    pub(super) playhead: Cell<Time>,
    pub(super) view: Cell<View>,
    /// Last mouse position over the widget.
    pointer: Cell<Option<(f64, f64)>>,
    /// Set while something is dragged.
    pub(super) ghost: RefCell<Option<Ghost>>,
    /// The drawn lanes, ruler and headers. Kept so that moving the playhead or the mouse only adds a few
    /// rectangles on top.
    content: RefCell<Option<Content>>,
    cache: RefCell<Cache>,
    pub(super) store: RefCell<Store>,
    pub(super) readable: RefCell<HashSet<MediaId>>,
    pub(super) on_wanted: RefCell<Option<WantedFn>>,
    wishes_timer: Debounce,
}

#[glib::object_subclass]
impl ObjectSubclass for Timeline {
    const NAME: &'static str = "CtsTimeline";
    type Type = super::Timeline;
    type ParentType = gtk::Widget;
}

impl ObjectImpl for Timeline {
    fn signals() -> &'static [Signal] {
        static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
        SIGNALS.get_or_init(|| {
            vec![
                Signal::builder("clip-clicked")
                    .param_types([u64::static_type(), gdk::ModifierType::static_type()])
                    .build(),
                Signal::builder("ruler-dragged")
                    .param_types([i64::static_type()])
                    .build(),
                Signal::builder("view-changed").build(),
            ]
        })
    }

    fn constructed(&self) {
        self.parent_constructed();
        let widget = self.obj();
        widget.set_focusable(true);
        widget.set_overflow(gtk::Overflow::Hidden);
        widget.set_has_tooltip(true);
        widget.connect_query_tooltip(|widget, x, y, _, tooltip| {
            let over_corner = widget.hit_at(f64::from(x), f64::from(y)) == Hit::Corner;
            if over_corner {
                tooltip.set_text(Some(
                    "Zoom: Ctrl+scroll, Ctrl+Plus, Ctrl+Minus\n\
                     Scroll: mouse wheel, Page Up, Page Down",
                ));
            }
            over_corner
        });
        self.add_controllers();
    }
}

impl WidgetImpl for Timeline {
    fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
        let size = match orientation {
            gtk::Orientation::Vertical => self.lanes.borrow().height().ceil() as i32,
            _ => (HEADER_W * 3.0) as i32,
        };
        (size, size, -1, -1)
    }

    fn snapshot(&self, snapshot: &gtk::Snapshot) {
        let widget = self.obj();
        let size = (widget.width(), widget.height());
        if self
            .content
            .borrow()
            .as_ref()
            .is_none_or(|c| c.size != size)
        {
            let inner = gtk::Snapshot::new();
            self.paint(&inner, |painter, lanes| {
                painter.content(lanes, &self.selection.borrow(), &self.missing.borrow());
            });
            self.content.replace(Some(Content {
                node: inner.to_node(),
                size,
            }));
        }
        if let Some(node) = self.content.borrow().as_ref().and_then(|c| c.node.as_ref()) {
            snapshot.append_node(node);
        }
        self.paint(snapshot, |painter, lanes| {
            // While dragging, the ghost takes the place of the hover highlight.
            match self.ghost.borrow().as_ref() {
                Some(ghost) => ghost.draw(painter, lanes),
                None => self.paint_hover(painter, lanes),
            }
            painter.playhead(self.playhead.get());
        });
    }

    fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
        self.parent_size_allocate(width, height, baseline);
        self.schedule_wishes();
    }

    fn system_setting_changed(&self, settings: &gtk::SystemSetting) {
        self.cache.borrow_mut().clear();
        self.invalidate();
        self.parent_system_setting_changed(settings);
    }
}

impl Timeline {
    fn paint(&self, snapshot: &gtk::Snapshot, draw: impl FnOnce(&mut Painter, &Lanes)) {
        let widget = self.obj();
        let widget: &gtk::Widget = widget.upcast_ref();
        let mut painter = Painter {
            widget,
            snapshot,
            cache: &mut self.cache.borrow_mut(),
            store: &self.store.borrow(),
            view: self.view.get(),
            width: f64::from(widget.width()),
            height: f64::from(widget.height()),
        };
        draw(&mut painter, &self.lanes.borrow());
    }

    /// Asks for what is missing once nothing has changed for [`CALM`].
    pub(super) fn schedule_wishes(&self) {
        let this = self.obj().downgrade();
        self.wishes_timer.run_after(CALM, move || {
            let Some(this) = this.upgrade() else {
                return;
            };
            let imp = this.imp();
            let width = f64::from(this.width());
            let wants = pictures::wishes(
                &imp.lanes.borrow(),
                imp.view.get(),
                width,
                &imp.store.borrow(),
            );
            if let Some(on_wanted) = &*imp.on_wanted.borrow() {
                on_wanted(wants);
            }
        });
    }

    fn paint_hover(&self, painter: &mut Painter, lanes: &Lanes) {
        let Some((x, y)) = self.pointer.get() else {
            return;
        };
        let Some(lane) = lanes.lane_at(y) else {
            return;
        };
        match hit::hit_test(lanes, &painter.view, x, y) {
            Hit::Gap { range, .. } => painter.hover_gap(lane, range.start, range.end),
            Hit::ClipBody { clip, .. } | Hit::ClipEdge { clip, .. } => {
                if let Some(span) = lane.clips.iter().find(|c| c.id() == clip) {
                    painter.handles(lane, span);
                }
            }
            _ => {}
        }
    }

    /// Throws away the drawn content and redraws.
    pub(super) fn invalidate(&self) {
        self.content.replace(None);
        self.obj().queue_draw();
    }

    pub(super) fn set_view(&self, view: View) {
        if view == self.view.get() {
            return;
        }
        self.view.set(view);
        self.invalidate();
        self.schedule_wishes();
        self.update_cursor();
        self.obj().emit_by_name::<()>("view-changed", &[]);
    }

    pub(super) fn hit_at(&self, x: f64, y: f64) -> Hit {
        hit::hit_test(&self.lanes.borrow(), &self.view.get(), x, y)
    }

    /// Zooms around `x`, or around the middle of the lanes.
    pub(super) fn zoom_step(&self, steps: f64, x: Option<f64>) {
        let middle = (HEADER_W + f64::from(self.obj().width())) / 2.0;
        let factor = ZOOM_STEP.powf(steps);
        self.set_view(self.view.get().zoomed(factor, x.unwrap_or(middle)));
    }

    pub(super) fn scroll_by(&self, dx: f64) {
        let end = self.lanes.borrow().end;
        self.set_view(self.view.get().scrolled_by(dx, end));
    }

    fn update_cursor(&self) {
        // A drag has its own cursor.
        if self.ghost.borrow().is_some() {
            return;
        }
        let name = self
            .pointer
            .get()
            .and_then(|(x, y)| self.hit_at(x, y).cursor_name());
        self.obj().set_cursor_from_name(name);
    }

    fn pointer_moved(&self, at: Option<(f64, f64)>) {
        self.pointer.set(at);
        self.update_cursor();
        // Only the part on top of the cached content changes.
        self.obj().queue_draw();
    }

    fn add_controllers(&self) {
        let widget = self.obj();

        let motion = gtk::EventControllerMotion::new();
        motion.connect_enter(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, x, y| this.pointer_moved(Some((x, y)))
        ));
        motion.connect_motion(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, x, y| this.pointer_moved(Some((x, y)))
        ));
        motion.connect_leave(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.pointer_moved(None)
        ));
        widget.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.connect_scroll(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |controller, dx, dy| {
                // Touchpads report pixels, wheels report notches.
                let pixels = controller.unit() == gdk::ScrollUnit::Surface;
                let ctrl = controller
                    .current_event_state()
                    .contains(gdk::ModifierType::CONTROL_MASK);
                if ctrl {
                    let steps = if pixels { -dy / 50.0 } else { -dy };
                    this.zoom_step(steps, this.pointer.get().map(|p| p.0));
                } else {
                    let delta = if dx.abs() > dy.abs() { dx } else { dy };
                    this.scroll_by(if pixels { delta } else { delta * SCROLL_STEP });
                }
                glib::Propagation::Stop
            }
        ));
        widget.add_controller(scroll);

        let click = gtk::GestureClick::builder().button(0).build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |gesture, _, x, y| {
                this.obj().grab_focus();
                let hit = this.hit_at(x, y);
                let obj = this.obj();
                if gesture.current_button() == gdk::BUTTON_PRIMARY
                    && let Hit::ClipBody { clip, .. } | Hit::ClipEdge { clip, .. } = hit
                {
                    obj.emit_by_name::<()>(
                        "clip-clicked",
                        &[&clip.as_u64(), &gesture.current_event_state()],
                    );
                }
            }
        ));
        widget.add_controller(click);

        let drag = gtk::GestureDrag::new();
        let on_ruler = std::rc::Rc::new(Cell::new(false));
        let scrub = |this: &Timeline, x: f64| {
            let time = this.view.get().x_to_time(x.max(HEADER_W)).max(Time::ZERO);
            this.obj()
                .emit_by_name::<()>("ruler-dragged", &[&time.ticks()]);
        };
        drag.connect_drag_begin(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            on_ruler,
            move |_, x, y| {
                on_ruler.set(matches!(this.hit_at(x, y), Hit::Ruler(_)));
                if on_ruler.get() {
                    scrub(&this, x);
                }
            }
        ));
        drag.connect_drag_update(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |gesture, dx, _| {
                if on_ruler.get()
                    && let Some((x, _)) = gesture.start_point()
                {
                    scrub(&this, x + dx);
                }
            }
        ));
        widget.add_controller(drag);

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let page = (f64::from(this.obj().width()) - HEADER_W) * 0.8;
                match key {
                    gdk::Key::Page_Up => this.scroll_by(-page),
                    gdk::Key::Page_Down => this.scroll_by(page),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        ));
        widget.add_controller(keys);
    }
}
