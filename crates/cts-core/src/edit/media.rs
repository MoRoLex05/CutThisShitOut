//! The media list.

use super::tools::refused;
use super::{EditError, Outcome};
use crate::model::{MediaSource, Project, is_positive_rational};
use crate::time::Time;

pub(super) fn add_media(project: &mut Project, source: &MediaSource) -> Result<Outcome, EditError> {
    if project.media.contains_key(&source.id) {
        return refused(&format!("{} is already in the project", source.name));
    }
    // A zero denominator would make comparing the project panic.
    let video = source.probe.video.as_ref();
    if video.is_some_and(|v| !is_positive_rational(&v.time_base))
        || source.probe.duration.is_some_and(|d| d < Time::ZERO)
    {
        return refused(&format!("{} has unusable stream information", source.name));
    }
    project.media.insert(source.id, source.clone());
    Ok(Outcome::default())
}
