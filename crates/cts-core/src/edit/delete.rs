//! Removing clips.

use std::collections::BTreeSet;

use super::place::{check_unlocked, link_members, sequence_of_clip, tidy};
use super::{EditError, Outcome};
use crate::id::ClipId;
use crate::model::{ClipContent, Project};

/// Deleting a picture takes its link partners with it. Deleting an audio clip takes only that clip, which is
/// how just the sound of a video is removed.
pub(super) fn delete(project: &mut Project, clips: &[ClipId]) -> Result<Outcome, EditError> {
    // Collect everything first: a clip listed twice, or along with its partner, must not be "not found".
    let mut doomed = BTreeSet::new();
    for &id in clips {
        let sequence = sequence_of_clip(project, id)?;
        let audio = matches!(sequence.clips[&id].content, ClipContent::Audio { .. });
        if audio {
            doomed.insert(id);
        } else {
            doomed.extend(link_members(sequence, id)?);
        }
    }
    for sequence in project.sequences.values_mut() {
        for &id in &doomed {
            if let Some(track) = sequence.clips.get(&id).map(|clip| clip.track) {
                check_unlocked(sequence, track)?;
                sequence.clips.remove(&id);
            }
        }
        tidy(sequence);
    }
    Ok(Outcome::default())
}
