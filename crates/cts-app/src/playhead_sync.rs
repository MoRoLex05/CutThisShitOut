//! The playhead during playback and while the ruler is dragged.

use std::cell::Cell;
use std::rc::Rc;

use cts_core::time::Time;
use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::app::{App, AppAction, UiUpdate};
use crate::preview::on_screen_at;
use crate::timeline::Timeline;
use crate::timeline::hit::{HEADER_W, View};
use crate::window::Ui;

/// How much of the page before the playhead stays visible after turning to it.
const LEAD: f64 = 0.05;

pub fn install(app: &App, ui: &Ui) {
    let scrubber = app.clone();
    ui.timeline.connect_ruler_dragged(move |_, time| {
        // To the start of the frame under the mouse, which is the one that the preview shows.
        let rate = scrubber.with_state(|s| s.sequence().map(|q| q.settings.frame_rate));
        let on_grid = rate.and_then(|rate| Time::from_frame(time.frame_floor(rate), rate).ok());
        scrubber.dispatch(AppAction::Scrub(on_grid.unwrap_or(time)));
    });

    // Off once the user has scrolled away from the playhead, until the next start.
    let following = Rc::new(Cell::new(false));
    let turning = Rc::new(Cell::new(false));

    let follow = Rc::clone(&following);
    app.subscribe(&[UiUpdate::Playback], move |app| {
        follow.set(app.with_state(|s| s.playing));
    });
    let (follow, by_us) = (Rc::clone(&following), Rc::clone(&turning));
    ui.timeline.connect_view_changed(move |timeline| {
        if !by_us.get() && !is_visible(timeline, timeline.playhead()) {
            follow.set(false);
        }
    });
    let timeline = ui.timeline.clone();
    while_playing(app, &ui.timeline, move |_, time| {
        timeline.set_playhead(time);
        if following.get() && !is_visible(&timeline, time) && !mouse_is_down(&timeline) {
            turning.set(true);
            let lanes = f64::from(timeline.width()) - HEADER_W;
            timeline.set_scroll(page_with(&timeline.view(), lanes, time));
            turning.set(false);
        }
    });
}

/// Calls `follow` with the playhead's position on every refresh of `widget` while playing, and a last time when
/// it has come to rest.
pub fn while_playing(
    app: &App,
    widget: &impl IsA<gtk::Widget>,
    follow: impl Fn(&App, Time) + 'static,
) {
    let widget = widget.clone().upcast::<gtk::Widget>();
    let follow = Rc::new(follow);
    let ticking = Rc::new(Cell::new(false));
    app.subscribe(&[UiUpdate::Playback], move |app| {
        if !app.with_state(|s| s.playing) || ticking.replace(true) {
            return;
        }
        let (app, follow, ticking) = (app.clone(), Rc::clone(&follow), Rc::clone(&ticking));
        widget.add_tick_callback(move |_, clock| {
            let at = on_screen_at(clock);
            // `running` first: if the clock stops in between, one more tick follows.
            let (running, time) = app.with_state(|s| {
                let running = s.playing || s.clock().is_some_and(|clock| clock.is_playing());
                (running, s.position_at(at))
            });
            follow(&app, time);
            ticking.set(running);
            if running {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    });
}

fn is_visible(timeline: &Timeline, time: Time) -> bool {
    let x = timeline.view().time_to_x(time);
    (HEADER_W..=f64::from(timeline.width())).contains(&x)
}

/// The scroll position of the page that begins just before `time`. `lanes` is the width of a page in pixels.
fn page_with(view: &View, lanes: f64, time: Time) -> Time {
    let start = View {
        scroll: time,
        ..*view
    };
    start.x_to_time(HEADER_W - lanes * LEAD).max(Time::ZERO)
}

/// Turning the page during a drag would pull the clip away from under the mouse.
fn mouse_is_down(widget: &impl IsA<gtk::Widget>) -> bool {
    let mouse = widget
        .display()
        .default_seat()
        .and_then(|seat| seat.pointer());
    let surface = widget.native().and_then(|native| native.surface());
    let (Some(mouse), Some(surface)) = (mouse, surface) else {
        return false;
    };
    surface
        .device_position(&mouse)
        .is_some_and(|(_, _, state)| state.contains(gdk::ModifierType::BUTTON1_MASK))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_page_begins_just_before_the_playhead() {
        let secs = |s| Time::from_seconds(s).unwrap();
        let view = View {
            zoom: 100.0,
            scroll: Time::ZERO,
        };
        // 1000 pixels are 10 s, so half a second stays visible before the playhead.
        let scroll = page_with(&view, 1000.0, secs(10));
        assert_eq!(scroll, Time::from_ticks(secs(19).ticks() / 2));
        assert_eq!(page_with(&view, 1000.0, Time::ZERO), Time::ZERO);
    }
}
