//! Picks the frame that is due and shows it (ADR 0003, "Presentation").
//!
//! While playing, frames wait in a [`Queue`]. On each tick of GTK's frame clock, the newest one is shown whose time
//! has come at the moment that the refresh will be *on screen*. After a seek, a step or a drag the new frame is
//! shown as soon as it arrives. The tick callback only runs while playing, so a standing preview costs nothing.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cts_core::time::Time;
use cts_engine::render::Frame;
use gtk::prelude::*;
use gtk::{gdk, glib};

use super::paintable::{FramePaintable, Textures};
use crate::app::{App, AppAction, UiUpdate};

/// Resizing sends the new preview size once it has been stable for this long. GTK scales until then.
const RESIZE_DELAY: Duration = Duration::from_millis(150);

/// The clock at the moment of a decision.
#[derive(Clone, Copy, Debug)]
struct Now {
    /// Playing, or the sound is still fading out after a pause.
    running: bool,
    generation: u64,
    position: Time,
}

struct Waiting<T> {
    generation: u64,
    time: Time,
    frame: T,
}

/// Frames that arrived before their time, earliest first, all of one generation.
struct Queue<T> {
    waiting: VecDeque<Waiting<T>>,
    /// Of the newest frame that arrived.
    generation: Option<u64>,
}

impl<T> Default for Queue<T> {
    fn default() -> Queue<T> {
        Queue {
            waiting: VecDeque::new(),
            generation: None,
        }
    }
}

impl<T> Queue<T> {
    /// Takes a frame from the engine. Returns the one to show at once, if any.
    fn arrive(&mut self, generation: u64, time: Time, frame: T, now: Now) -> Option<(Time, T)> {
        let is_new = self.generation.replace(generation) != Some(generation);
        if is_new {
            self.waiting.clear();
            if !now.running {
                return Some((time, frame)); // A seek, a step or a drag.
            }
        }
        // After an edit, frames are sent again.
        while self.waiting.back().is_some_and(|last| last.time >= time) {
            self.waiting.pop_back();
        }
        self.waiting.push_back(Waiting {
            generation,
            time,
            frame,
        });
        if now.running {
            return None;
        }
        // Stopped: this is the picture at the playhead, or a leftover from playing ahead.
        let due = self.due(now);
        self.waiting.clear();
        due
    }

    /// Takes out the newest frame whose time has come, and drops the ones before it.
    fn due(&mut self, now: Now) -> Option<(Time, T)> {
        // The clock is already past a seek, whose first frame is still on its way.
        self.waiting.retain(|f| f.generation >= now.generation);
        let is_due = |f: &Waiting<T>| f.generation == now.generation && f.time <= now.position;
        let count = self.waiting.iter().take_while(|f| is_due(f)).count();
        let newest = self.waiting.drain(..count).next_back()?;
        Some((newest.time, newest.frame))
    }

    fn reset(&mut self) {
        *self = Queue::default();
    }
}

/// When the refresh that `clock` is working on will be on screen.
pub fn on_screen_at(clock: &gdk::FrameClock) -> Instant {
    // The last frame whose real presentation time is known. It takes a few refreshes to arrive.
    let newest = clock.frame_counter();
    let last = (newest - 8..newest)
        .rev()
        .filter_map(|number| clock.timings(number))
        .find(|timings| timings.presentation_time() != 0)
        .map(|timings| timings.presentation_time() - timings.frame_time());
    let now = glib::monotonic_time();
    let predicted = clock
        .current_timings()
        .map(|timings| timings.predicted_presentation_time() - now);
    let (interval, _) = clock.refresh_info(clock.frame_time());
    Instant::now() + time_to_screen(last, predicted, interval)
}

/// `predicted` is GTK's prediction from now on, `last` how long after its start the last frame was on screen,
/// `interval` the time between refreshes; all in µs.
///
/// GTK takes the compositor's times as they are, but a few compositors (weston without a screen) use a clock
/// that differs by up to seconds. Then a frame seems to be on screen before it was drawn, or ages later, and the
/// prediction is worthless. A frame takes 1.5 refreshes on average, which is also what GTK assumes at first.
fn time_to_screen(last: Option<i64>, predicted: Option<i64>, interval: i64) -> Duration {
    const PLAUSIBLE: std::ops::RangeInclusive<i64> = -20_000..=100_000;
    let trusted = last.is_none_or(|last| PLAUSIBLE.contains(&last));
    let ahead = predicted
        .filter(|ahead| trusted && PLAUSIBLE.contains(ahead))
        .unwrap_or(interval * 3 / 2);
    Duration::from_micros(ahead.max(0).unsigned_abs())
}

struct Presenter {
    app: App,
    picture: gtk::Picture,
    paintable: FramePaintable,
    textures: RefCell<Textures>,
    queue: RefCell<Queue<Frame>>,
    ticking: Cell<bool>,
}

/// Shows the engine's frames in `picture`.
pub fn install(app: &App, picture: &gtk::Picture) {
    let presenter = Rc::new(Presenter {
        app: app.clone(),
        picture: picture.clone(),
        paintable: FramePaintable::default(),
        textures: RefCell::default(),
        queue: RefCell::default(),
        ticking: Cell::new(false),
    });
    picture.set_paintable(Some(&presenter.paintable));

    let this = Rc::clone(&presenter);
    app.set_frame_sink(move |generation, time, frame| {
        // A frame needs an engine, and an engine has a clock.
        let Some(now) = this.now(Instant::now()) else {
            return;
        };
        let due = this.queue.borrow_mut().arrive(generation, time, frame, now);
        this.show(due);
        if now.running {
            this.start_ticking();
        }
    });
    let this = Rc::clone(&presenter);
    app.subscribe(&[UiUpdate::Engine], move |_| {
        // The generations of a new engine start again.
        this.queue.borrow_mut().reset();
    });
    let this = presenter;
    app.subscribe(&[UiUpdate::Playback], move |app| {
        if app.with_state(|s| s.playing) {
            this.start_ticking();
        }
    });
}

impl Presenter {
    /// Always asks for the current clock, because the engine can be replaced.
    fn now(&self, at: Instant) -> Option<Now> {
        self.app.with_state(|s| {
            let clock = s.clock()?;
            // `running` first: if the clock stops in between, one more tick follows.
            Some(Now {
                running: s.playing || clock.is_playing(),
                generation: clock.generation(),
                position: clock.position_at(at),
            })
        })
    }

    fn show(&self, due: Option<(Time, Frame)>) {
        let Some((_time, frame)) = due else {
            return;
        };
        #[cfg(test)]
        super::tests::log_shown(_time, &frame);
        let texture = self.textures.borrow_mut().next(&frame);
        if let Some(texture) = texture {
            self.paintable.show(texture);
        }
    }

    fn start_ticking(self: &Rc<Self>) {
        if self.ticking.replace(true) {
            return;
        }
        let this = Rc::clone(self);
        self.picture.add_tick_callback(move |_, clock| {
            let running = this.tick(on_screen_at(clock));
            this.ticking.set(running);
            if running {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }

    /// `false`: nothing moves any more.
    fn tick(&self, at: Instant) -> bool {
        let Some(now) = self.now(at) else {
            return false;
        };
        #[cfg(test)]
        super::tests::log_tick(at, now.position);
        let due = self.queue.borrow_mut().due(now);
        self.show(due);
        if !now.running {
            self.queue.borrow_mut().waiting.clear();
        }
        now.running
    }
}

/// Tells the engine how many device pixels `area` has. `area` lies under the whole picture.
pub fn report_size(app: &App, area: &gtk::DrawingArea) {
    let app = app.clone();
    let sent = Rc::new(Cell::new((0, 0)));
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let changed = move |area: &gtk::DrawingArea| {
        if let Some(timer) = timer.take() {
            timer.remove();
        }
        let send = {
            let (app, area, sent) = (app.clone(), area.clone(), Rc::clone(&sent));
            move || {
                let size = device_size(&area);
                if size.0 > 0 && size.1 > 0 && sent.replace(size) != size {
                    app.dispatch(AppAction::SetPreviewSize(size.0, size.1));
                }
            }
        };
        let running = Rc::clone(&timer);
        // The first size counts at once, so that the first frame already fits.
        let delay = if sent.get() == (0, 0) {
            Duration::ZERO
        } else {
            RESIZE_DELAY
        };
        let source = glib::timeout_add_local_once(delay, move || {
            running.take();
            send();
        });
        timer.replace(Some(source));
    };
    let on_resize = changed.clone();
    area.connect_resize(move |area, _, _| on_resize(area));
    // `resize` only sees whole scale factors; monitors can have 1.25 or 1.6.
    area.connect_realize(move |area| {
        if let Some(surface) = area.native().and_then(|native| native.surface()) {
            let (changed, area) = (changed.clone(), area.downgrade());
            surface.connect_scale_notify(move |_| {
                if let Some(area) = area.upgrade() {
                    changed(&area);
                }
            });
        }
    });
}

fn device_size(area: &gtk::DrawingArea) -> (u32, u32) {
    let surface = area.native().and_then(|native| native.surface());
    let scale = surface.map_or(1.0, |surface| surface.scale());
    // `as` saturates, and sizes are never negative.
    let pixels = |length: i32| (f64::from(length) * scale).round() as u32;
    (pixels(area.width()), pixels(area.height()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ticks: i64) -> Time {
        Time::from_ticks(ticks)
    }

    fn now(running: bool, generation: u64, position: i64) -> Now {
        Now {
            running,
            generation,
            position: at(position),
        }
    }

    /// Lets frames of generation 1 arrive while playing at 0. The name of a frame is its time.
    fn playing(times: &[i64]) -> Queue<i64> {
        let mut queue = Queue::default();
        for &time in times {
            assert_eq!(queue.arrive(1, at(time), time, now(true, 1, 0)), None);
        }
        queue
    }

    #[test]
    fn implausible_presentation_times_are_not_used() {
        let ms = Duration::from_millis;
        let to_screen = |last, predicted| time_to_screen(last, predicted, 16_000);
        assert_eq!(to_screen(Some(15_000), Some(12_000)), ms(12));
        assert_eq!(to_screen(None, Some(24_000)), ms(24));
        assert_eq!(to_screen(None, None), ms(24));
        assert_eq!(to_screen(Some(-372_000), Some(82_000)), ms(24));
        assert_eq!(to_screen(Some(15_000), Some(9_000_000)), ms(24));
        assert_eq!(to_screen(Some(15_000), Some(-3_000)), ms(0));
    }

    #[test]
    fn the_newest_due_frame_wins() {
        let mut queue = playing(&[0, 10, 20, 30]);
        assert_eq!(queue.due(now(true, 1, 9)), Some((at(0), 0)));
        assert_eq!(queue.due(now(true, 1, 9)), None);
        assert_eq!(queue.due(now(true, 1, 20)), Some((at(20), 20)));
        assert_eq!(queue.due(now(true, 1, 29)), None);
        assert_eq!(queue.due(now(true, 1, 99)), Some((at(30), 30)));
    }

    #[test]
    fn a_resent_frame_replaces_the_ones_that_are_not_earlier() {
        let mut queue = playing(&[0, 10, 20, 30]);
        assert_eq!(queue.arrive(1, at(10), 11, now(true, 1, 0)), None);
        assert_eq!(queue.due(now(true, 1, 99)), Some((at(10), 11)));
    }

    #[test]
    fn a_seek_while_playing_waits_for_its_own_clock() {
        let mut queue = playing(&[0, 10, 20]);
        // The clock has jumped, the frame isn't here yet: nothing old may flash up.
        assert_eq!(queue.due(now(true, 2, 500)), None);
        let mut queue = playing(&[0, 10, 20]);
        assert_eq!(queue.arrive(2, at(5), 5, now(true, 1, 100)), None);
        assert_eq!(queue.due(now(true, 1, 100)), None);
        assert_eq!(queue.due(now(true, 2, 5)), Some((at(5), 5)));
    }

    #[test]
    fn standing_shows_the_first_frame_of_every_seek() {
        let mut queue = Queue::default();
        // Scrubbing back: the clock may be ahead of or behind the frame.
        for (generation, time, clock) in [(1, 50, 50), (2, 40, 10), (3, 10, 10)] {
            let shown = queue.arrive(generation, at(time), time, now(false, 3, clock));
            assert_eq!(shown, Some((at(time), time)));
        }
        // Sent again, for example after a resize.
        let again = queue.arrive(3, at(10), 11, now(false, 3, 10));
        assert_eq!(again, Some((at(10), 11)));
    }

    #[test]
    fn frames_decoded_ahead_are_not_shown_after_a_pause() {
        let mut queue = playing(&[0, 10, 20]);
        assert_eq!(
            queue.arrive(1, at(30), 30, now(false, 1, 12)),
            Some((at(10), 10))
        );
        assert!(queue.waiting.is_empty());
        assert_eq!(queue.arrive(1, at(40), 40, now(false, 1, 12)), None);
        assert_eq!(
            queue.arrive(1, at(10), 10, now(false, 1, 12)),
            Some((at(10), 10))
        );
    }
}
