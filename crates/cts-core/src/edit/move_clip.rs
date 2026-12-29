//! Moving a clip and its link partners along their tracks.

use std::collections::BTreeMap;

use super::place::{check_unlocked, clamp_fades, clear_range, covered, link_members, tidy};
use super::{EditError, Outcome};
use crate::id::{ClipId, IdGen, MediaId};
use crate::model::{
    Clip, ClipContent, MediaKind, MediaSource, Project, Sequence, Timing, Transition,
};
use crate::snap::{frame_down, frame_up, nearest_frame, whole_frames};
use crate::time::{Time, TimeRange};
use crate::validate::source_length;

/// Where a moved link group ends up.
pub(crate) struct Landing {
    pub members: Vec<ClipId>,
    /// The clip whose edges go on the frame grid.
    pub reference: ClipId,
    /// How far every member moves.
    pub shift: Time,
}

/// Where the group of `clip` lands when `clip` is moved to `start`: on the frame grid, no member before 0 or
/// beyond the largest time.
pub(crate) fn landing(
    sequence: &Sequence,
    clip: ClipId,
    start: Time,
) -> Result<Landing, EditError> {
    let members = link_members(sequence, clip)?;
    let reference = reference_clip(sequence, &members, clip);
    let mut result = Landing {
        members,
        reference,
        shift: Time::ZERO,
    };
    let moved = &sequence.clips[&clip];
    let reference = &sequence.clips[&reference];
    let start = start.max(Time::ZERO);
    // Sound may lie between two frames. Dropping it where it was must not shift it.
    if start == moved.start && !is_picture(reference) {
        return Ok(result);
    }
    let first = result.members.iter().map(|id| sequence.clips[id].start);
    let first = first.min().unwrap_or(reference.start);
    // Where the reference clip is when the earliest member is at 0.
    let mut lowest = reference.start.checked_sub(first)?;
    let rate = sequence.settings.frame_rate;
    // ... and when the last member ends at the largest representable time.
    let mut room = Time::MAX;
    for id in &result.members {
        room = room.min(Time::MAX.checked_sub(covered(&sequence.clips[id])?.end)?);
    }
    let mut highest = reference.start.checked_add(room)?;
    if is_picture(reference) {
        lowest = frame_up(lowest, rate);
        highest = frame_down(highest, rate);
    }
    let wanted = start.checked_sub(moved.start)?.ticks();
    let wanted = Time::from_ticks(reference.start.ticks().saturating_add(wanted));
    let landed = nearest_frame(wanted, rate).min(highest).max(lowest);
    result.shift = landed.checked_sub(reference.start)?;
    Ok(result)
}

pub(super) fn move_clip(
    project: &mut Project,
    ids: &mut dyn IdGen,
    clip: ClipId,
    start: Time,
) -> Result<Outcome, EditError> {
    let (sequence, media) = sequence_and_media(project, clip)?;
    let Landing {
        members,
        reference,
        shift,
    } = landing(sequence, clip, start)?;
    let stretch = stretch(sequence, media, &members, reference, shift)?;
    if shift == Time::ZERO && stretch == Time::ZERO {
        return Ok(Outcome::default());
    }

    let mut moved = Vec::new();
    for id in &members {
        let clip = &sequence.clips[id];
        check_unlocked(sequence, clip.track)?;
        let mut new = clip.clone();
        if stretch != Time::ZERO {
            let old = covered(clip)?;
            new = with_edges(
                clip,
                TimeRange::new(old.start, old.end.checked_add(stretch)?)?,
            )?;
        }
        new.start = new.start.checked_add(shift)?;
        moved.push(new);
    }
    // `clear_range` drops these while the group is away. `tidy` decides at the end which ones still fit.
    let transitions: Vec<Transition> = sequence
        .transitions
        .values()
        .filter(|t| members.contains(&t.left) || members.contains(&t.right))
        .cloned()
        .collect();

    // The group itself must not be cut, so it leaves the timeline while its new place is cleared.
    for id in &members {
        sequence.clips.remove(id);
    }
    for clip in &moved {
        // Whole frames, because clearing under a sound can also cut a picture linked to what is there.
        let range = whole_frames(covered(clip)?, sequence.settings.frame_rate);
        clear_range(sequence, ids, &[clip.track], range)?;
    }
    sequence.clips.extend(moved.into_iter().map(|c| (c.id, c)));
    sequence
        .transitions
        .extend(transitions.into_iter().map(|t| (t.id, t)));
    tidy(sequence);
    Ok(Outcome::default())
}

/// How much longer the group gets so that the picture's end is on the grid too. 0 unless the project file had
/// an edge off the grid, or frames of this rate are not a whole number of ticks.
fn stretch(
    sequence: &Sequence,
    media: &BTreeMap<MediaId, MediaSource>,
    members: &[ClipId],
    reference: ClipId,
    shift: Time,
) -> Result<Time, EditError> {
    let reference = &sequence.clips[&reference];
    if !is_picture(reference) {
        return Ok(Time::ZERO);
    }
    let rate = sequence.settings.frame_rate;
    let start = reference.start.checked_add(shift)?;
    let end = start.checked_add(reference.duration)?;
    let last = nearest_frame(end, rate).frame_floor(rate);
    // If the source is too short for the nearest frame, end one frame earlier.
    'frames: for frame in [last, last.saturating_sub(1)] {
        let stretch = Time::from_frame(frame, rate)?.checked_sub(end)?;
        for id in members {
            let clip = &sequence.clips[id];
            let end = covered(clip)?.end.checked_add(stretch)?;
            let limit = source_limits(media, clip)?.end;
            if end <= clip.start || (stretch > Time::ZERO && end > limit) {
                continue 'frames;
            }
        }
        return Ok(stretch);
    }
    Ok(Time::ZERO)
}

/// The clip that decides how a link group sits on the frame grid: `clip` itself if it is a picture, otherwise
/// a picture linked to it, otherwise `clip`.
pub(super) fn reference_clip(sequence: &Sequence, members: &[ClipId], clip: ClipId) -> ClipId {
    let picture = |id: &ClipId| sequence.clips.get(id).is_some_and(is_picture);
    if picture(&clip) {
        return clip;
    }
    members.iter().copied().find(picture).unwrap_or(clip)
}

pub(super) fn is_picture(clip: &Clip) -> bool {
    !matches!(clip.content, ClipContent::Audio { .. })
}

/// The clip with its edges at `range` and the picture where it was. Unlike a cut, this keeps the fades.
pub(super) fn with_edges(clip: &Clip, range: TimeRange) -> Result<Clip, EditError> {
    let mut new = clip.clone();
    // Within the source limits this always works. A still pulled out for days can run out of source times, but
    // they mean nothing there, so it keeps its timing.
    if let Some(timing) = clip.timing_for_range(range) {
        new.timing = timing;
    }
    new.start = range.start;
    new.duration = range.duration()?;
    // Stills and text have no source start to respect.
    if let Timing::Play { source_in, .. } = &mut new.timing {
        *source_in = (*source_in).max(Time::ZERO);
    }
    clamp_fades(&mut new);
    Ok(new)
}

/// The widest range the clip can cover with its source, and at least what it covers now.
pub(super) fn source_limits(
    media: &BTreeMap<MediaId, MediaSource>,
    clip: &Clip,
) -> Result<TimeRange, EditError> {
    let length = match clip.content {
        ClipContent::Visual { media: m, .. } | ClipContent::Audio { media: m, .. } => media
            .get(&m)
            .filter(|m| m.kind != MediaKind::Image)
            // An unknown length still has a start.
            .map(|m| source_length(m).unwrap_or(Time::MAX)),
        ClipContent::Text { .. } => None,
    };
    let now = covered(clip)?;
    let mut limits = clip.source_trim_limits(length);
    let reads_past_end = limits.latest_end.is_some_and(|end| end < now.end)
        || limits.earliest_start.is_some_and(|start| start > now.start);
    if reads_past_end {
        // By one tick, which validation allows because rounding can cause it. At a whole-number speed that tick
        // stays the only one. Otherwise `absorb_rounding` may have to take one from the start of the source,
        // so it is not available there.
        let mut slipped = clip.clone();
        match &mut slipped.timing {
            Timing::Play { speed, .. } if speed.rate.is_integer() => {}
            Timing::Play { source_in, .. } if *source_in > Time::ZERO => {
                *source_in = source_in.checked_sub(Time::from_ticks(1))?;
                limits = slipped.source_trim_limits(length);
            }
            _ => return Ok(now),
        }
    }
    Ok(TimeRange {
        start: limits.earliest_start.unwrap_or(Time::MIN).min(now.start),
        end: limits.latest_end.unwrap_or(Time::MAX).max(now.end),
    })
}

/// The sequence that holds `clip`, and the media list.
pub(super) fn sequence_and_media(
    project: &mut Project,
    clip: ClipId,
) -> Result<(&mut Sequence, &BTreeMap<MediaId, MediaSource>), EditError> {
    let sequence = project
        .sequences
        .values_mut()
        .find(|s| s.clips.contains_key(&clip))
        .ok_or(EditError::ClipNotFound(clip))?;
    Ok((sequence, &project.media))
}
