//! "Delete gap" and "Close all gaps" (ADR 0005, section 6).

use std::collections::{BTreeMap, BTreeSet};

use super::tools::{check_unlocked, covered, refused, sequence_of_track, tidy, track_name};
use super::{EditError, Notice, Outcome};
use crate::id::{ClipId, LinkId, TrackId};
use crate::model::{Project, Sequence};
use crate::time::{Time, TimeRange};

pub(super) fn close_gap(
    project: &mut Project,
    track: TrackId,
    at: Time,
) -> Result<Outcome, EditError> {
    let sequence = sequence_of_track(project, track)?;
    check_unlocked(sequence, track)?;
    let Some(gap) = sequence.gaps(track).into_iter().find(|g| g.contains(at)) else {
        return refused("There is no gap there");
    };
    let layout = Layout::new(sequence);
    let mut outcome = Outcome::default();
    if let Some(blocked) = close(sequence, &layout, track, gap)? {
        let in_the_way = track_name(sequence, blocked.by);
        let text = if blocked.left == gap.duration()? {
            format!("Gap not closed: {in_the_way} is in the way")
        } else {
            format!(
                "Gap shortened to {}: {in_the_way} is in the way",
                seconds(blocked.left)
            )
        };
        outcome.notice = Some(Notice::new(text));
    }
    Ok(outcome)
}

pub(super) fn close_all_gaps(project: &mut Project, track: TrackId) -> Result<Outcome, EditError> {
    let sequence = sequence_of_track(project, track)?;
    check_unlocked(sequence, track)?;
    let layout = Layout::new(sequence);
    let mut cursor = Time::ZERO;
    let mut unfinished = 0;
    let mut in_the_way = BTreeSet::new();
    for &id in layout.on(track) {
        let start = sequence.clips[&id].start;
        if start > cursor {
            let gap = TimeRange {
                start: cursor,
                end: start,
            };
            if let Some(blocked) = close(sequence, &layout, track, gap)? {
                unfinished += 1;
                in_the_way.insert(track_name(sequence, blocked.by));
            }
        }
        cursor = covered(&sequence.clips[&id])?.end;
    }
    let mut outcome = Outcome::default();
    if unfinished > 0 {
        let names: Vec<String> = in_the_way.into_iter().collect();
        let gaps = if unfinished == 1 { "gap" } else { "gaps" };
        outcome.notice = Some(Notice::new(format!(
            "{unfinished} {gaps} could not be fully closed: {} in the way",
            match names.as_slice() {
                [one] => format!("{one} is"),
                _ => format!("{} are", names.join(" and ")),
            }
        )));
    }
    Ok(outcome)
}

/// A gap that could not be closed all the way.
struct Blocked {
    /// The length that remains.
    left: Time,
    /// The track with the clip in the way.
    by: TrackId,
}

/// Which clips each track holds, in time order, and which belong together. Closing gaps only moves clips to
/// the left and never past one that stays, and keeps the links, so this holds for a whole command.
struct Layout {
    tracks: BTreeMap<TrackId, Vec<ClipId>>,
    links: BTreeMap<LinkId, Vec<ClipId>>,
}

impl Layout {
    fn new(sequence: &Sequence) -> Layout {
        let mut tracks: BTreeMap<TrackId, Vec<ClipId>> = BTreeMap::new();
        let mut links: BTreeMap<LinkId, Vec<ClipId>> = BTreeMap::new();
        for clip in sequence.clips.values() {
            tracks.entry(clip.track).or_default().push(clip.id);
            if let Some(link) = clip.link {
                links.entry(link).or_default().push(clip.id);
            }
        }
        for clips in tracks.values_mut() {
            clips.sort_by_key(|id| (sequence.clips[id].start, *id));
        }
        Layout { tracks, links }
    }

    fn on(&self, track: TrackId) -> &[ClipId] {
        self.tracks.get(&track).map_or(&[], Vec::as_slice)
    }
}

/// Moves everything on `track` after `gap`, with its link partners, as far left as fits.
fn close(
    sequence: &mut Sequence,
    layout: &Layout,
    track: TrackId,
    gap: TimeRange,
) -> Result<Option<Blocked>, EditError> {
    let mut moved = BTreeSet::new();
    for id in layout.on(track) {
        let clip = &sequence.clips[id];
        if clip.start >= gap.end {
            moved.insert(*id);
            if let Some(link) = clip.link {
                moved.extend(&layout.links[&link]);
            }
        }
    }
    if moved.is_empty() {
        return Ok(None);
    }

    // How early each moved clip could start: where the last clip that stays before it ends.
    let mut floors = BTreeMap::new();
    for clips in layout.tracks.values() {
        let mut floor = Time::ZERO;
        for id in clips {
            if moved.contains(id) {
                floors.insert(*id, floor);
            } else {
                floor = floor.max(covered(&sequence.clips[id])?.end);
            }
        }
    }

    let length = gap.duration()?;
    let mut shift = length;
    let mut obstacle = None;
    let mut has_video = false;
    for id in &moved {
        let clip = &sequence.clips[id];
        check_unlocked(sequence, clip.track)?;
        has_video |= !clip.content.is_audio();
        let room = clip.start.checked_sub(floors[id])?.max(Time::ZERO);
        if room < shift {
            shift = room;
            obstacle = Some(clip.track);
        }
    }
    // Picture edges stay on the frame grid.
    if has_video {
        let rate = sequence.settings.frame_rate;
        shift = Time::from_frame(shift.frame_floor(rate), rate)?;
    }
    for id in &moved {
        if let Some(clip) = sequence.clips.get_mut(id) {
            clip.start = clip.start.checked_sub(shift)?;
        }
    }
    tidy(sequence);
    Ok(match obstacle {
        Some(by) => Some(Blocked {
            left: length.checked_sub(shift)?,
            by,
        }),
        None => None,
    })
}

/// "1.2 s", with up to two decimals.
fn seconds(t: Time) -> String {
    let text = format!("{:.2}", t.as_seconds_f64());
    format!("{} s", text.trim_end_matches('0').trim_end_matches('.'))
}
