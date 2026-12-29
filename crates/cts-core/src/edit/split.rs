//! Cutting clips in two.

use super::tools::{
    check_unlocked, covered, cut, link_members, refused, relink, sequence_of_clip, tidy,
};
use super::{EditError, Outcome};
use crate::id::{ClipId, IdGen};
use crate::model::Project;
use crate::time::{Time, TimeRange};

pub(super) fn split(
    project: &mut Project,
    ids: &mut dyn IdGen,
    clip: ClipId,
    at: Time,
) -> Result<Outcome, EditError> {
    let (sequence, _) = sequence_of_clip(project, clip)?;
    let at = at.snap_to_frame(sequence.settings.frame_rate)?;
    let mut members = link_members(sequence, clip)?;
    // The clip asked for goes first, so that its right part is selected first.
    members.sort_by_key(|&id| id != clip);

    let mut outcome = Outcome::default();
    let mut right_side = Vec::new();
    for id in members {
        let member = sequence.clips.get(&id).ok_or(EditError::ClipNotFound(id))?;
        let span = covered(member)?;
        if at <= span.start || at >= span.end {
            if id == clip {
                return refused("Move the playhead inside the clip to split it");
            }
            if span.start >= at {
                right_side.push(id);
            }
            continue;
        }
        check_unlocked(sequence, member.track)?;
        let left = TimeRange {
            start: span.start,
            end: at,
        };
        let right = TimeRange {
            start: at,
            end: span.end,
        };
        let new = cut(sequence, ids, id, left, right)?;
        right_side.push(new);
        outcome.select.push(new);
    }
    relink(sequence, ids, &right_side);
    tidy(sequence);
    Ok(outcome)
}
