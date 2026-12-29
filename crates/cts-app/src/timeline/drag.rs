//! Moving and trimming clips with the mouse.
//!
//! [`Session`] is one drag without any GTK: from a pointer time it works out the command, runs it on a copy of
//! the project and describes the result for the ghost. The gesture below feeds it at most once per frame and
//! sends the command once, on release. Escape cancels.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use cts_core::edit::{Command, Edge};
use cts_core::id::{ClipId, RandomIds, TrackId};
use cts_core::model::{Clip, ClipContent, Project, Sequence};
use cts_core::snap::{SnapHit, SnapTargets, snap, snap_move};
use cts_core::time::{Time, TimeRange};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

use super::Timeline;
use super::ghost::{self, Ghost};
use super::hit::{self, HEADER_W, Hit, View};
use crate::app::{App, AppAction, DragPreview, Phase, UiUpdate};
use crate::window::Ui;

/// Snap tolerance on screen.
const SNAP_PIXELS: f64 = 8.0;
/// The pointer has to go this far before a press becomes a drag.
const THRESHOLD: f64 = 6.0;
/// Width of the zones at both sides that scroll, and the fastest scroll in pixels per frame.
const SCROLL_ZONE: f64 = 40.0;
const SCROLL_SPEED: f64 = 18.0;

/// The snap tolerance as a time at this zoom.
pub(super) fn tolerance(view: &View) -> Time {
    Time::from_ticks((SNAP_PIXELS / view.zoom * Time::TICKS_PER_SECOND as f64) as i64)
}

/// How far to scroll this frame with the pointer at `x`; 0 in the middle of the timeline.
pub(super) fn auto_scroll(x: f64, width: f64) -> f64 {
    let left = HEADER_W + SCROLL_ZONE - x;
    let right = x - (width - SCROLL_ZONE);
    let depth = if left > 0.0 { -left } else { right.max(0.0) };
    (depth / SCROLL_ZONE).clamp(-1.0, 1.0) * SCROLL_SPEED
}

fn end_of(clip: &Clip) -> Time {
    Time::from_ticks(clip.start.ticks().saturating_add(clip.duration.ticks()))
}

fn minus(a: Time, b: Time) -> Time {
    Time::from_ticks(a.ticks().saturating_sub(b.ticks()))
}

fn is_audio(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Audio { .. })
}

/// The one sequence of a project that has a drag running on it.
fn sequence_of(project: &Project) -> Option<&Sequence> {
    project.sequences.values().next()
}

/// The parts of `old` that `new` doesn't cover. Both sorted and free of overlaps.
fn subtract(old: &[TimeRange], new: &[TimeRange]) -> Vec<TimeRange> {
    let mut left = Vec::new();
    let mut first = 0;
    for range in old {
        while new.get(first).is_some_and(|n| n.end <= range.start) {
            first += 1;
        }
        let mut start = range.start;
        for n in new[first..].iter().take_while(|n| n.start < range.end) {
            if n.start > start {
                left.push(TimeRange {
                    start,
                    end: n.start,
                });
            }
            start = start.max(n.end);
        }
        if start < range.end {
            left.push(TimeRange {
                start,
                end: range.end,
            });
        }
    }
    left
}

/// What the other clips lose between `before` and `after`.
fn overwritten(before: &Sequence, after: &Sequence, group: &[ClipId]) -> Vec<(TrackId, TimeRange)> {
    let others = |sequence: &Sequence, track| -> Vec<TimeRange> {
        sequence
            .clips_on(track)
            .into_iter()
            .filter(|c| !group.contains(&c.id))
            .map(|c| TimeRange {
                start: c.start,
                end: end_of(c),
            })
            .collect()
    };
    let tracks = before.video_tracks.iter().chain(&before.audio_tracks);
    tracks
        .flat_map(|t| {
            let lost = subtract(&others(before, t.id), &others(after, t.id));
            lost.into_iter().map(|range| (t.id, range))
        })
        .collect()
}

/// What a drag would do if released now.
pub(super) struct Update {
    pub command: Command,
    pub ghost: Ghost,
    /// The frame for the preview while an edge is dragged.
    pub preview: Option<DragPreview>,
}

/// One drag of a clip or of one of its edges.
pub(super) struct Session {
    /// The project when the drag began.
    base: Arc<Project>,
    targets: SnapTargets,
    clip: ClipId,
    /// The clip and its link partners.
    group: Vec<ClipId>,
    /// `None` moves the whole clip.
    edge: Option<Edge>,
    /// From the start, or the dragged edge, to where the pointer grabbed it.
    offset: Time,
    last: Option<(Command, Option<SnapHit>)>,
}

impl Session {
    /// `None` if `hit` is not something that can be dragged.
    pub fn begin(
        project: Arc<Project>,
        playhead: Time,
        hit: Hit,
        pointer: Time,
    ) -> Option<Session> {
        let (clip, edge) = match hit {
            Hit::ClipBody { clip, .. } => (clip, None),
            Hit::ClipEdge { clip, edge, .. } => {
                let edge = match edge {
                    hit::Edge::In => Edge::In,
                    hit::Edge::Out => Edge::Out,
                };
                (clip, Some(edge))
            }
            _ => return None,
        };
        let sequence = sequence_of(&project)?;
        let dragged = sequence.clips.get(&clip)?;
        let grabbed = match edge {
            Some(Edge::Out) => end_of(dragged),
            _ => dragged.start,
        };
        let group = dragged
            .link
            .map_or_else(|| vec![clip], |link| sequence.link_group(link));
        let targets = SnapTargets::for_drag(sequence, playhead, clip);
        Some(Session {
            offset: minus(pointer, grabbed),
            base: project,
            targets,
            clip,
            group,
            edge,
            last: None,
        })
    }

    pub fn is_trim(&self) -> bool {
        self.edge.is_some()
    }

    /// Whether the project's clips are still what this drag was begun on.
    pub fn still_fits(&self, project: &Project) -> bool {
        self.base.sequences == project.sequences
    }

    fn command(
        &self,
        pointer: Time,
        tolerance: Time,
        edges_on: bool,
    ) -> Option<(Command, Option<SnapHit>)> {
        let wanted = minus(pointer, self.offset);
        match self.edge {
            None => {
                let sequence = sequence_of(&self.base)?;
                let (start, hit) = snap_move(
                    sequence,
                    self.clip,
                    wanted,
                    &self.targets,
                    tolerance,
                    edges_on,
                )?;
                let clip = self.clip;
                Some((Command::Move { clip, start }, hit))
            }
            Some(edge) => {
                let (to, hit) = snap(wanted, &self.targets, tolerance, edges_on);
                let clip = self.clip;
                Some((Command::Trim { clip, edge, to }, hit))
            }
        }
    }

    /// `None` if nothing changed since the last call. An edit that is refused has an empty ghost; the command
    /// is still returned, so that releasing tells the user why.
    pub fn update(&mut self, pointer: Time, tolerance: Time, edges_on: bool) -> Option<Update> {
        let next = self.command(pointer, tolerance, edges_on)?;
        if self.last.as_ref() == Some(&next) {
            return None;
        }
        self.last = Some(next.clone());
        let (command, hit) = next;
        let mut scratch = Project::clone(&self.base);
        if command.apply(&mut scratch, &mut RandomIds).is_err() {
            return Some(Update {
                command,
                ghost: Ghost::default(),
                preview: None,
            });
        }
        let ghost = self.ghost(&scratch, hit)?;
        let preview = self.edge.and_then(|edge| self.preview(scratch, edge));
        Some(Update {
            command,
            ghost,
            preview,
        })
    }

    fn ghost(&self, scratch: &Project, hit: Option<SnapHit>) -> Option<Ghost> {
        let before = sequence_of(&self.base)?;
        let after = sequence_of(scratch)?;
        let range = |c: &Clip| TimeRange {
            start: c.start,
            end: end_of(c),
        };
        let clips = |sequence: &Sequence| -> Vec<(ClipId, TrackId, TimeRange)> {
            self.group
                .iter()
                .filter_map(|id| sequence.clips.get(id))
                .map(|c| (c.id, c.track, range(c)))
                .collect()
        };
        // Sound may end up to a frame short of the line it was snapped to.
        let frame = Time::from_frame(1, after.settings.frame_rate).ok()?;
        let reached = |at: Time| {
            self.group
                .iter()
                .filter_map(|id| after.clips.get(id))
                .any(|c| {
                    let edges = match self.edge {
                        Some(Edge::In) => [Some(c.start), None],
                        Some(Edge::Out) => [Some(end_of(c)), None],
                        None => [Some(c.start), Some(end_of(c))],
                    };
                    edges.into_iter().flatten().any(|edge| {
                        let off = edge.ticks().abs_diff(at.ticks());
                        off == 0 || (is_audio(c) && off < frame.ticks().unsigned_abs())
                    })
                })
        };
        Some(Ghost {
            clips: clips(after),
            left: clips(before)
                .into_iter()
                .map(|(_, track, range)| (track, range))
                .collect(),
            removed: overwritten(before, after, &self.group),
            snap: hit.map(|h| h.at).filter(|&at| reached(at)),
            marker: None,
        })
    }

    /// The first frame after a dragged In edge, or the last before a dragged Out edge.
    fn preview(&self, scratch: Project, edge: Edge) -> Option<DragPreview> {
        let sequence = sequence_of(&scratch)?;
        let members = self.group.iter().filter_map(|id| sequence.clips.get(id));
        // The picture if there is one.
        let shown = members.min_by_key(|c| (is_audio(c), c.id != self.clip))?;
        let at = match edge {
            Edge::In => shown.start,
            Edge::Out => {
                let frame = Time::from_frame(1, sequence.settings.frame_rate).ok()?;
                minus(end_of(shown), frame).max(shown.start)
            }
        };
        Some(DragPreview {
            project: Arc::new(scratch),
            at,
        })
    }
}

/// A pressed or running drag.
struct Live {
    hit: Hit,
    press: (f64, f64),
    /// The time under the pointer when it was pressed.
    press_time: Time,
    pointer: (f64, f64),
    session: Option<Session>,
    command: Option<Command>,
    tick: Option<gtk::TickCallbackId>,
}

type Shared = Rc<RefCell<Option<Live>>>;

/// Shows what the pointer's place would give. No borrow is held while the app is told.
fn refresh(app: &App, timeline: &Timeline, live: &Shared) {
    let edges_on = app.with_state(|s| s.snapping);
    let view = timeline.view();
    let update = {
        let mut live = live.borrow_mut();
        let Some(live) = live.as_mut() else {
            return;
        };
        let time = view.x_to_time(live.pointer.0.max(HEADER_W));
        let update = live
            .session
            .as_mut()
            .and_then(|s| s.update(time, tolerance(&view), edges_on));
        if let Some(update) = &update {
            live.command = Some(update.command.clone());
        }
        update
    };
    let Some(update) = update else {
        return;
    };
    ghost::show(timeline, Some(update.ghost));
    if let Some(preview) = update.preview {
        app.dispatch(AppAction::DragPreview(Some(preview)));
    }
}

/// Ends the drag. With `commit` its command is run; without, nothing changes.
fn finish(app: &App, timeline: &Timeline, live: &Shared, commit: bool) {
    if commit {
        refresh(app, timeline, live);
    }
    // Taken first: the command's own update must not count as a change from outside.
    let Some(mut ended) = live.borrow_mut().take() else {
        return;
    };
    if let Some(tick) = ended.tick.take() {
        tick.remove();
    }
    if ended.session.is_none() {
        return;
    }
    ghost::show(timeline, None);
    timeline.set_cursor_from_name(None);
    if commit && let Some(command) = ended.command {
        app.dispatch(AppAction::Edit(command));
    }
    app.dispatch(AppAction::DragPreview(None));
}

/// The press has become a drag.
fn start(app: &App, timeline: &Timeline, live: &Shared) -> bool {
    let (project, playhead) = app.with_state(|s| (s.content_arc(), s.position()));
    let mut borrow = live.borrow_mut();
    let Some(pending) = borrow.as_mut() else {
        return false;
    };
    let session =
        project.and_then(|p| Session::begin(p, playhead, pending.hit, pending.press_time));
    let Some(session) = session else {
        return false;
    };
    let cursor = if session.is_trim() {
        "ew-resize"
    } else {
        "grabbing"
    };
    pending.session = Some(session);
    // Scrolls near the edges, and does the work at most once per frame.
    let (app, shared) = (app.clone(), live.clone());
    pending.tick = Some(timeline.add_tick_callback(move |timeline, _| {
        let x = shared.borrow().as_ref().map(|l| l.pointer.0);
        if let Some(x) = x {
            let dx = auto_scroll(x, f64::from(timeline.width()));
            if dx != 0.0 {
                timeline.imp().scroll_by(dx);
            }
            refresh(&app, timeline, &shared);
        }
        glib::ControlFlow::Continue
    }));
    drop(borrow);
    ghost::show(timeline, Some(Ghost::default()));
    timeline.set_cursor_from_name(Some(cursor));
    true
}

pub fn install(app: &App, ui: &Ui) {
    let live: Shared = Rc::default();
    let timeline = ui.timeline.clone();
    let gesture = gtk::GestureDrag::new();

    let (a, t, l) = (app.clone(), timeline.clone(), live.clone());
    gesture.connect_drag_begin(move |_, x, y| {
        finish(&a, &t, &l, false);
        let hit = t.hit_at(x, y);
        let draggable = matches!(hit, Hit::ClipBody { .. } | Hit::ClipEdge { .. });
        if draggable && a.with_state(|s| s.phase()) == Phase::Open {
            l.replace(Some(Live {
                hit,
                press: (x, y),
                press_time: t.view().x_to_time(x),
                pointer: (x, y),
                session: None,
                command: None,
                tick: None,
            }));
        }
    });

    let (a, t, l) = (app.clone(), timeline.clone(), live.clone());
    gesture.connect_drag_update(move |gesture, dx, dy| {
        let begins = {
            let mut live = l.borrow_mut();
            let Some(live) = live.as_mut() else {
                return;
            };
            live.pointer = (live.press.0 + dx, live.press.1 + dy);
            live.session.is_none() && dx.hypot(dy) > THRESHOLD
        };
        if begins && start(&a, &t, &l) {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    });

    let (a, t, l) = (app.clone(), timeline.clone(), live.clone());
    gesture.connect_drag_end(move |_, dx, dy| {
        if let Some(live) = l.borrow_mut().as_mut() {
            live.pointer = (live.press.0 + dx, live.press.1 + dy);
        }
        finish(&a, &t, &l, true);
    });

    let (a, t, l) = (app.clone(), timeline.clone(), live.clone());
    gesture.connect_cancel(move |_, _| finish(&a, &t, &l, false));
    timeline.add_controller(gesture);

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (a, t, l) = (app.clone(), timeline.clone(), live.clone());
    keys.connect_key_pressed(move |_, key, _, _| {
        let dragging = l.borrow().as_ref().is_some_and(|l| l.session.is_some());
        if key == gdk::Key::Escape && dragging {
            finish(&a, &t, &l, false);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    timeline.add_controller(keys);

    // A shortcut or a finished import can change the clips under a running drag.
    let l = live.clone();
    app.subscribe(&[UiUpdate::Project, UiUpdate::Phase], move |app| {
        let project = app.with_state(|s| s.content_arc());
        let outdated = l.borrow().as_ref().is_some_and(|live| {
            let fits = |s: &Session| project.as_ref().is_some_and(|p| s.still_fits(p));
            live.session.as_ref().is_some_and(|s| !fits(s))
        });
        if outdated {
            finish(app, &timeline, &l, false);
        }
    });
}

/// A drag with the real code but without a mouse, for measurements.
#[cfg(test)]
pub struct FakeDrag {
    app: App,
    timeline: Timeline,
    live: Shared,
}

#[cfg(test)]
impl FakeDrag {
    /// `None` if there is nothing to drag at this place.
    pub fn begin(app: &App, timeline: &Timeline, at: (f64, f64)) -> Option<FakeDrag> {
        let live = Live {
            hit: timeline.hit_at(at.0, at.1),
            press: at,
            press_time: timeline.view().x_to_time(at.0),
            pointer: at,
            session: None,
            command: None,
            tick: None,
        };
        let live: Shared = Rc::new(RefCell::new(Some(live)));
        start(app, timeline, &live).then(|| FakeDrag {
            app: app.clone(),
            timeline: timeline.clone(),
            live,
        })
    }

    pub fn pointer(&self, x: f64, y: f64) {
        if let Some(live) = self.live.borrow_mut().as_mut() {
            live.pointer = (x, y);
        }
    }

    pub fn end(self, commit: bool) {
        finish(&self.app, &self.timeline, &self.live, commit);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::app::testing::app_with;
    use crate::timeline::sample::sample_project;

    fn seconds(s: f64) -> Time {
        Time::from_ticks((s * Time::TICKS_PER_SECOND as f64) as i64)
    }

    fn id(n: u64) -> ClipId {
        ClipId::from_u64(n)
    }

    const V1: TrackId = TrackId::from_u64(1);

    /// The sample with media long enough to trim. Pairs: (1,2) 0-2 s, (3,4) 2-5 s, (5,6) 5-9 s.
    fn project(pairs: u64) -> Project {
        let mut project = sample_project(pairs);
        for media in project.media.values_mut() {
            media.probe.duration = Some(Time::from_seconds(20).unwrap());
        }
        project
    }

    fn body(clip: u64) -> Hit {
        Hit::ClipBody {
            clip: id(clip),
            track: V1,
        }
    }

    fn edge(clip: u64, edge: hit::Edge) -> Hit {
        Hit::ClipEdge {
            clip: id(clip),
            track: V1,
            edge,
        }
    }

    fn session(hit: Hit, pointer: f64) -> Session {
        Session::begin(Arc::new(project(3)), seconds(20.0), hit, seconds(pointer)).unwrap()
    }

    fn range(start: f64, end: f64) -> TimeRange {
        TimeRange {
            start: seconds(start),
            end: seconds(end),
        }
    }

    #[test]
    fn a_move_shows_the_pair_and_what_it_overwrites() {
        // Grabbed 1 s into the first pair, pulled 10 s to the right: free space.
        let mut drag = session(body(1), 1.0);
        let update = drag.update(seconds(11.0), seconds(0.1), true).unwrap();
        assert_eq!(
            update.command,
            Command::Move {
                clip: id(1),
                start: seconds(10.0)
            }
        );
        assert!(update.ghost.clips.iter().all(|c| c.2 == range(10.0, 12.0)));
        assert_eq!(update.ghost.clips.len(), 2);
        assert!(update.ghost.removed.is_empty());
        assert!(update.preview.is_none());
        assert!(drag.update(seconds(11.0), seconds(0.1), true).is_none());

        // Onto the second pair: it loses 2.5 to 4.5 s on both tracks.
        let update = drag.update(seconds(3.5), seconds(0.1), false).unwrap();
        assert_eq!(update.ghost.removed.len(), 2);
        assert!(update.ghost.removed.iter().all(|r| r.1 == range(2.5, 4.5)));
    }

    #[test]
    fn moving_snaps_to_an_edge_unless_switched_off() {
        let mut drag = session(body(1), 0.0);
        let on = drag.update(seconds(9.05), seconds(0.2), true).unwrap();
        assert_eq!(on.ghost.snap, Some(seconds(9.0)));
        assert_eq!(on.ghost.clips[0].2, range(9.0, 11.0));
        let off = drag.update(seconds(9.05), seconds(0.2), false).unwrap();
        assert_eq!(off.ghost.snap, None);
        assert_eq!(off.ghost.clips[0].2.start, seconds(272.0 / 30.0));
    }

    #[test]
    fn a_trim_stops_at_the_neighbour_and_hides_the_line_it_did_not_reach() {
        // The Out edge of the first pair can't go right: the second pair is there.
        let mut drag = session(edge(1, hit::Edge::Out), 2.0);
        let update = drag.update(seconds(9.0), seconds(0.2), true).unwrap();
        assert_eq!(update.ghost.clips[0].2, range(0.0, 2.0));
        assert_eq!(update.ghost.snap, None);
        assert!(update.ghost.removed.is_empty());

        let update = drag.update(seconds(1.0), seconds(0.2), true).unwrap();
        assert_eq!(update.ghost.clips[0].2, range(0.0, 1.0));
        let preview = update.preview.unwrap();
        assert_eq!(preview.at, seconds(29.0 / 30.0));
        assert!(matches!(
            update.command,
            Command::Trim {
                edge: Edge::Out,
                ..
            }
        ));
    }

    #[test]
    fn one_drag_is_one_undo_step_and_matches_the_ghost() {
        let (_dir, app) = app_with(&project(3));
        let base = app.with_state(|s| s.content_arc()).unwrap();
        let mut drag = Session::begin(base.clone(), seconds(0.0), body(1), seconds(0.0)).unwrap();
        drag.update(seconds(1.0), seconds(0.1), true);
        let update = drag.update(seconds(3.0), seconds(0.1), true).unwrap();
        app.dispatch(AppAction::Edit(update.command));
        let clips = app.with_state(|s| {
            let clips = &s.sequence().unwrap().clips;
            [1, 2].map(|n| {
                let c = &clips[&id(n)];
                (
                    c.id,
                    c.track,
                    TimeRange {
                        start: c.start,
                        end: end_of(c),
                    },
                )
            })
        });
        assert_eq!(update.ghost.clips, clips);
        app.dispatch(AppAction::Undo);
        assert!(app.with_state(|s| !s.can_undo() && drag.still_fits(s.content().unwrap())));
    }

    #[test]
    fn subtract_keeps_what_is_not_covered() {
        let r = |a: i32, b: i32| range(f64::from(a), f64::from(b));
        assert_eq!(
            subtract(&[r(0, 10)], &[r(2, 3), r(5, 20)]),
            [r(0, 2), r(3, 5)]
        );
        assert_eq!(subtract(&[r(0, 2), r(4, 6)], &[]), [r(0, 2), r(4, 6)]);
        assert_eq!(subtract(&[r(0, 2), r(2, 6)], &[r(0, 6)]), []);
    }

    #[test]
    fn scrolls_only_near_the_edges() {
        assert_eq!(auto_scroll(500.0, 1000.0), 0.0);
        assert!(auto_scroll(HEADER_W + 5.0, 1000.0) < 0.0);
        assert!(auto_scroll(990.0, 1000.0) > 0.0);
        assert_eq!(auto_scroll(-500.0, 1000.0), -SCROLL_SPEED);
    }

    #[test]
    fn a_drag_step_with_500_clips_takes_a_few_milliseconds() {
        let base = Arc::new(project(250));
        let mut drag = Session::begin(base, seconds(0.0), body(1), seconds(0.0)).unwrap();
        let start = Instant::now();
        for i in 0..20 {
            drag.update(seconds(10.0 + f64::from(i) * 0.1), seconds(0.1), true);
        }
        let each = start.elapsed() / 20;
        println!("one step: {each:?}");
        // Generous: this is a debug build on a busy machine.
        assert!(each.as_millis() < 50, "{each:?}");
    }
}
