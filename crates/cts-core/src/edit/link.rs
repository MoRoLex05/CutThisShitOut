//! Video and its audio: detaching and muting.

use super::place::{check_unlocked, link_members, refused, sequence_of_clip};
use super::{EditError, Outcome};
use crate::id::ClipId;
use crate::model::{ClipContent, Project};

pub(super) fn detach_audio(project: &mut Project, clip: ClipId) -> Result<Outcome, EditError> {
    let sequence = sequence_of_clip(project, clip)?;
    if sequence.clips[&clip].link.is_none() {
        return refused("This clip has no linked audio");
    }
    let members = link_members(sequence, clip)?;
    for id in &members {
        check_unlocked(sequence, sequence.clips[id].track)?;
    }
    let mut outcome = Outcome::default();
    for id in members {
        if let Some(member) = sequence.clips.get_mut(&id) {
            member.link = None;
            if matches!(member.content, ClipContent::Audio { .. }) {
                outcome.select.push(id);
            }
        }
    }
    Ok(outcome)
}

/// Mutes the clip itself if it is audio, otherwise the audio linked to it.
pub(super) fn set_muted(
    project: &mut Project,
    clip: ClipId,
    muted: bool,
) -> Result<Outcome, EditError> {
    let sequence = sequence_of_clip(project, clip)?;
    let mut targets = link_members(sequence, clip)?;
    if matches!(sequence.clips[&clip].content, ClipContent::Audio { .. }) {
        targets = vec![clip];
    }
    targets.retain(|id| matches!(sequence.clips[id].content, ClipContent::Audio { .. }));
    if targets.is_empty() {
        return refused("This clip has no sound");
    }
    for id in &targets {
        check_unlocked(sequence, sequence.clips[id].track)?;
    }
    for id in &targets {
        if let Some(ClipContent::Audio { mix, .. }) =
            sequence.clips.get_mut(id).map(|c| &mut c.content)
        {
            mix.muted = muted;
        }
    }
    Ok(Outcome {
        select: targets,
        ..Outcome::default()
    })
}
