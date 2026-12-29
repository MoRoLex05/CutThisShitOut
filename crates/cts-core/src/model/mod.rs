//! The project data model (ADR 0005, section 4) and its layout in `project.ctso.json` (ADR 0004).
//!
//! The serde attributes in this module *are* the project file format. Changing a field name, a default, a
//! `skip_serializing_if` rule or an enum tag changes what is written to disk, and needs a format version bump
//! with a migration (ADR 0004, section 3). The tests in `crates/cts-core/tests/model.rs` pin the layout.
//!
//! Rules every type here follows:
//!
//! - Every struct uses `#[serde(deny_unknown_fields)]`, so a typo in a hand-edited file is an error with a line
//!   number instead of being ignored. `#[serde(flatten)]` is never used (it does not combine with that).
//! - Optional properties are left out of the file while they have their default value
//!   (`#[serde(default, skip_serializing_if = ...)]`). Positions and lengths on the timeline (`start`,
//!   `duration`, `source_in`, ...) are always written, even when they are 0.
//! - Enums that carry data or will get more kinds later are written as objects with a `"type"` field:
//!   `{"type": "play", "source_in": "2.5"}`. Simple choices with no data ([`MediaKind`], [`RepeatMode`]) are
//!   plain strings such as `"video"`. Serde reads a `"type"` object as a whole before looking at its fields,
//!   so an error inside one is not reported at the faulty field but just after that `"type"` object, or
//!   after the closing brace around it when it is the last field there. For a clip's `content` that is the
//!   end of `content`; for `timing` (the clip's last field) it is the clip's closing brace.
//! - Things stored in a map in memory (media, sequences, clips, transitions) are written as lists in a fixed
//!   order, so the same project always gives the same bytes. Reading a list with two items of the same id is
//!   an error.
//! - Nothing is written that cannot be read back. Floating point numbers must be finite: writing a NaN or an
//!   infinity fails (JSON cannot store them), and reading a number too large for an `f32` (such as `1e39`)
//!   fails instead of turning into an infinity that every later save would refuse. Fractions that must be
//!   positive (speeds, time bases) are checked both when writing and when reading.

mod clip;
mod look;
mod media;
mod project;
mod sequence;
mod timing;

pub use clip::{
    Clip, ClipContent, Effect, Fades, Mix, Repeat, RepeatMode, Speed, TextSpec, Timing,
};
pub use look::{AnimationPreset, Crop, Look, Transform};
pub use media::{
    AudioInfo, Fingerprint, MediaKind, MediaSource, ParseQuickHashError, Probe, QuickHash, RelPath,
    VideoInfo,
};
pub use project::{FILE_FORMAT, FILE_VERSION, Project, ProjectJsonError, SAVED_BY};
pub use sequence::{Color, Sequence, SequenceSettings, Track, Transition, TransitionKind};
pub use timing::{Motion, SourceRun, TrimLimits};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::time::Rational;

use serde::{Deserialize, Deserializer, de};

/// `true` if `value` equals its type's default. Used with `skip_serializing_if` to leave defaults out of
/// the file.
fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// `true` for 0.0. Used with `skip_serializing_if` on numbers that default to 0.
fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

/// `true` for 1.0. Used with `skip_serializing_if` on factors that default to 1 (scale, opacity, volume).
fn is_one(value: &f32) -> bool {
    *value == 1.0
}

/// `true` for `false`. Used with `skip_serializing_if` on flags that default to off.
fn is_false(value: &bool) -> bool {
    !*value
}

/// `true` for `true`. Used with `skip_serializing_if` on flags that default to on.
fn is_true(value: &bool) -> bool {
    *value
}

/// Default value for flags that are on unless the file says otherwise.
fn default_true() -> bool {
    true
}

/// Serde helpers for an `f32` that must be finite, for `#[serde(with = "finite_f32")]` fields.
mod finite_f32 {
    use serde::{Deserialize, Deserializer, Serializer, de, ser};

    /// Writes the number, refusing NaN and infinity. serde_json would write those as `null`, which cannot be
    /// read back into a number, so the saved project would not open again.
    pub fn serialize<S: Serializer>(value: &f32, serializer: S) -> Result<S::Ok, S::Error> {
        if value.is_finite() {
            serializer.serialize_f32(*value)
        } else {
            Err(ser::Error::custom(format!(
                "the number {value} cannot be stored in the project file"
            )))
        }
    }

    /// Reads the number, refusing one that is too large for an `f32` (such as `1e39`). Read directly as an
    /// `f32`, it would silently become an infinity, and every later save would fail.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
        let wide = f64::deserialize(deserializer)?;
        let value = wide as f32;
        if value.is_finite() {
            Ok(value)
        } else {
            Err(de::Error::custom(format!(
                "the number {wide} is too large for this field"
            )))
        }
    }
}

/// `true` if the fraction is greater than 0. Looks at the signs only, so it also works for unreduced values
/// from `Ratio::new_raw` and never divides (a zero denominator gives `false` instead of a panic).
pub(crate) fn is_positive_rational(value: &Rational) -> bool {
    let numer = *value.numer();
    let denom = *value.denom();
    numer != 0 && denom != 0 && (numer > 0) == (denom > 0)
}

/// Serde helpers for a fraction that must be greater than 0 (a speed, a time base), written as a string such
/// as `"1/2"`. For `#[serde(with = "positive_rational")]` fields. Writing or reading 0, a negative value or a
/// zero denominator fails, so such a value can neither reach the file nor come out of it.
mod positive_rational {
    use serde::{Deserialize, Deserializer, Serializer, de, ser};

    use super::is_positive_rational;
    use crate::time::{Rational, format_rational, parse_rational};

    pub fn serialize<S: Serializer>(value: &Rational, serializer: S) -> Result<S::Ok, S::Error> {
        if !is_positive_rational(value) {
            return Err(ser::Error::custom(format!(
                "the fraction {}/{} cannot be stored: it must be greater than 0",
                value.numer(),
                value.denom()
            )));
        }
        serializer.serialize_str(&format_rational(*value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Rational, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        let value = parse_rational(&text).map_err(de::Error::custom)?;
        if !is_positive_rational(&value) {
            return Err(de::Error::custom(format!(
                "expected a fraction greater than 0, got \"{text}\""
            )));
        }
        Ok(value)
    }
}

/// Something that is stored in a map under its own id, and written to the file as a list.
trait HasId {
    /// The id type, used as the map key.
    type Id: Ord + Copy + fmt::Display;
    /// What to call one item in error messages, e.g. "clip".
    const WHAT: &'static str;
    /// The item's own id.
    fn id(&self) -> Self::Id;
}

/// Reads a list of items and refuses it if two of them have the same id. Used with
/// `#[serde(deserialize_with = "...")]` on the file-side list fields. Checking while reading (instead of
/// afterwards) lets serde_json attach a line number to the error.
fn deserialize_unique<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: HasId + Deserialize<'de>,
{
    let items = Vec::<T>::deserialize(deserializer)?;
    let mut seen = BTreeSet::new();
    for item in &items {
        if !seen.insert(item.id()) {
            return Err(de::Error::custom(format!(
                "two items of kind {} have the same id {}",
                T::WHAT,
                item.id()
            )));
        }
    }
    Ok(items)
}

/// Puts the items of a list into a map keyed by their ids. The list must not contain an id twice
/// (`deserialize_unique` makes sure of that when reading).
fn map_from_list<T: HasId>(items: Vec<T>) -> BTreeMap<T::Id, T> {
    let mut map = BTreeMap::new();
    for item in items {
        map.insert(item.id(), item);
    }
    map
}
