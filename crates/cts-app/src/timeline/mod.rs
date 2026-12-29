//! The timeline widget (ADR 0001): draws a project's first sequence and reports clicks. It never edits.
//!
//! It takes plain data through the setters and tells the app what the user did through signals.

pub mod bind;
pub mod drag;
mod draw;
pub mod drop;
pub mod ghost;
pub mod hit;
mod imp;
mod pictures;
#[cfg(test)]
pub mod sample;

use std::collections::HashSet;
use std::sync::Arc;

use cts_core::id::{ClipId, MediaId};
use cts_core::model::Project;
use cts_core::time::Time;
use cts_engine::pictures::{Made, PicturesEvent, Wanted};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

use crate::app::TimelineWant;
use crate::widgets::texture_of;
use hit::{Hit, Lanes, View};

glib::wrapper! {
    pub struct Timeline(ObjectSubclass<imp::Timeline>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Timeline {
    fn default() -> Timeline {
        glib::Object::new()
    }
}

impl Timeline {
    pub fn new() -> Timeline {
        Timeline::default()
    }

    /// Shows the first sequence of `project`. Zoom and scroll stay as they are.
    pub fn set_project(&self, project: &Project) {
        let imp = self.imp();
        imp.lanes.replace(Lanes::from_project(project));
        imp.store.borrow_mut().set_media(project);
        imp.invalidate();
        imp.schedule_wishes();
        self.queue_resize();
    }

    /// Cheap: only the line is drawn anew.
    pub fn set_playhead(&self, time: Time) {
        if self.imp().playhead.replace(time) != time {
            self.queue_draw();
        }
    }

    pub fn playhead(&self) -> Time {
        self.imp().playhead.get()
    }

    pub fn set_selection(&self, selection: HashSet<ClipId>) {
        if *self.imp().selection.borrow() != selection {
            self.imp().selection.replace(selection);
            self.imp().invalidate();
        }
    }

    pub fn set_missing_media(&self, missing: HashSet<MediaId>) {
        if *self.imp().missing.borrow() != missing {
            self.imp().missing.replace(missing);
            self.imp().invalidate();
        }
    }

    /// Which files can be read. A change asks for pictures again.
    pub fn set_readable_media(&self, readable: HashSet<MediaId>) {
        if *self.imp().readable.borrow() != readable {
            self.imp().readable.replace(readable);
            self.imp().schedule_wishes();
        }
    }

    /// Called with everything that is on screen and not there yet, once scrolling, zooming and editing have
    /// calmed down.
    pub fn connect_pictures_wanted(&self, f: impl Fn(Vec<TimelineWant>) + 'static) {
        self.imp().on_wanted.replace(Some(Box::new(f)));
    }

    /// A picture or a waveform has arrived.
    pub fn picture_made(&self, event: &PicturesEvent) {
        let imp = self.imp();
        match (&event.wanted, &event.made) {
            (Wanted::Slot { source, second }, Made::Picture(frame)) => {
                let mut store = imp.store.borrow_mut();
                store.insert(source.media, *second, texture_of(frame));
            }
            (Wanted::Waveform(source), Made::Waveform { peaks, complete }) => {
                let mut store = imp.store.borrow_mut();
                store.set_peaks(source.media, Arc::clone(peaks), *complete);
            }
            _ => return,
        }
        imp.invalidate();
    }

    /// Pixels per second.
    pub fn zoom(&self) -> f64 {
        self.imp().view.get().zoom
    }

    /// Sets the zoom (clamped), keeping the left edge.
    pub fn set_zoom(&self, zoom: f64) {
        self.imp().set_view(View {
            zoom: hit::clamp_zoom(zoom),
            ..self.imp().view.get()
        });
    }

    /// The time at the left edge.
    pub fn scroll(&self) -> Time {
        self.imp().view.get().scroll
    }

    pub fn set_scroll(&self, scroll: Time) {
        self.imp().set_view(View {
            scroll: scroll.max(Time::ZERO),
            ..self.imp().view.get()
        });
    }

    /// Zooms one step in (positive) or out around the middle.
    pub fn zoom_step(&self, steps: f64) {
        self.imp().zoom_step(steps, None);
    }

    /// The current view, for turning pixels into times (drag and drop).
    pub fn view(&self) -> View {
        self.imp().view.get()
    }

    /// What is at a point in widget coordinates. [`Hit::cursor_name`] is the cursor shown there.
    pub fn hit_at(&self, x: f64, y: f64) -> Hit {
        self.imp().hit_at(x, y)
    }

    /// Zoom or scroll changed.
    pub fn connect_view_changed(&self, f: impl Fn(&Timeline) + 'static) {
        self.connect_local("view-changed", false, move |args| {
            f(&args[0].get::<Timeline>().expect("signal sender"));
            None
        });
    }

    pub fn connect_clip_clicked(&self, f: impl Fn(&Timeline, ClipId, gdk::ModifierType) + 'static) {
        self.connect_local("clip-clicked", false, move |args| {
            f(
                &args[0].get::<Timeline>().expect("signal sender"),
                ClipId::from_u64(args[1].get().expect("clip id")),
                args[2].get().expect("modifiers"),
            );
            None
        });
    }

    /// The user pressed or dragged on the ruler. The widget does not move its playhead by itself.
    pub fn connect_ruler_dragged(&self, f: impl Fn(&Timeline, Time) + 'static) {
        self.connect_local("ruler-dragged", false, move |args| {
            f(
                &args[0].get::<Timeline>().expect("signal sender"),
                Time::from_ticks(args[1].get().expect("ticks")),
            );
            None
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::timeline::sample::{fill_with_pictures, sample_project};

    /// Needs a display (a headless compositor is enough). Prints redraw times for 500 clips.
    #[test]
    #[ignore = "needs a Wayland or X display"]
    fn redraw_time_with_500_clips() {
        gtk::init().expect("a display");
        let timeline = Timeline::new();
        let window = gtk::Window::builder()
            .default_width(1280)
            .default_height(160)
            .child(&timeline)
            .build();
        window.present();
        timeline.set_project(&sample_project(250));
        let context = glib::MainContext::default();
        let until = Instant::now() + std::time::Duration::from_secs(1);
        while Instant::now() < until {
            context.iteration(false);
        }
        let renderer = window.native().and_then(|n| n.renderer()).unwrap();
        let paintable = gtk::WidgetPaintable::new(Some(&timeline));
        let (w, h) = (f64::from(timeline.width()), f64::from(timeline.height()));
        println!("widget {w}x{h}, renderer {}", renderer.type_().name());

        // The imp's snapshot, without GTK's own per-widget node cache in between.
        let draw = || {
            let snapshot = gtk::Snapshot::new();
            gtk::subclass::widget::WidgetImpl::snapshot(timeline.imp(), &snapshot);
            snapshot.to_node().unwrap()
        };
        // Zoomed out until all 500 clips are on screen, then the default zoom; then the same with pictures.
        let zooms = [
            ("all 500 visible", 1.3),
            ("most names on screen", 9.0),
            ("shortest clips with a picture", 12.5),
            ("default zoom", 60.0),
        ];
        for (with_pictures, (what, zoom)) in [false, true]
            .into_iter()
            .flat_map(|p| zooms.map(|z| (p, z)))
        {
            if with_pictures {
                fill_with_pictures(&timeline);
            }
            timeline.set_zoom(zoom);
            let mut times = [0.0f64; 3];
            const N: u32 = 50;
            for i in 0..N {
                timeline.imp().invalidate();
                let start = Instant::now();
                let node = draw();
                times[0] += start.elapsed().as_secs_f64();

                let start = Instant::now();
                timeline.set_playhead(Time::from_seconds(i64::from(i)).unwrap());
                draw();
                times[1] += start.elapsed().as_secs_f64();

                let start = Instant::now();
                let texture = renderer.render_texture(&node, None);
                // Reading a pixel back makes sure the GPU has finished.
                let mut data = vec![0u8; texture.width() as usize * texture.height() as usize * 4];
                texture.download(&mut data, texture.width() as usize * 4);
                times[2] += start.elapsed().as_secs_f64();
            }
            let ms = times.map(|t| t * 1000.0 / f64::from(N));
            println!(
                "{what}, pictures: {with_pictures}: rebuild {:.2} ms, playhead-only {:.3} ms, render + readback {:.2} ms",
                ms[0], ms[1], ms[2]
            );
        }

        if let Ok(path) = std::env::var("CTS_TIMELINE_PNG") {
            timeline.set_zoom(60.0);
            timeline.set_scroll(Time::ZERO);
            timeline.set_playhead(Time::from_seconds(4).unwrap());
            timeline.set_selection([ClipId::from_u64(3), ClipId::from_u64(4)].into());
            timeline.set_missing_media([MediaId::from_u64(3)].into());
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, w, h);
            gtk::subclass::widget::WidgetImpl::snapshot(timeline.imp(), &snapshot);
            let node = snapshot.to_node().unwrap();
            renderer
                .render_texture(&node, None)
                .save_to_png(path)
                .unwrap();
        }
    }
}
