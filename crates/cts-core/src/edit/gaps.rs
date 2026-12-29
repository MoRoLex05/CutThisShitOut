//! "Delete gap" and "Close all gaps" (ADR 0005, section 6).

use std::collections::BTreeSet;

use super::place::{
    check_unlocked, covered, link_members, refused, sequence_of_track, tidy, track_name,
};
use super::{EditError, Notice, Outcome};
use crate::id::{ClipId, TrackId};
use crate::model::{ClipContent, Project, Sequence};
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
    let mut outcome = Outcome::default();
    if let Some(blocked) = close(sequence, track, gap)? {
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
    // Closing only moves clips to the left, so their order on the track stays.
    let order: Vec<ClipId> = sequence.clips_on(track).iter().map(|c| c.id).collect();
    let mut cursor = Time::ZERO;
    let mut unfinished = 0;
    let mut in_the_way = BTreeSet::new();
    for id in order {
        let start = sequence.clips[&id].start;
        if start > cursor {
            let gap = TimeRange {
                start: cursor,
                end: start,
            };
            if let Some(blocked) = close(sequence, track, gap)? {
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

/// Moves everything on `track` after `gap`, with its link partners, as far left as fits.
fn close(
    sequence: &mut Sequence,
    track: TrackId,
    gap: TimeRange,
) -> Result<Option<Blocked>, EditError> {
    let mut moved = BTreeSet::new();
    for clip in sequence.clips_on(track) {
        if clip.start >= gap.end {
            moved.extend(link_members(sequence, clip.id)?);
        }
    }
    if moved.is_empty() {
        return Ok(None);
    }

    let length = gap.duration()?;
    let mut shift = length;
    let mut obstacle = None;
    let mut has_video = false;
    for id in &moved {
        let clip = &sequence.clips[id];
        check_unlocked(sequence, clip.track)?;
        has_video |= !matches!(clip.content, ClipContent::Audio { .. });
        let mut floor = Time::ZERO;
        for other in sequence.clips_on(clip.track) {
            if !moved.contains(&other.id) && other.start < clip.start {
                floor = floor.max(covered(other)?.end);
            }
        }
        let room = clip.start.checked_sub(floor)?.max(Time::ZERO);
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
