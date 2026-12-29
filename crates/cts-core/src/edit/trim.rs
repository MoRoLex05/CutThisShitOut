//! Dragging the edge of a clip.

use std::collections::BTreeMap;

use super::move_clip::{reference_clip, source_limits};
use super::tools::{
    Reshape, check_unlocked, covered, link_members, reshaped, sequence_of_clip, tidy,
};
use super::{EditError, Outcome};
use crate::id::{ClipId, MediaId};
use crate::model::{Clip, MediaSource, Project, Sequence};
use crate::snap::{frame_down, frame_up, nearest_frame};
use crate::time::{Time, TimeRange};

/// One of the two ends of a clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edge {
    /// The start.
    In,
    /// The end.
    Out,
}

impl Edge {
    fn of(self, range: TimeRange) -> Time {
        match self {
            Edge::In => range.start,
            Edge::Out => range.end,
        }
    }
}

/// Moves an edge of the clip and its link partners by the same amount: as far towards `to` as all of them can.
pub(super) fn trim(
    project: &mut Project,
    clip: ClipId,
    edge: Edge,
    to: Time,
) -> Result<Outcome, EditError> {
    let (sequence, media) = sequence_of_clip(project, clip)?;
    let members = link_members(sequence, clip)?;
    // How far the edge can go backwards (<= 0) and forwards (>= 0).
    let (mut back, mut ahead) = (Time::MIN, Time::MAX);
    for id in &members {
        let member = &sequence.clips[id];
        check_unlocked(sequence, member.track)?;
        let (b, a) = room(sequence, media, member, edge)?;
        back = back.max(b);
        ahead = ahead.min(a);
    }

    let reference = &sequence.clips[&reference_clip(sequence, &members, clip)];
    let named = edge.of(covered(&sequence.clips[&clip])?);
    let from = edge.of(covered(reference)?);
    let to = to.max(Time::ZERO);
    let rate = sequence.settings.frame_rate;
    let (mut first, mut last) = (from.checked_add(back)?, from.checked_add(ahead)?);
    if !reference.content.is_audio() {
        (first, last) = (frame_up(first, rate), frame_down(last, rate));
    } else if to == named {
        // Sound may end between two frames. Letting go where it was must not shift it.
        return Ok(Outcome::default());
    }
    if first > last {
        // A picture off the grid (from an edited file) without room to reach it.
        return Ok(Outcome::default());
    }
    let wanted = from.ticks().saturating_add(to.checked_sub(named)?.ticks());
    let new = nearest_frame(Time::from_ticks(wanted), rate).clamp(first, last);
    let shift = new.checked_sub(from)?;
    if shift == Time::ZERO {
        return Ok(Outcome::default());
    }

    for id in &members {
        let member = &sequence.clips[id];
        let mut range = covered(member)?;
        match edge {
            Edge::In => range.start = range.start.checked_add(shift)?,
            Edge::Out => range.end = range.end.checked_add(shift)?,
        }
        let new = reshaped(member, range, Reshape::Stretch)?;
        sequence.clips.insert(*id, new);
    }
    tidy(sequence);
    Ok(Outcome::default())
}

/// How far one clip's edge can move backwards and forwards: limited by its source, 0, the neighbouring clip and
/// the length of one frame. Not moving is always possible.
fn room(
    sequence: &Sequence,
    media: &BTreeMap<MediaId, MediaSource>,
    clip: &Clip,
    edge: Edge,
) -> Result<(Time, Time), EditError> {
    let rate = sequence.settings.frame_rate;
    let now = covered(clip)?;
    let source = source_limits(media, clip)?;
    // Where frames are not a whole number of ticks, some are one tick shorter than the first one.
    let shorter = Time::from_ticks(i64::from(!rate.has_exact_frame_times()));
    let one = Time::from_frame(1, rate)?.checked_sub(shorter)?;
    let neighbours = sequence
        .clips
        .values()
        .filter(|c| c.track == clip.track && c.id != clip.id);
    let (first, last) = match edge {
        Edge::In => {
            let mut first = source.start.max(Time::ZERO);
            for other in neighbours.filter(|c| c.start < now.start) {
                first = first.max(covered(other)?.end);
            }
            let last = if !clip.content.is_audio() {
                // The start of the last frame.
                frame_down(now.end.checked_sub(Time::from_ticks(1))?, rate)
            } else {
                now.end.checked_sub(one)?
            };
            (first, last)
        }
        Edge::Out => {
            let mut last = source.end;
            for other in neighbours.filter(|c| c.start >= now.end) {
                last = last.min(other.start);
            }
            let first = if !clip.content.is_audio() {
                frame_up(now.start.checked_add(Time::from_ticks(1))?, rate)
            } else {
                // Less than a frame before the largest time, a clip cannot get a whole one.
                now.start.checked_add(one).unwrap_or(now.end)
            };
            (first, last)
        }
    };
    let from = edge.of(now);
    Ok((
        first.checked_sub(from)?.min(Time::ZERO),
        last.checked_sub(from)?.max(Time::ZERO),
    ))
}
