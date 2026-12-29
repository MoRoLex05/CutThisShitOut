//! Where a dragged clip or edge lands (ADR 0005, section 6, "Snapping while dragging"). Pure maths, no UI.
//!
//! Results always lie on the sequence's frame grid. The "Snap to clip edges" toggle (`edges_on`) covers clip
//! edges, the playhead and 0. Snapping only picks a position; it never moves other clips.
//!
//! - Dragging an edge: [`snap`], then `Command::Trim`.
//! - Dragging a clip: [`snap_move`], then `Command::Move`.

use crate::edit::move_clip::{Landing, landing};
use crate::id::ClipId;
use crate::model::Sequence;
use crate::time::{FrameRate, Time, TimeRange};

/// What a position snapped to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapHit {
    /// Where to draw the snap line. On the frame grid.
    pub at: Time,
    pub kind: SnapKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapKind {
    Playhead,
    /// The beginning of the timeline.
    Zero,
    ClipStart(ClipId),
    ClipEnd(ClipId),
}

/// Everything a drag can snap to. Collect it once, when the drag begins.
#[derive(Clone, Debug)]
pub struct SnapTargets {
    rate: FrameRate,
    hits: Vec<SnapHit>,
}

impl SnapTargets {
    /// The playhead, 0 and the edges of all clips on all tracks, except the clips in `exclude`.
    ///
    /// Audio edges can lie between two frames. A start is then rounded down and an end up, so that a clip
    /// dropped against the edge never cuts into it.
    pub fn collect(sequence: &Sequence, playhead: Time, exclude: &[ClipId]) -> SnapTargets {
        let rate = sequence.settings.frame_rate;
        // On a tie the first target wins.
        let mut hits = vec![
            SnapHit {
                at: nearest_frame(playhead, rate).max(Time::ZERO),
                kind: SnapKind::Playhead,
            },
            SnapHit {
                at: Time::ZERO,
                kind: SnapKind::Zero,
            },
        ];
        for clip in sequence.clips.values().filter(|c| !exclude.contains(&c.id)) {
            hits.push(SnapHit {
                at: frame_down(clip.start, rate),
                kind: SnapKind::ClipStart(clip.id),
            });
            if let Ok(end) = clip.start.checked_add(clip.duration) {
                hits.push(SnapHit {
                    at: frame_up(end, rate),
                    kind: SnapKind::ClipEnd(clip.id),
                });
            }
        }
        SnapTargets { rate, hits }
    }

    /// The targets for dragging `clip` or one of its edges: without the clip itself and its link partners.
    pub fn for_drag(sequence: &Sequence, playhead: Time, clip: ClipId) -> SnapTargets {
        let mut exclude = vec![clip];
        if let Some(link) = sequence.clips.get(&clip).and_then(|c| c.link) {
            exclude = sequence.link_group(link);
        }
        SnapTargets::collect(sequence, playhead, &exclude)
    }

    /// The closest target at most `tolerance` away from `t`, and its distance in ticks.
    fn closest(&self, t: Time, tolerance: Time) -> Option<(u64, SnapHit)> {
        let tolerance = u64::try_from(tolerance.ticks()).unwrap_or(0);
        self.hits
            .iter()
            .map(|hit| (hit.at.ticks().abs_diff(t.ticks()), *hit))
            .filter(|(distance, _)| *distance <= tolerance)
            .min_by_key(|(distance, _)| *distance)
    }
}

/// Snaps a dragged position: to the closest target within `tolerance` if `edges_on`, otherwise to the nearest
/// frame. The result is on the frame grid and never before 0.
pub fn snap(
    t: Time,
    targets: &SnapTargets,
    tolerance: Time,
    edges_on: bool,
) -> (Time, Option<SnapHit>) {
    if edges_on && let Some((_, hit)) = targets.closest(t, tolerance) {
        return (hit.at, Some(hit));
    }
    (nearest_frame(t, targets.rate).max(Time::ZERO), None)
}

/// Snaps a dragged clip whose start the user has pulled to `start`: either its start or its end goes to a
/// target, whichever is closer. For a linked pair the edges of the picture count.
///
/// Returns the `start` for `Command::Move { clip, start }`, which will land exactly there. `None` if the clip
/// does not exist.
pub fn snap_move(
    sequence: &Sequence,
    clip: ClipId,
    start: Time,
    targets: &SnapTargets,
    tolerance: Time,
    edges_on: bool,
) -> Option<(Time, Option<SnapHit>)> {
    let dragged = sequence.clips.get(&clip)?;
    let free = landing(sequence, clip, start).ok()?;
    let to_clip = |l: &Landing| dragged.start.checked_add(l.shift).ok();
    if edges_on {
        let reference = sequence.clips.get(&free.reference)?;
        let from_clip = reference.start.checked_sub(dragged.start).ok()?;
        let add = |t: Time, d: Time| Time::from_ticks(t.ticks().saturating_add(d.ticks()));
        let wanted_start = add(start, from_clip);
        let wanted_end = add(wanted_start, reference.duration);
        let mut candidates = Vec::new();
        if let Some((distance, hit)) = targets.closest(wanted_start, tolerance) {
            candidates.push((distance, hit, hit.at));
        }
        if let Some((distance, hit)) = targets.closest(wanted_end, tolerance) {
            // Down, so that audio with a length between two frames ends before the target, not in it.
            let to = frame_down(hit.at.checked_sub(reference.duration).ok()?, targets.rate);
            candidates.push((distance, hit, to));
        }
        candidates.sort_by_key(|(distance, ..)| *distance);
        for (_, hit, to) in candidates {
            // The start of the timeline can keep the group away from the target.
            let landed = landing(sequence, clip, to.checked_sub(from_clip).ok()?).ok()?;
            if reference.start.checked_add(landed.shift) == Ok(to) {
                return Some((to_clip(&landed)?, Some(hit)));
            }
        }
    }
    Some((to_clip(&free)?, None))
}

/// The frame start nearest to `t`. At the ends of the `Time` range, the closest one that exists.
pub(crate) fn nearest_frame(t: Time, rate: FrameRate) -> Time {
    t.snap_to_frame(rate)
        .unwrap_or_else(|_| frame_down(t, rate))
}

/// The last frame start at or before `t` (after it only if there is none in the `Time` range).
pub(crate) fn frame_down(t: Time, rate: FrameRate) -> Time {
    let frame = t.frame_floor(rate);
    Time::from_frame(frame, rate)
        .or_else(|_| Time::from_frame(frame.saturating_add(1), rate))
        .unwrap_or(t)
}

/// The first frame start at or after `t` (before it only if there is none in the `Time` range).
pub(crate) fn frame_up(t: Time, rate: FrameRate) -> Time {
    let down = frame_down(t, rate);
    if down >= t {
        return down;
    }
    Time::from_frame(t.frame_floor(rate).saturating_add(1), rate).unwrap_or(down)
}

/// The smallest range of whole frames around `range`.
pub(crate) fn whole_frames(range: TimeRange, rate: FrameRate) -> TimeRange {
    TimeRange {
        start: frame_down(range.start, rate),
        end: frame_up(range.end, rate).max(range.end),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::edit::{Command, Edge};
    use crate::id::{LinkId, MediaId, SequenceId, SequentialIds, TrackId, TransitionId};
    use crate::model::{
        Clip, ClipContent, Color, Fades, Look, MediaSource, Mix, Project, SequenceSettings, Speed,
        TextSpec, Timing, Track, Transition, TransitionKind,
    };

    const V1: TrackId = TrackId::from_u64(1);
    const A1: TrackId = TrackId::from_u64(2);

    fn ntsc() -> FrameRate {
        FrameRate::from_fraction(30000, 1001).unwrap()
    }

    fn f(frame: i64) -> Time {
        Time::from_frame(frame, ntsc()).unwrap()
    }

    fn plus(t: Time, ticks: i64) -> Time {
        Time::from_ticks(t.ticks() + ticks)
    }

    fn id(n: u64) -> ClipId {
        ClipId::from_u64(n)
    }

    fn clip(n: u64, track: TrackId, start: Time, end: Time, link: Option<u64>) -> Clip {
        let content = if track == V1 {
            ClipContent::Text {
                text: TextSpec {
                    content: "x".to_owned(),
                },
                look: Look::default(),
            }
        } else {
            ClipContent::Audio {
                media: MediaId::from_u64(1),
                stream: 0,
                mix: Mix::default(),
            }
        };
        Clip {
            id: id(n),
            track,
            start,
            duration: end.checked_sub(start).unwrap(),
            link: link.map(LinkId::from_u64),
            content,
            timing: Timing::Play {
                source_in: f(1000),
                speed: Speed::default(),
                repeat: None,
            },
            fades: Fades::default(),
            effects: Vec::new(),
        }
    }

    fn project(clips: Vec<Clip>) -> Project {
        let mut project = Project::new("t");
        let media: MediaSource = serde_json::from_value(serde_json::json!({
            "id": MediaId::from_u64(1).to_string(),
            "name": "a",
            "path": "media/a",
            "fingerprint": { "size": 1, "quick_hash": "0".repeat(64) },
            "kind": "audio",
            "probe": { "duration": "1000", "audio": [{ "sample_rate": 48000, "channels": 2 }] },
        }))
        .unwrap();
        project.media.insert(media.id, media);
        let sequence = Sequence {
            id: SequenceId::from_u64(1),
            name: "Main".to_owned(),
            settings: SequenceSettings {
                width: 640,
                height: 480,
                frame_rate: ntsc(),
                sample_rate: 48000,
                background: Color::default(),
            },
            video_tracks: vec![Track::new(V1)],
            audio_tracks: vec![Track::new(A1)],
            clips: clips.into_iter().map(|c| (c.id, c)).collect(),
            transitions: BTreeMap::new(),
        };
        project.sequences.insert(sequence.id, sequence);
        project.validate().unwrap();
        project
    }

    fn seq(project: &Project) -> &Sequence {
        project.sequences.values().next().unwrap()
    }

    fn apply(project: &mut Project, command: Command) {
        let mut ids = SequentialIds::starting_at(100);
        command.apply(project, &mut ids).unwrap();
        project.validate().unwrap();
    }

    fn drag(project: &Project, n: u64, start: Time) -> (Time, Option<SnapKind>) {
        let targets = SnapTargets::for_drag(seq(project), f(500), id(n));
        let (start, hit) = snap_move(seq(project), id(n), start, &targets, f(5), true).unwrap();
        (start, hit.map(|h| h.kind))
    }

    #[test]
    fn a_dragged_clip_snaps_with_the_closer_end() {
        let p = project(vec![
            clip(1, V1, f(0), f(30), None),
            clip(2, V1, f(100), f(133), None),
        ]);
        // Start 2 frames after an end at 133; end 28 frames further.
        assert_eq!(
            drag(&p, 1, f(135)),
            (f(133), Some(SnapKind::ClipEnd(id(2))))
        );
        // End at 98, two frames before the start of clip 2.
        assert_eq!(
            drag(&p, 1, f(68)),
            (f(70), Some(SnapKind::ClipStart(id(2))))
        );
        // Start 3 frames from the start (100), end 0 frames from the end (133) of the other clip.
        assert_eq!(
            drag(&p, 1, f(103)),
            (f(103), Some(SnapKind::ClipEnd(id(2))))
        );
        assert_eq!(drag(&p, 1, f(473)), (f(470), Some(SnapKind::Playhead)));
        assert_eq!(drag(&p, 1, Time::MIN), (Time::ZERO, None));
        assert_eq!(drag(&p, 1, plus(f(50), 1000)), (f(50), None));
        assert_eq!(
            snap_move(
                seq(&p),
                id(9),
                f(0),
                &SnapTargets::for_drag(seq(&p), f(0), id(9)),
                f(5),
                true
            ),
            None
        );
    }

    #[test]
    fn a_clip_dropped_against_sound_does_not_cut_into_it() {
        let p = project(vec![
            clip(1, V1, f(0), f(30), Some(1)),
            clip(2, A1, f(0), f(30), Some(1)),
            clip(3, A1, plus(f(100), 777), plus(f(200), 777), None),
        ]);
        for (at, expected) in [(f(202), f(201)), (f(71), f(70))] {
            let (start, hit) = drag(&p, 2, at);
            assert!(hit.is_some());
            assert_eq!(start, expected);
            let mut after = p.clone();
            apply(&mut after, Command::Move { clip: id(2), start });
            assert_eq!(seq(&after).clips[&id(3)], seq(&p).clips[&id(3)]);
            assert_eq!(seq(&after).clips[&id(1)].start, start);
        }
    }

    #[test]
    fn transitions_survive_a_move_only_if_the_clips_still_touch() {
        let mut p = project(vec![
            clip(1, V1, f(0), f(30), None),
            clip(2, V1, f(30), f(60), None),
        ]);
        let transition = Transition {
            id: TransitionId::from_u64(1),
            track: V1,
            left: id(1),
            right: id(2),
            kind: TransitionKind::CrossFade,
            duration: f(4),
        };
        let sequence = p.sequences.values_mut().next().unwrap();
        sequence.transitions.insert(transition.id, transition);
        let moved = |start| {
            let mut p = p.clone();
            apply(&mut p, Command::Move { clip: id(1), start });
            seq(&p).transitions.len()
        };
        assert_eq!(
            moved(f(10)),
            1,
            "pushed into its partner, which still follows it"
        );
        assert_eq!(moved(f(90)), 0);
    }

    #[test]
    fn a_trim_keeps_fades_and_a_locked_partner_refuses_it() {
        let mut p = project(vec![
            clip(1, V1, f(10), f(40), Some(1)),
            clip(2, A1, f(10), f(40), Some(1)),
        ]);
        let sequence = p.sequences.values_mut().next().unwrap();
        sequence.clips.get_mut(&id(1)).unwrap().fades.fade_in = f(12);
        let trim = |to| Command::Trim {
            clip: id(1),
            edge: Edge::In,
            to,
        };
        apply(&mut p, trim(f(20)));
        assert_eq!(seq(&p).clips[&id(1)].fades.fade_in, f(12));
        apply(&mut p, trim(f(35)));
        assert_eq!(
            seq(&p).clips[&id(1)].fades.fade_in,
            f(5),
            "the clip's length"
        );

        p.sequences.values_mut().next().unwrap().audio_tracks[0].locked = true;
        let mut ids = SequentialIds::new();
        assert!(trim(f(12)).apply(&mut p, &mut ids).is_err());
        let start = f(100);
        assert!(
            Command::Move { clip: id(1), start }
                .apply(&mut p, &mut ids)
                .is_err()
        );
    }

    #[test]
    fn frames_at_the_ends_of_the_time_range() {
        for t in [Time::MIN, Time::MAX] {
            for frame in [
                nearest_frame(t, ntsc()),
                frame_down(t, ntsc()),
                frame_up(t, ntsc()),
            ] {
                assert_eq!(frame.snap_to_frame(ntsc()), Ok(frame));
                assert!(frame.ticks().abs_diff(t.ticks()) < f(1).ticks() as u64);
            }
        }
    }
}
