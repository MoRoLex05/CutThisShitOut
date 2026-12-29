//! Sequences (timelines), their tracks, settings and transitions (ADR 0005, section 4).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::clip::Clip;
use super::{
    HasId, default_true, deserialize_unique, is_default, is_false, is_true, map_from_list,
};
use crate::id::{ClipId, LinkId, SequenceId, TrackId, TransitionId};
use crate::time::{FrameRate, Time, TimeRange};

/// One timeline.
///
/// In memory, clips and transitions are maps keyed by id. In the file they are lists: clips sorted by
/// track (video tracks V1, V2, … first, then audio tracks A1, A2, …), then start time, then id; transitions
/// sorted by id. Each map key must equal the id inside its value; only the value's id is written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(into = "SequenceFile", from = "SequenceFile")]
pub struct Sequence {
    pub id: SequenceId,
    pub name: String,
    pub settings: SequenceSettings,
    /// Index 0 is V1 (the bottom layer), index 1 is V2, ...
    pub video_tracks: Vec<Track>,
    /// Index 0 is A1, ...
    pub audio_tracks: Vec<Track>,
    /// All clips of the sequence; each one names its track.
    pub clips: BTreeMap<ClipId, Clip>,
    pub transitions: BTreeMap<TransitionId, Transition>,
}

impl HasId for Sequence {
    type Id = SequenceId;
    const WHAT: &'static str = "sequence";
    fn id(&self) -> SequenceId {
        self.id
    }
}

/// The shape of a [`Sequence`] in the project file. Serde reads and writes this struct, and the `From`
/// conversions below turn it into a `Sequence` and back.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SequenceFile {
    id: SequenceId,
    name: String,
    settings: SequenceSettings,
    video_tracks: Vec<Track>,
    audio_tracks: Vec<Track>,
    #[serde(deserialize_with = "deserialize_unique")]
    clips: Vec<Clip>,
    #[serde(
        default,
        deserialize_with = "deserialize_unique",
        skip_serializing_if = "Vec::is_empty"
    )]
    transitions: Vec<Transition>,
}

/// Where clips on a track go in the file: video tracks first, then audio tracks, each in track order.
/// Clips on a track that doesn't exist (only in an invalid project) go last, ordered by track id.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TrackSlot {
    Video(usize),
    Audio(usize),
    Unknown(TrackId),
}

fn track_slot(video_tracks: &[Track], audio_tracks: &[Track], track: TrackId) -> TrackSlot {
    if let Some(index) = video_tracks.iter().position(|t| t.id == track) {
        return TrackSlot::Video(index);
    }
    if let Some(index) = audio_tracks.iter().position(|t| t.id == track) {
        return TrackSlot::Audio(index);
    }
    TrackSlot::Unknown(track)
}

impl From<Sequence> for SequenceFile {
    fn from(sequence: Sequence) -> SequenceFile {
        let mut clips: Vec<Clip> = sequence.clips.into_values().collect();
        clips.sort_by_key(|clip| {
            let slot = track_slot(&sequence.video_tracks, &sequence.audio_tracks, clip.track);
            (slot, clip.start, clip.id)
        });
        SequenceFile {
            id: sequence.id,
            name: sequence.name,
            settings: sequence.settings,
            video_tracks: sequence.video_tracks,
            audio_tracks: sequence.audio_tracks,
            clips,
            transitions: sequence.transitions.into_values().collect(),
        }
    }
}

impl From<SequenceFile> for Sequence {
    fn from(file: SequenceFile) -> Sequence {
        Sequence {
            id: file.id,
            name: file.name,
            settings: file.settings,
            video_tracks: file.video_tracks,
            audio_tracks: file.audio_tracks,
            clips: map_from_list(file.clips),
            transitions: map_from_list(file.transitions),
        }
    }
}

/// Read-only questions about what is where. All ranges are half-open, so touching is not overlapping.
impl Sequence {
    /// All tracks: video, then audio.
    pub fn tracks(&self) -> impl Iterator<Item = &Track> {
        self.video_tracks.iter().chain(&self.audio_tracks)
    }

    /// Where the last clip ends, on any track. 0 without clips.
    pub fn end(&self) -> Time {
        let ends = self.clips.values().map(Clip::end);
        ends.max().unwrap_or(Time::ZERO)
    }

    /// The clips on `track`, in time order (ties by id).
    pub fn clips_on(&self, track: TrackId) -> Vec<&Clip> {
        let mut clips: Vec<&Clip> = self.clips.values().filter(|c| c.track == track).collect();
        clips.sort_by_key(|c| (c.start, c.id));
        clips
    }

    /// The clips on `track` that share some time with `range`, in time order. Nothing for an empty range.
    pub fn clips_in(&self, track: TrackId, range: TimeRange) -> Vec<&Clip> {
        let mut clips = self.clips_on(track);
        clips.retain(|c| !range.is_empty() && c.range().overlaps(range));
        clips
    }

    /// The clip on `track` that covers `t`.
    pub fn clip_at(&self, track: TrackId, t: Time) -> Option<&Clip> {
        self.clips_on(track)
            .into_iter()
            .find(|c| c.range().contains(t))
    }

    /// The empty stretches of `track`, in time order: from 0 to its first clip, between clips, and from its
    /// last clip to the end of the sequence (the latest clip end on any track). Nothing for a track that
    /// doesn't exist.
    pub fn gaps(&self, track: TrackId) -> Vec<TimeRange> {
        if !self.tracks().any(|t| t.id == track) {
            return Vec::new();
        }
        let mut gaps = Vec::new();
        let mut cursor = Time::ZERO;
        for range in self.clips_on(track).into_iter().map(Clip::range) {
            if range.start > cursor {
                gaps.push(TimeRange {
                    start: cursor,
                    end: range.start,
                });
            }
            cursor = cursor.max(range.end);
        }
        let end = self.end();
        if end > cursor {
            gaps.push(TimeRange { start: cursor, end });
        }
        gaps
    }

    /// The clip and its link partners, in id order.
    pub fn link_members(&self, clip: &Clip) -> Vec<ClipId> {
        clip.link
            .map_or_else(|| vec![clip.id], |link| self.link_group(link))
    }

    /// The ids of the clips that share `link`, in id order.
    pub fn link_group(&self, link: LinkId) -> Vec<ClipId> {
        self.clips
            .values()
            .filter(|c| c.link == Some(link))
            .map(|c| c.id)
            .collect()
    }
}

/// Canvas size, frame rate and audio rate of a sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceSettings {
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
    /// Every cut and video clip edge sits on this frame grid.
    pub frame_rate: FrameRate,
    /// Audio samples per second of the mix, normally 48000.
    pub sample_rate: u32,
    /// What shows where no clip covers the canvas. Black unless set.
    #[serde(default, skip_serializing_if = "is_default")]
    pub background: Color,
}

/// An opaque colour, 8 bits per channel. The default is black.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// One video or audio track. Whether it is a video or an audio track follows from the list it is in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    pub id: TrackId,
    /// A name the user gave the track. `None` shows "V1", "A2", ... from its position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `false` = hidden (video) or muted (audio).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Locked tracks cannot be edited.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
}

impl Track {
    /// An enabled, unlocked track without a name.
    pub fn new(id: TrackId) -> Track {
        Track {
            id,
            name: None,
            enabled: true,
            locked: false,
        }
    }
}

/// A transition on the cut between two touching clips on the same track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    pub id: TransitionId,
    pub track: TrackId,
    /// The clip that ends at the cut.
    pub left: ClipId,
    /// The clip that starts at the cut.
    pub right: ClipId,
    pub kind: TransitionKind,
    /// Length of the transition, centred on the cut.
    pub duration: Time,
}

impl HasId for Transition {
    type Id = TransitionId;
    const WHAT: &'static str = "transition";
    fn id(&self) -> TransitionId {
        self.id
    }
}

/// How one clip turns into the next. Written as `{"type": "cross_fade"}`.
///
/// Only the kinds ADR 0005 names without settings are here. Kinds with settings (wipes) are added as new
/// variants once their settings are designed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransitionKind {
    /// The left clip fades out while the right clip fades in.
    CrossFade,
    /// Fade to black, then up from black.
    DipToBlack,
}
