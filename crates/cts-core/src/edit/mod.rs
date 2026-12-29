//! Editing commands: every user action that changes the project (ADR 0006, section 1).
//!
//! A command is plain data. [`Command::apply`] changes a project in place and may leave it half changed when
//! it fails; [`Editor::execute`](crate::editor::Editor::execute) runs it on a copy, validates the result and
//! records the undo entry.

mod delete;
mod gaps;
mod link;
mod media;
pub(crate) mod move_clip;
mod place;
mod settings;
mod split;
mod tools;
mod trim;

pub use tools::clear_range;
pub use trim::Edge;

use crate::id::{ClipId, IdGen, MediaId, TrackId};
use crate::model::{MediaSource, Project, SequenceSettings};
use crate::time::{Time, TimeError};
use crate::validate::ValidationError;

/// One user action that changes the project.
#[derive(Clone, Debug, PartialEq)]
// Plain data that is built once per user action, so the size of `AddMedia` does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Command {
    /// Several commands recorded as one undo entry, run in order. If one fails, the whole group fails.
    Group {
        label: String,
        commands: Vec<Command>,
    },
    /// Adds an imported file to the media list. The media layer has already probed it.
    AddMedia { media: MediaSource },
    /// Puts a media item on the timeline: picture and linked audio, overwriting what they cover. The first
    /// video also sets the sequence's canvas and frame rate.
    AddToTimeline { media: MediaId, at: Time },
    /// Cuts a clip, and its link partners, in two.
    Split { clip: ClipId, at: Time },
    /// Moves a clip and its link partners along their tracks, overwriting what they land on. The old place
    /// becomes a gap. `start` goes to the nearest frame; no clip of the group goes before 0.
    Move { clip: ClipId, start: Time },
    /// Moves one edge of a clip, and of its link partners, towards `to`. It stops at the ends of the source,
    /// at the neighbouring clip, at 0 and at a length of one frame.
    Trim { clip: ClipId, edge: Edge, to: Time },
    /// Removes clips and their link partners. The space they leave stays empty.
    Delete { clips: Vec<ClipId> },
    /// "Delete gap": pulls the clips after the gap at `at` to the left, as far as they fit.
    CloseGap { track: TrackId, at: Time },
    /// Closes every gap on a track, from left to right.
    CloseAllGaps { track: TrackId },
    /// Removes the link between a video clip and its audio.
    DetachAudio { clip: ClipId },
    /// Mutes or unmutes an audio clip, or the audio linked to a video clip.
    SetMuted { clip: ClipId, muted: bool },
    /// Changes canvas, frame rate and background. A new frame rate moves video edges onto the new grid.
    SetSequenceSettings { settings: SequenceSettings },
    /// Simple edits for the undo tests.
    #[cfg(test)]
    Test(test_command::TestCommand),
}

impl Command {
    /// Changes `project` in place. No files, no clock, no threads. New ids come from `ids`, which must not
    /// return ids the project already uses (`Editor` takes care of that).
    ///
    /// On an error `project` may be partly changed.
    pub fn apply(&self, project: &mut Project, ids: &mut dyn IdGen) -> Result<Outcome, EditError> {
        let outcome = self.run(project, ids)?;
        tools::absorb_rounding(project);
        Ok(outcome)
    }

    fn run(&self, project: &mut Project, ids: &mut dyn IdGen) -> Result<Outcome, EditError> {
        match self {
            Command::Group { commands, .. } => {
                let mut total = Outcome::default();
                for command in commands {
                    total.absorb(command.apply(project, ids)?);
                }
                // A later command may have deleted a clip that an earlier one wanted selected.
                total
                    .select
                    .retain(|id| project.sequences.values().any(|s| s.clips.contains_key(id)));
                Ok(total)
            }
            Command::AddMedia { media: source } => media::add_media(project, source),
            Command::AddToTimeline { media, at } => {
                place::add_to_timeline(project, ids, *media, *at)
            }
            Command::Split { clip, at } => split::split(project, ids, *clip, *at),
            Command::Move { clip, start } => move_clip::move_clip(project, ids, *clip, *start),
            Command::Trim { clip, edge, to } => trim::trim(project, *clip, *edge, *to),
            Command::Delete { clips } => delete::delete(project, clips),
            Command::CloseGap { track, at } => gaps::close_gap(project, *track, *at),
            Command::CloseAllGaps { track } => gaps::close_all_gaps(project, *track),
            Command::DetachAudio { clip } => link::detach_audio(project, *clip),
            Command::SetMuted { clip, muted } => link::set_muted(project, *clip, *muted),
            Command::SetSequenceSettings { settings: new } => settings::set(project, new),
            #[cfg(test)]
            Command::Test(command) => command.apply(project, ids),
        }
    }

    /// The action's name, shown after "Undo", as in "Undo Split clip".
    pub fn label(&self) -> &str {
        match self {
            Command::Group { label, .. } => label,
            Command::AddMedia { .. } => "Import media",
            Command::AddToTimeline { .. } => "Add to timeline",
            Command::Split { .. } => "Split clip",
            Command::Move { .. } => "Move clip",
            Command::Trim { .. } => "Trim clip",
            Command::Delete { .. } => "Delete",
            Command::CloseGap { .. } => "Delete gap",
            Command::CloseAllGaps { .. } => "Close all gaps",
            Command::DetachAudio { .. } => "Detach audio",
            Command::SetMuted { muted: true, .. } => "Mute",
            Command::SetMuted { muted: false, .. } => "Unmute",
            Command::SetSequenceSettings { .. } => "Change sequence settings",
            #[cfg(test)]
            Command::Test(_) => "Test edit",
        }
    }
}

/// What a successful command tells the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    /// Something the user should know, e.g. that a gap could only be shortened.
    pub notice: Option<Notice>,
    /// Clips the UI may want to select now. Empty = leave the selection alone.
    pub select: Vec<ClipId>,
}

impl Outcome {
    /// Adds the outcome of the next command in a group.
    fn absorb(&mut self, next: Outcome) {
        match (&mut self.notice, next.notice) {
            (Some(all), Some(new)) => {
                all.text.push_str("; ");
                all.text.push_str(&new.text);
            }
            (all @ None, new) => *all = new,
            (Some(_), None) => {}
        }
        for id in next.select {
            if !self.select.contains(&id) {
                self.select.push(id);
            }
        }
    }
}

/// A short message for the user about an edit that worked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
}

impl Notice {
    pub fn new(text: impl Into<String>) -> Notice {
        Notice { text: text.into() }
    }
}

/// Why an edit was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum EditError {
    #[error("clip {0} does not exist")]
    ClipNotFound(ClipId),
    #[error("track {0} does not exist")]
    TrackNotFound(TrackId),
    #[error("media {0} does not exist")]
    MediaNotFound(MediaId),
    /// The action makes no sense here. The text says why, for the user.
    #[error("{0}")]
    Refused(String),
    /// A position or length is out of range.
    #[error(transparent)]
    Time(#[from] TimeError),
    /// A number in the result is NaN. Undo could not recognise such an object again.
    #[error("the edit produced a value that is not a number")]
    NotANumber,
    /// The result would break the rules of ADR 0005, section 7.
    #[error("the edit would make the project invalid: {}", join(.0))]
    Invalid(Vec<ValidationError>),
}

/// All problems in one line.
pub(crate) fn join(errors: &[ValidationError]) -> String {
    let texts: Vec<String> = errors.iter().map(ToString::to_string).collect();
    texts.join("; ")
}

#[cfg(test)]
pub(crate) mod test_command {
    use super::*;
    use crate::model::{Clip, ClipContent, Fades, Look, Speed, TextSpec, Timing};
    use crate::time::Time;

    #[derive(Clone, Debug, PartialEq)]
    pub enum TestCommand {
        Rename(String),
        /// Puts a text clip on the first video track of the first sequence. Selects it.
        AddText {
            start: Time,
            duration: Time,
        },
        MoveClip {
            clip: ClipId,
            start: Time,
        },
        SetOpacity {
            clip: ClipId,
            opacity: f32,
        },
        DeleteClip(ClipId),
        Notify(String),
        /// Changes the name, then fails.
        Fail,
    }

    impl TestCommand {
        pub fn apply(
            &self,
            project: &mut Project,
            ids: &mut dyn IdGen,
        ) -> Result<Outcome, EditError> {
            let mut outcome = Outcome::default();
            if let TestCommand::Rename(name) = self {
                project.name.clone_from(name);
                return Ok(outcome);
            }
            let sequence = project
                .sequences
                .values_mut()
                .next()
                .ok_or_else(|| EditError::Refused("no sequence".to_owned()))?;
            match self {
                TestCommand::Rename(_) => {}
                TestCommand::AddText { start, duration } => {
                    let id = ClipId::generate(ids);
                    let clip = Clip {
                        id,
                        track: sequence.video_tracks[0].id,
                        start: *start,
                        duration: *duration,
                        link: None,
                        content: ClipContent::Text {
                            text: TextSpec {
                                content: "hi".to_owned(),
                            },
                            look: Look::default(),
                        },
                        timing: Timing::Play {
                            source_in: Time::ZERO,
                            speed: Speed::default(),
                            repeat: None,
                        },
                        fades: Fades::default(),
                        effects: Vec::new(),
                    };
                    sequence.clips.insert(id, clip);
                    outcome.select.push(id);
                }
                TestCommand::MoveClip { clip, start } => {
                    let clip = sequence
                        .clips
                        .get_mut(clip)
                        .ok_or(EditError::ClipNotFound(*clip))?;
                    clip.start = *start;
                }
                TestCommand::SetOpacity { clip, opacity } => {
                    let clip = sequence
                        .clips
                        .get_mut(clip)
                        .ok_or(EditError::ClipNotFound(*clip))?;
                    if let ClipContent::Text { look, .. } = &mut clip.content {
                        look.opacity = *opacity;
                    }
                }
                TestCommand::DeleteClip(clip) => {
                    sequence
                        .clips
                        .remove(clip)
                        .ok_or(EditError::ClipNotFound(*clip))?;
                }
                TestCommand::Notify(text) => outcome.notice = Some(Notice::new(text)),
                TestCommand::Fail => {
                    project.name = "half done".to_owned();
                    return Err(EditError::Refused("test failure".to_owned()));
                }
            }
            Ok(outcome)
        }
    }
}
