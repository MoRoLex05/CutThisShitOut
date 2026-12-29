//! Imported media: where the file is, how to recognise it, and the facts read from it at import
//! (ADR 0004, section 5; ADR 0005, section 4; ADR 0002, "Per-media metadata").

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserializer, Unexpected, Visitor};
use serde::{Deserialize, Serialize, Serializer};

use super::{HasId, is_default, is_false, positive_rational};
use crate::id::MediaId;
use crate::time::{FrameRate, Rational, Time};

/// One imported file (or photo folder) inside the project's `media/` folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaSource {
    pub id: MediaId,
    /// Shown in the media panel.
    pub name: String,
    /// Where the file is, relative to the project folder: `"media/clip.mp4"`.
    pub path: RelPath,
    /// The original location at import time, as an absolute path. Information only (ADR 0004).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
    /// Size and quick hash, to notice a missing or replaced file.
    pub fingerprint: Fingerprint,
    /// What kind of media this is.
    pub kind: MediaKind,
    /// Facts read from the file at import time.
    pub probe: Probe,
}

impl HasId for MediaSource {
    type Id = MediaId;
    const WHAT: &'static str = "media";
    fn id(&self) -> MediaId {
        self.id
    }
}

/// A path relative to the project folder, always with `/` between parts: `"media/clip.mp4"`.
///
/// This type only stores the text. Refusing absolute paths and `..` is the project loader's job
/// (ADR 0004, section 5).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RelPath(String);

impl RelPath {
    /// Wraps a path as it would appear in the file. Does not check it.
    pub fn new(path: impl Into<String>) -> RelPath {
        RelPath(path.into())
    }

    /// The path text, e.g. `"media/clip.mp4"`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A cheap way to recognise a file again: its size plus a hash of its start and end (ADR 0004, section 5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fingerprint {
    /// File size in bytes.
    pub size: u64,
    /// BLAKE3 over the size, the first MiB and the last MiB.
    pub quick_hash: QuickHash,
}

/// A 32-byte BLAKE3 hash, written as 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct QuickHash([u8; 32]);

impl QuickHash {
    /// Wraps the 32 bytes of a hash, e.g. `*blake3::Hash::as_bytes()`.
    pub const fn from_bytes(bytes: [u8; 32]) -> QuickHash {
        QuickHash(bytes)
    }

    /// The 32 bytes of the hash.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Why a piece of text is not a valid quick hash.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a quick hash must be exactly 64 lowercase hex digits")]
pub struct ParseQuickHashError;

impl FromStr for QuickHash {
    type Err = ParseQuickHashError;

    /// Reads exactly 64 lowercase hex digits, so every hash has one spelling in the file.
    fn from_str(text: &str) -> Result<QuickHash, ParseQuickHashError> {
        let digits = text.as_bytes();
        if digits.len() != 64 {
            return Err(ParseQuickHashError);
        }
        let mut bytes = [0u8; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            let high = hex_value(digits[2 * i]).ok_or(ParseQuickHashError)?;
            let low = hex_value(digits[2 * i + 1]).ok_or(ParseQuickHashError)?;
            *byte = (high << 4) | low;
        }
        Ok(QuickHash(bytes))
    }
}

/// The value of one lowercase hex digit.
fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for QuickHash {
    /// 64 lowercase hex digits, as in the file.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for QuickHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "QuickHash({self})")
    }
}

impl Serialize for QuickHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for QuickHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<QuickHash, D::Error> {
        struct HashVisitor;

        impl Visitor<'_> for HashVisitor {
            type Value = QuickHash;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a quick hash written as 64 lowercase hex digits")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<QuickHash, E> {
                text.parse()
                    .map_err(|_| E::invalid_value(Unexpected::Str(text), &self))
            }
        }

        deserializer.deserialize_str(HashVisitor)
    }
}

/// What kind of media a source is.
///
/// Written as a plain string (`"video"`, `"animated_image"`), as in ADR 0004's example. The one kind that
/// carries data uses serde's standard form: `{"image_sequence": {"frame_rate": "30", "count": 120}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MediaKind {
    /// A video file. May also have audio streams.
    Video,
    /// An audio-only file.
    Audio,
    /// A still picture (PNG, JPEG, ...). Has no duration of its own.
    Image,
    /// GIF, animated WebP, APNG.
    AnimatedImage,
    /// A folder of photos played as frames, in natural name order.
    ImageSequence {
        /// How many photos are shown per second.
        frame_rate: FrameRate,
        /// Number of photos.
        count: u32,
    },
}

/// Facts read from a media file at import time. Used to draw and edit the timeline even while the file is
/// missing, and never for timing maths other than the source length. Only replaced by an explicit user
/// action (relink, "use changed file").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    /// Length of the media. `None` for still images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<Time>,
    /// The picture stream, if there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoInfo>,
    /// One entry per audio stream, in file order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<AudioInfo>,
}

/// Facts about the picture stream (ADR 0002, "Per-media metadata").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoInfo {
    /// Width in pixels as stored in the file, before `rotation` is applied.
    pub width: u32,
    /// Height in pixels as stored in the file, before `rotation` is applied.
    pub height: u32,
    /// Degrees to turn the stored picture **clockwise** to show it upright: 0, 90, 180 or 270. A portrait
    /// phone video is typically stored landscape; one that `ffprobe` reports as `rotation=90` (a
    /// counter-clockwise display matrix) has 270 here.
    #[serde(default, skip_serializing_if = "is_default")]
    pub rotation: u32,
    /// The stored picture must also be mirrored left to right (applied before `rotation`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub mirrored: bool,
    /// The unit of the stream's timestamps in seconds, e.g. 1/90000. Written as `"1/90000"`. Always > 0:
    /// reading or writing 0, a negative value or a zero denominator fails.
    #[serde(with = "positive_rational")]
    pub time_base: Rational,
    /// Average frame rate. For display and for suggesting a sequence frame rate only, never for timing.
    /// `None` when the file doesn't give one (e.g. a still image).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nominal_rate: Option<FrameRate>,
    /// The time between frames changes (VFR, common for phone videos).
    #[serde(default, skip_serializing_if = "is_false")]
    pub variable_rate: bool,
    /// FFmpeg's name of the pixel format as probed, e.g. `"yuv420p"`. Not always reliable (ADR 0002: animated
    /// WebP is probed as `argb` but decodes as `yuva420p`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixel_format: Option<String>,
    /// Bits per colour component, e.g. 8 or 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    /// The stream is HDR (shown as "colours may look flat"; no tone mapping yet).
    #[serde(default, skip_serializing_if = "is_false")]
    pub hdr: bool,
}

/// Facts about one audio stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioInfo {
    /// Samples per second, e.g. 48000.
    pub sample_rate: u32,
    /// Number of channels, e.g. 2 for stereo.
    pub channels: u32,
}
