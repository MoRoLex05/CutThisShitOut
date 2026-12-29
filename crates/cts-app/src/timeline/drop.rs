//! Files and media items dragged onto the timeline: an insertion marker, then an import or a new clip.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use cts_core::edit::Command;
use cts_core::model::Sequence;
use cts_core::snap::{SnapTargets, snap};
use cts_core::time::Time;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

use super::Timeline;
use super::drag::{auto_scroll, tolerance};
use super::ghost::{self, Ghost};
use super::hit::HEADER_W;
use crate::app::{App, AppAction, Phase};
use crate::import::MediaDrag;
use crate::window::Ui;

/// Where something dropped at `time` goes, and the snap line to show. Without a timeline yet, at `time`.
fn drop_position(
    sequence: Option<&Sequence>,
    playhead: Time,
    time: Time,
    tolerance: Time,
    edges_on: bool,
) -> (Time, Option<Time>) {
    let time = time.max(Time::ZERO);
    let Some(sequence) = sequence else {
        return (time, None);
    };
    let targets = SnapTargets::collect(sequence, playhead, &[]);
    let (at, hit) = snap(time, &targets, tolerance, edges_on);
    (at, hit.map(|h| h.at))
}

/// What dropping `value` at `at` asks for.
fn drop_action(value: &glib::Value, at: Time) -> Option<AppAction> {
    if let Ok(MediaDrag(media)) = value.get::<MediaDrag>() {
        return Some(AppAction::Edit(Command::AddToTimeline { media, at }));
    }
    let files = value.get::<gdk::FileList>().ok()?;
    // Places without a local path can't be read.
    let paths: Vec<PathBuf> = files.files().iter().filter_map(|f| f.path()).collect();
    (!paths.is_empty()).then_some(AppAction::Import {
        paths,
        place_at: Some(at),
    })
}

/// The pointer while something is dragged over the timeline.
#[derive(Default)]
struct Hover {
    x: f64,
    tick: Option<gtk::TickCallbackId>,
}

fn position_at(app: &App, timeline: &Timeline, x: f64) -> (Time, Option<Time>) {
    let view = timeline.view();
    app.with_state(|s| {
        drop_position(
            s.sequence(),
            s.position(),
            view.x_to_time(x.max(HEADER_W)),
            tolerance(&view),
            s.snapping,
        )
    })
}

fn end(timeline: &Timeline, hover: &RefCell<Hover>) {
    if let Some(tick) = hover.borrow_mut().tick.take() {
        tick.remove();
        ghost::show(timeline, None);
    }
}

pub fn install(app: &App, ui: &Ui) {
    let timeline = ui.timeline.clone();
    let hover: Rc<RefCell<Hover>> = Rc::default();
    let target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
    target.set_types(&[gdk::FileList::static_type(), MediaDrag::static_type()]);

    let motion = {
        let (app, timeline, hover) = (app.clone(), timeline.clone(), hover.clone());
        move |x: f64| {
            if app.with_state(|s| s.phase()) != Phase::Open {
                return gdk::DragAction::empty();
            }
            hover.borrow_mut().x = x;
            if hover.borrow().tick.is_none() {
                let (app, shared) = (app.clone(), hover.clone());
                // Once per frame, also while the pointer rests in a scrolling zone.
                let tick = timeline.add_tick_callback(move |timeline, _| {
                    let x = shared.borrow().x;
                    let dx = auto_scroll(x, f64::from(timeline.width()));
                    if dx != 0.0 {
                        timeline.imp().scroll_by(dx);
                    }
                    let (at, snapped) = position_at(&app, timeline, x);
                    let next = Ghost {
                        marker: Some(at),
                        snap: snapped,
                        ..Ghost::default()
                    };
                    if timeline.imp().ghost.borrow().as_ref() != Some(&next) {
                        ghost::show(timeline, Some(next));
                    }
                    glib::ControlFlow::Continue
                });
                hover.borrow_mut().tick = Some(tick);
            }
            gdk::DragAction::COPY
        }
    };
    let enter = motion.clone();
    target.connect_enter(move |_, x, _| enter(x));
    target.connect_motion(move |_, x, _| motion(x));

    let (t, h) = (timeline.clone(), hover.clone());
    target.connect_leave(move |_| end(&t, &h));

    let (app, t) = (app.clone(), timeline.clone());
    target.connect_drop(move |_, value, x, _| {
        end(&t, &hover);
        if app.with_state(|s| s.phase()) != Phase::Open {
            return false;
        }
        let (at, _) = position_at(&app, &t, x);
        let Some(action) = drop_action(value, at) else {
            return false;
        };
        app.dispatch(action);
        true
    });
    timeline.add_controller(target);
}

#[cfg(test)]
mod tests {
    use cts_core::id::MediaId;
    use gtk::gio;

    use super::*;
    use crate::timeline::sample::sample_project;

    #[test]
    fn drops_snap_to_edges_and_become_actions() {
        let seconds = |s: f64| Time::from_ticks((s * Time::TICKS_PER_SECOND as f64) as i64);
        let project = sample_project(3);
        let sequence = project.sequences.values().next();
        let drop = |t, on| drop_position(sequence, seconds(20.0), seconds(t), seconds(0.2), on);
        assert_eq!(drop(9.1, true), (seconds(9.0), Some(seconds(9.0))));
        assert_eq!(drop(9.1, false), (seconds(9.1), None));
        assert_eq!(drop(-3.0, false), (Time::ZERO, None));

        let media = MediaId::from_u64(1);
        assert_eq!(
            drop_action(&MediaDrag(media).to_value(), seconds(1.0)),
            Some(AppAction::Edit(Command::AddToTimeline {
                media,
                at: seconds(1.0)
            }))
        );
        let files = gdk::FileList::from_array(&[gio::File::for_path("/tmp/a.mp4")]);
        assert_eq!(
            drop_action(&files.to_value(), Time::ZERO),
            Some(AppAction::Import {
                paths: vec!["/tmp/a.mp4".into()],
                place_at: Some(Time::ZERO)
            })
        );
        assert_eq!(drop_action(&5i32.to_value(), Time::ZERO), None);
    }
}
