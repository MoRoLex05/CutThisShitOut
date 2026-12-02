//! Ids that name objects in a project (ADR 0005, section 3).
//!
//! Every object gets a random 64-bit id that never changes. In the project file an id is written as exactly
//! 16 lowercase hex digits, for example `"8c1f2a9e04b7d3a1"`. Each kind of object has its own id type
//! (`ClipId`, `TrackId`, …), so the compiler stops a track id from being used where a clip id is expected.
//!
//! New ids come from an [`IdGen`]. The app uses [`RandomIds`]; tests use [`SequentialIds`] so their output is
//! the same on every run. Checking that a new id isn't already used in the project is the caller's job.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserializer, Unexpected, Visitor};
use serde::{Deserialize, Serialize, Serializer};

/// Number of characters in the text form of an id.
pub const ID_TEXT_LEN: usize = 16;

/// Source of fresh 64-bit numbers for new ids.
pub trait IdGen {
    /// Returns the next number. Callers turn it into an id with `ClipId::generate` and friends.
    fn next_u64(&mut self) -> u64;
}

/// Random ids for the app. Each call draws a fresh number from the operating system-seeded thread-local
/// random generator of the `rand` crate.
#[derive(Clone, Copy, Debug, Default)]
pub struct RandomIds;

impl IdGen for RandomIds {
    fn next_u64(&mut self) -> u64 {
        rand::random()
    }
}

/// Counting ids for tests: 1, 2, 3, … (or starting wherever you like). The same calls always give the same ids.
#[derive(Clone, Debug)]
pub struct SequentialIds {
    next: u64,
}

impl SequentialIds {
    /// A counter whose first id is 1.
    pub fn new() -> Self {
        Self::starting_at(1)
    }

    /// A counter whose first id is `first`.
    pub fn starting_at(first: u64) -> Self {
        Self { next: first }
    }
}

impl Default for SequentialIds {
    fn default() -> Self {
        Self::new()
    }
}

impl IdGen for SequentialIds {
    fn next_u64(&mut self) -> u64 {
        let value = self.next;
        // Wrapping keeps a test that runs past u64::MAX from panicking. No real test gets near it.
        self.next = self.next.wrapping_add(1);
        value
    }
}

/// Why a piece of text is not a valid id.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseIdError {
    /// The text is not exactly 16 bytes long.
    #[error("an id must be exactly 16 hex digits, got {0} characters")]
    WrongLength(usize),
    /// The text contains something other than `0-9` and `a-f` (upper case, signs and spaces included).
    #[error("an id may only contain the lowercase hex digits 0-9 and a-f")]
    InvalidCharacter,
}

/// Parses exactly 16 lowercase hex digits into a number. Anything else is rejected: upper case, `+` or `-`,
/// a `0x` prefix, spaces, or a different length. This keeps the text form unique, so every id has exactly one
/// spelling in the file.
fn parse_hex16(text: &str) -> Result<u64, ParseIdError> {
    let bytes = text.as_bytes();
    if bytes.len() != ID_TEXT_LEN {
        return Err(ParseIdError::WrongLength(text.chars().count()));
    }
    let mut value: u64 = 0;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            _ => return Err(ParseIdError::InvalidCharacter),
        };
        value = (value << 4) | u64::from(digit);
    }
    Ok(value)
}

/// Serde visitor shared by all id types: accepts a string and nothing else.
struct IdVisitor;

impl Visitor<'_> for IdVisitor {
    type Value = u64;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an id written as 16 lowercase hex digits")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<u64, E> {
        parse_hex16(v).map_err(|_| E::invalid_value(Unexpected::Str(v), &self))
    }
}

/// Defines one id newtype with its text form, serde support and constructors.
macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(u64);

        impl $name {
            /// Wraps a raw number. Meant for tests, migrations and decoding; new objects use `generate`.
            pub const fn from_u64(value: u64) -> Self {
                Self(value)
            }

            /// The raw number inside the id.
            pub const fn as_u64(self) -> u64 {
                self.0
            }

            /// Makes a new id from the next number of `ids`. Does not check for clashes in the project.
            pub fn generate<G: IdGen + ?Sized>(ids: &mut G) -> Self {
                Self(ids.next_u64())
            }
        }

        /// Writes the id as 16 lowercase hex digits, the same text as in the project file.
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:016x}", self.0)
            }
        }

        /// Shows the type and the hex form, e.g. `ClipId(8c1f2a9e04b7d3a1)`, so debug output matches the file.
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:016x})", stringify!($name), self.0)
            }
        }

        /// Reads exactly 16 lowercase hex digits; see [`ParseIdError`] for what is rejected.
        impl FromStr for $name {
            type Err = ParseIdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                parse_hex16(s).map(Self)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                deserializer.deserialize_str(IdVisitor).map(Self)
            }
        }
    };
}

define_id!(
    /// Names one imported media item (a video, audio file, image or photo sequence).
    MediaId
);
define_id!(
    /// Names one sequence (a timeline).
    SequenceId
);
define_id!(
    /// Names one video or audio track in a sequence.
    TrackId
);
define_id!(
    /// Names one clip on the timeline.
    ClipId
);
define_id!(
    /// Shared by clips that belong together, such as a video clip and its audio.
    LinkId
);
define_id!(
    /// Names one transition between two clips.
    TransitionId
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashSet};

    const SAMPLE: &str = "8c1f2a9e04b7d3a1";

    /// Runs the same text and serde checks for every id type, so none of them can drift from the others.
    fn check_round_trips<T>()
    where
        T: Copy
            + fmt::Debug
            + fmt::Display
            + FromStr<Err = ParseIdError>
            + Serialize
            + for<'de> Deserialize<'de>
            + PartialEq,
    {
        for text in [
            "0000000000000000",
            "0000000000000001",
            SAMPLE,
            "ffffffffffffffff",
        ] {
            let id: T = text.parse().unwrap();
            assert_eq!(id.to_string(), text);
            let json = serde_json::to_string(&id).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            let back: T = serde_json::from_str(&json).unwrap();
            assert_eq!(back, id);
        }
    }

    #[test]
    fn every_id_type_round_trips() {
        check_round_trips::<MediaId>();
        check_round_trips::<SequenceId>();
        check_round_trips::<TrackId>();
        check_round_trips::<ClipId>();
        check_round_trips::<LinkId>();
        check_round_trips::<TransitionId>();
    }

    #[test]
    fn text_form_is_16_lowercase_hex_digits_with_leading_zeros() {
        assert_eq!(ClipId::from_u64(0).to_string(), "0000000000000000");
        assert_eq!(ClipId::from_u64(0xab).to_string(), "00000000000000ab");
        assert_eq!(ClipId::from_u64(u64::MAX).to_string(), "ffffffffffffffff");
        assert_eq!(ClipId::from_u64(0x8c1f_2a9e_04b7_d3a1).to_string(), SAMPLE);
    }

    #[test]
    fn parse_gives_the_expected_number() {
        let id: ClipId = SAMPLE.parse().unwrap();
        assert_eq!(id.as_u64(), 0x8c1f_2a9e_04b7_d3a1);
        assert_eq!(ClipId::from_u64(id.as_u64()), id);
    }

    #[test]
    fn wrong_length_is_rejected() {
        for text in [
            "",
            "8c1f2a9e04b7d3a",
            "8c1f2a9e04b7d3a10",
            "0",
            "00000000000000000000",
        ] {
            assert!(
                matches!(text.parse::<ClipId>(), Err(ParseIdError::WrongLength(_))),
                "{text:?} was accepted"
            );
        }
    }

    #[test]
    fn upper_case_is_rejected() {
        for text in ["8C1F2A9E04B7D3A1", "8c1f2a9e04b7d3A1", "FFFFFFFFFFFFFFFF"] {
            assert_eq!(
                text.parse::<ClipId>(),
                Err(ParseIdError::InvalidCharacter),
                "{text:?}"
            );
        }
    }

    #[test]
    fn non_hex_signs_whitespace_and_prefixes_are_rejected() {
        for text in [
            "8c1f2a9e04b7d3ag",  // g is not hex
            "+c1f2a9e04b7d3a1",  // u64::from_str_radix would accept a leading +
            "-c1f2a9e04b7d3a1",  // sign
            " 8c1f2a9e04b7d3a",  // leading space
            "8c1f2a9e04b7d3a ",  // trailing space
            "8c1f2a9e\t04b7d3a", // tab inside
            "0x1f2a9e04b7d3a1",  // prefix
            "8c1f_2a9e04b7d3a",  // separator
        ] {
            assert_eq!(text.len(), 16, "test input {text:?} must be 16 bytes long");
            assert_eq!(
                text.parse::<ClipId>(),
                Err(ParseIdError::InvalidCharacter),
                "{text:?}"
            );
        }
    }

    #[test]
    fn multibyte_text_of_16_bytes_is_rejected() {
        // 14 ASCII bytes plus one two-byte character: 16 bytes but not 16 digits.
        let text = "8c1f2a9e04b7d3é";
        assert_eq!(text.len(), 16);
        assert!(text.parse::<ClipId>().is_err());
    }

    #[test]
    fn serde_rejects_bad_text_and_non_strings() {
        for json in [
            "\"8C1F2A9E04B7D3A1\"",
            "\"8c1f2a9e04b7d3a\"",
            "\"8c1f2a9e04b7d3ag\"",
            "\"+c1f2a9e04b7d3a1\"",
            "12345",
            "null",
            "[]",
        ] {
            assert!(
                serde_json::from_str::<ClipId>(json).is_err(),
                "{json} was accepted"
            );
        }
        let err = serde_json::from_str::<ClipId>("\"XYZ\"")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("16 lowercase hex digits"),
            "unhelpful error: {err}"
        );
    }

    #[test]
    fn ids_work_as_json_map_keys() {
        let mut map = BTreeMap::new();
        map.insert(ClipId::from_u64(2), "b");
        map.insert(ClipId::from_u64(1), "a");
        let json = serde_json::to_string(&map).unwrap();
        assert_eq!(json, r#"{"0000000000000001":"a","0000000000000002":"b"}"#);
        let back: BTreeMap<ClipId, String> = serde_json::from_str(&json).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[&ClipId::from_u64(1)], "a");
    }

    #[test]
    fn order_follows_the_number_and_the_text() {
        // Sorting by id and sorting by its text give the same order, which keeps the file deterministic.
        let a = ClipId::from_u64(0x0f);
        let b = ClipId::from_u64(0xf0);
        assert!(a < b);
        assert!(a.to_string() < b.to_string());
    }

    #[test]
    fn debug_shows_type_and_hex() {
        assert_eq!(
            format!("{:?}", ClipId::from_u64(0xab)),
            "ClipId(00000000000000ab)"
        );
        assert_eq!(
            format!("{:?}", MediaId::from_u64(1)),
            "MediaId(0000000000000001)"
        );
    }

    #[test]
    fn sequential_ids_are_deterministic() {
        let mut ids = SequentialIds::new();
        assert_eq!(ClipId::generate(&mut ids), ClipId::from_u64(1));
        assert_eq!(TrackId::generate(&mut ids), TrackId::from_u64(2));
        assert_eq!(ids.next_u64(), 3);

        let mut again = SequentialIds::default();
        assert_eq!(again.next_u64(), 1);

        let mut from_ten = SequentialIds::starting_at(10);
        assert_eq!(from_ten.next_u64(), 10);
        assert_eq!(from_ten.next_u64(), 11);
    }

    #[test]
    fn generators_work_through_dyn_idgen() {
        let mut boxed: Box<dyn IdGen> = Box::new(SequentialIds::starting_at(7));
        assert_eq!(LinkId::generate(&mut *boxed), LinkId::from_u64(7));
        let dyn_ref: &mut dyn IdGen = &mut RandomIds;
        let _ = TransitionId::generate(dyn_ref);
    }

    #[test]
    fn random_ids_do_not_repeat() {
        let mut ids = RandomIds;
        let seen: HashSet<u64> = (0..10_000).map(|_| ids.next_u64()).collect();
        assert_eq!(seen.len(), 10_000);
    }
}
