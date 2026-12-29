//! Clips: what sits on a track, what it shows or plays, and how timeline time maps to source time
//! (ADR 0005, section 4).

use serde::{Deserialize, Serialize};

use super::look::Look;
use super::{HasId, finite_f32, is_default, is_false, is_one, positive_rational};
use crate::id::{ClipId, LinkId, MediaId, TrackId};
use crate::time::{Rational, Time, TimeRange};

/// A piece of the timeline that shows or plays part of a media source (or generated content).
///
/// The clip covers the timeline from `start` up to, but not including, `start + duration`. Video and its audio
/// are two clips with the same `link` (ADR 0005, section 5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub id: ClipId,
    /// The track the clip sits on.
    pub track: TrackId,
    /// Where the clip begins on the timeline.
    pub start: Time,
    /// How long the clip lasts on the timeline. Always > 0 (checked by validation).
    pub duration: Time,
    /// Clips with the same link id move and cut together. `None` = an independent clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkId>,
    /// What the clip shows or plays.
    pub content: ClipContent,
    /// Which part of the source plays, and how fast.
    pub timing: Timing,
    /// Fade in and fade out lengths.
    #[serde(default, skip_serializing_if = "is_default")]
    pub fades: Fades,
    /// Effects, applied in order. Always empty for now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<Effect>,
}

impl HasId for Clip {
    type Id = ClipId;
    const WHAT: &'static str = "clip";
    fn id(&self) -> ClipId {
        self.id
    }
}

impl Clip {
    /// The first moment after the clip. Saturates on values that validation refuses anyway.
    pub fn end(&self) -> Time {
        Time::from_ticks(self.start.ticks().saturating_add(self.duration.ticks()))
    }

    /// The part of the timeline the clip covers.
    pub fn range(&self) -> TimeRange {
        TimeRange {
            start: self.start,
            end: self.end(),
        }
    }
}

/// What a clip shows or plays. The variant must match its track kind: `Visual` and `Text` on video tracks,
/// `Audio` on audio tracks (checked by validation). Written as `{"type": "visual", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipContent {
    /// The picture of a video, image, GIF, sticker or photo sequence.
    Visual {
        media: MediaId,
        #[serde(default, skip_serializing_if = "is_default")]
        look: Look,
    },
    /// One audio stream of a media file.
    Audio {
        media: MediaId,
        /// Which audio stream: an index into the media's `probe.audio` list (0 = the first one).
        #[serde(default, skip_serializing_if = "is_default")]
        stream: u32,
        #[serde(default, skip_serializing_if = "is_default")]
        mix: Mix,
    },
    /// Meme text or a title. Needs no media file.
    Text {
        text: TextSpec,
        #[serde(default, skip_serializing_if = "is_default")]
        look: Look,
    },
}

impl ClipContent {
    /// Sound, which belongs on an audio track. Everything else is a picture.
    pub fn is_audio(&self) -> bool {
        matches!(self, ClipContent::Audio { .. })
    }

    /// The media file that is read. `None` for text.
    pub fn media(&self) -> Option<MediaId> {
        match self {
            ClipContent::Visual { media, .. } | ClipContent::Audio { media, .. } => Some(*media),
            ClipContent::Text { .. } => None,
        }
    }
}

/// The text of a text clip. Font, colour and outline come later as more fields with defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSpec {
    /// The words shown.
    pub content: String,
}

/// Loudness of an audio clip. The default leaves the sound unchanged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mix {
    /// Linear gain: 1.0 = unchanged, 0.5 = half the amplitude.
    #[serde(with = "finite_f32", skip_serializing_if = "is_one")]
    pub volume: f32,
    /// Silenced. The clip stays linked to its video.
    #[serde(skip_serializing_if = "is_false")]
    pub muted: bool,
}

impl Default for Mix {
    fn default() -> Self {
        Mix {
            volume: 1.0,
            muted: false,
        }
    }
}

/// How timeline time maps to source time. Written as `{"type": "play", ...}` or `{"type": "freeze", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Timing {
    /// Play the source starting at `source_in`, at `speed`, optionally repeating.
    Play {
        /// Where the source span that the clip plays begins, in source time.
        source_in: Time,
        #[serde(default, skip_serializing_if = "is_normal_speed")]
        speed: Speed,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat: Option<Repeat>,
    },
    /// Show one moment of the source for the whole clip (freeze frame).
    Freeze {
        /// The source time that is shown.
        at: Time,
    },
}

/// Playback speed. The default is normal speed, forwards.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Speed {
    /// 1 = normal, 2 = twice as fast, 1/2 = slow motion. Always > 0: reading or writing 0, a negative rate
    /// or a zero denominator fails. Written as a fraction string such as `"1/2"`.
    #[serde(with = "positive_rational", skip_serializing_if = "is_one_rational")]
    pub rate: Rational,
    /// Play backwards.
    #[serde(skip_serializing_if = "is_false")]
    pub reverse: bool,
}

impl Default for Speed {
    fn default() -> Self {
        Speed {
            rate: Rational::from_integer(1),
            reverse: false,
        }
    }
}

/// `true` for exactly 1. Compares the parts instead of using `==`, because `Ratio`'s comparison can divide
/// by zero on a value built with `Ratio::new_raw(_, 0)`; such a value must reach the writer, which refuses it.
fn is_one_rational(value: &Rational) -> bool {
    *value.denom() != 0 && value.numer() == value.denom()
}

/// `true` for normal speed, forwards. Used instead of `is_default`, for the same reason as `is_one_rational`.
fn is_normal_speed(speed: &Speed) -> bool {
    is_one_rational(&speed.rate) && !speed.reverse
}

/// A source span that plays again and again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repeat {
    /// Length of the source span that repeats.
    pub length: Time,
    /// How it repeats.
    pub mode: RepeatMode,
    /// How far into the repeating pattern the clip starts, counted in source time along the direction of play.
    /// The pattern is `length` long for a loop and twice that for a boomerang. 0 unless the clip was split or
    /// trimmed: without it, the right part of a split loop would start over.
    #[serde(default, skip_serializing_if = "is_default")]
    pub offset: Time,
}

/// How a repeated span plays. Written as a plain string: `"loop"` or `"boomerang"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    /// A-B, A-B, ...
    Loop,
    /// A-B-A-B, ... (forwards, then backwards).
    Boomerang,
}

/// Fade lengths at the start and end of a clip. Zero = no fade.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fades {
    #[serde(skip_serializing_if = "is_default")]
    pub fade_in: Time,
    #[serde(skip_serializing_if = "is_default")]
    pub fade_out: Time,
}

/// An effect on a clip (colour adjustment, chroma key, ...). There are none yet; each one will be a new
/// variant, written as `{"type": "...", ...}`. Because the enum has no variants, a file that lists any effect
/// is refused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Effect {}
