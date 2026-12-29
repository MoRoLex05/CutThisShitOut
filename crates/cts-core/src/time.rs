//! Time in CutThisShitOut: exact integer ticks, frame rates, and the few places where rounding happens.
//!
//! Start here if you are new to the code base. Everything else in the editor measures time with the types in
//! this file.
//!
//! # Ticks
//!
//! A [`Time`] is a whole number of *ticks*. One second is [`Time::TICKS_PER_SECOND`] = 254,016,000,000 ticks
//! (the unit Adobe Premiere uses). That number was chosen because every common frame rate, audio sample rate
//! and file timescale divides it, so frame and sample times are whole numbers of ticks and adding or
//! comparing times is plain integer maths with no rounding. ADR 0005 lists the rates; the tests in
//! `crates/cts-core/tests/time.rs` check every one of them.
//!
//! A `Time` is either a point ("the clip starts at 2.5 s") or a length ("the clip is 2.5 s long"). Negative
//! values are allowed for differences. An `i64` of ticks covers about ±420 days.
//!
//! # Overflow
//!
//! Products such as `frame × ticks per second` overflow `i64` quickly (nanoseconds × ticks already overflow at
//! about 45 ms), so every product here is computed in `i128`. If the final result does not fit in an `i64`,
//! the function returns [`TimeError::Overflow`]. Nothing in this module panics on overflow. That is also
//! why `Time` has no `+` and `-` operators: use [`Time::checked_add`] and [`Time::checked_sub`].
//!
//! # Rounding rules (ADR 0005, normative)
//!
//! Rounding is allowed in exactly these conversions:
//!
//! | Conversion | Function | Rule |
//! |---|---|---|
//! | frame number → time | [`Time::from_frame`] | exact for every listed rate, otherwise the nearest tick |
//! | time → frame showing | [`Time::frame_floor`] | round down: the last frame that started at or before `t` |
//! | snap to the frame grid | [`Time::snap_to_frame`] | the nearest frame start |
//! | time × speed | [`Time::mul_rational_floor`] | `i128` inside, then round down |
//! | count × unit (timestamps) | [`Time::from_units`] | exact for every listed timescale, otherwise the nearest tick |
//! | sample number ↔ time | [`Time::from_samples`], [`Time::to_samples`] | exact for every listed rate |
//! | seconds text → time | [`Time::parse_seconds`] | exact, or the nearest tick plus a [`RoundingWarning`] |
//!
//! **Ties.** Whenever "nearest" has two equally near candidates, this module picks the **later** one (round
//! half toward +infinity, i.e. `floor(x + 1/2)`). That is the same direction for negative values as for
//! positive ones, so shifting a value by a whole number of ticks or frames never changes which way it rounds.
//! It also matches "round down" for `frame_floor`: both rules look at the timeline in the same direction.
//!
//! **Exotic frame rates.** For a rate that does not divide the tick rate (say 11 fps), frame starts are
//! rounded to the nearest tick. `frame_floor` and `snap_to_frame` then work on those *rounded* frame starts,
//! so the three functions always agree: `frame_floor(from_frame(n)) == n` for every frame `n`. For the rates
//! listed in ADR 0005 the frame starts are exact and this is plain "round down" / "nearest".
//!
//! # Times in the project file
//!
//! A `Time` is written as a string of **seconds**: a decimal when one exists (`"2.5"`, `"10"`, `"14.957"`),
//! otherwise a reduced fraction (`"1001/30000"`, `"-1/3"`). Both forms are read back. A value that is not a
//! whole number of ticks (only possible through hand editing, such as `"1/11"`) is rounded to the nearest tick
//! and produces a [`RoundingWarning`].
//!
//! Serde's `Deserialize` cannot return extra values, so warnings raised while deserializing are handed out
//! through [`collect_rounding_warnings`]: wrap the `serde_json::from_*` call in it and you get the parsed
//! value plus every warning raised on this thread during the call. The project loader puts them in its load
//! report. Code that deserializes without a collector still gets the rounded values, just no warnings.
//!
//! Frame rates and other fractions ([`FrameRate`], [`format_rational`]) are written as `"30"` or
//! `"30000/1001"`. They are never rounded: a decimal like `"29.97"` is refused, because it is *not* the NTSC
//! rate 30000/1001.

use std::cell::RefCell;
use std::fmt;
use std::str::FromStr;

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// An exact fraction, e.g. 30000/1001. From the num-rational crate.
///
/// Values built with `Ratio::new` are always reduced and have a positive denominator. Functions in this module
/// also accept unreduced values from `Ratio::new_raw`, but a zero denominator is an error.
pub type Rational = num_rational::Ratio<i64>;

const TPS: i64 = Time::TICKS_PER_SECOND;
const TPS_WIDE: i128 = TPS as i128;

// ---------------------------------------------------------------------------------------------------------
// Errors and warnings
// ---------------------------------------------------------------------------------------------------------

/// Everything that can go wrong in time maths and when reading time values.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TimeError {
    /// The result does not fit in a `Time` (more than about 420 days away from zero).
    #[error("time is out of range (more than about 420 days from zero)")]
    Overflow,
    /// A frame rate must be greater than 0 and at most one frame per tick.
    #[error(
        "invalid frame rate {0}: it must be greater than 0 and at most 254016000000 frames per second"
    )]
    InvalidFrameRate(String),
    /// A sample rate of 0 samples per second.
    #[error("invalid sample rate: 0 samples per second")]
    ZeroSampleRate,
    /// A fraction with a denominator of 0 (only possible with `Ratio::new_raw`).
    #[error("a fraction with denominator 0 is not a number")]
    ZeroDenominator,
    /// A negative time has no sample number.
    #[error("time {0} s is negative, so it has no sample number")]
    NegativeTime(Time),
    /// A range whose start lies after its end.
    #[error("invalid time range: start {start} s is after end {end} s")]
    InvalidRange { start: Time, end: Time },
    /// A string that could not be read as seconds or as a fraction.
    #[error("cannot read {text:?} as {expected}: {reason}")]
    Parse {
        text: String,
        expected: &'static str,
        reason: &'static str,
    },
}

/// A seconds value that was not a whole number of ticks and had to be rounded to the nearest tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoundingWarning {
    /// The text as it was read, e.g. `"1/11"`.
    pub text: String,
    /// The value it was rounded to.
    pub rounded: Time,
}

impl fmt::Display for RoundingWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the time {:?} s is not a whole number of ticks; it was rounded to the nearest tick ({} ticks)",
            self.text,
            self.rounded.ticks()
        )
    }
}

thread_local! {
    /// The warning list of the innermost active [`collect_rounding_warnings`] call on this thread, if any.
    static COLLECTOR: RefCell<Option<Vec<RoundingWarning>>> = const { RefCell::new(None) };
}

/// Runs `f` and returns its result together with every [`RoundingWarning`] raised on this thread while it ran.
///
/// Use it around deserialization, because serde cannot return warnings itself:
///
/// ```
/// use cts_core::time::{collect_rounding_warnings, Time};
///
/// let (parsed, warnings) = collect_rounding_warnings(|| serde_json::from_str::<Time>("\"1/11\""));
/// assert!(parsed.is_ok());
/// assert_eq!(warnings.len(), 1);
/// ```
///
/// Calls can be nested; each call only sees the warnings raised inside it and not those of inner calls.
pub fn collect_rounding_warnings<R>(f: impl FnOnce() -> R) -> (R, Vec<RoundingWarning>) {
    /// Puts the outer collector back, even if `f` panics.
    struct Restore(Option<Option<Vec<RoundingWarning>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                let _ = COLLECTOR.try_with(|c| *c.borrow_mut() = previous);
            }
        }
    }

    let previous = COLLECTOR
        .try_with(|c| c.borrow_mut().replace(Vec::new()))
        .ok();
    let restore = Restore(previous);
    let result = f();
    let warnings = COLLECTOR
        .try_with(|c| c.borrow_mut().take())
        .ok()
        .flatten()
        .unwrap_or_default();
    drop(restore);
    (result, warnings)
}

fn report_rounding(warning: RoundingWarning) {
    let _ = COLLECTOR.try_with(|c| {
        if let Some(list) = c.borrow_mut().as_mut() {
            list.push(warning);
        }
    });
}

// ---------------------------------------------------------------------------------------------------------
// Integer helpers (all i128, all exact)
// ---------------------------------------------------------------------------------------------------------

/// Greatest common divisor of two values taken from `i64`s (so `abs` cannot overflow). `gcd(0, 0) == 0`.
fn gcd(a: i128, b: i128) -> i128 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `num / den` rounded to the nearest integer, ties toward +infinity. Needs `den > 0`.
fn div_nearest(num: i128, den: i128) -> i128 {
    let quotient = num.div_euclid(den); // floor, because den > 0
    let remainder = num.rem_euclid(den); // 0 <= remainder < den
    // `remainder >= den - remainder` is `2 * remainder >= den` without the chance of overflowing.
    if remainder >= den - remainder {
        quotient + 1
    } else {
        quotient
    }
}

fn to_time(ticks: i128) -> Result<Time, TimeError> {
    i64::try_from(ticks)
        .map(Time)
        .map_err(|_| TimeError::Overflow)
}

/// A fraction as `(numerator, denominator)` in `i128`, reduced, with `denominator > 0`.
fn normalized(r: Rational) -> Result<(i128, i128), TimeError> {
    let (mut num, mut den) = (i128::from(*r.numer()), i128::from(*r.denom()));
    if den == 0 {
        return Err(TimeError::ZeroDenominator);
    }
    if den < 0 {
        num = -num;
        den = -den;
    }
    let g = gcd(num, den); // >= 1 because den != 0
    Ok((num / g, den / g))
}

/// `count × unit_num / unit_den` seconds, in ticks, rounded to the nearest tick (ties toward +infinity).
///
/// Needs `unit_den > 0`, `|count| <= 2^64` and `|unit_num|, unit_den <= 2^63`. If the product overflows
/// `i128`, the result is at least `2^127 / 2^63 = 2^64` ticks away from zero and would not fit an `i64`
/// anyway, so reporting [`TimeError::Overflow`] then is exact, not a limitation.
fn units_to_ticks(count: i128, unit_num: i128, unit_den: i128) -> Result<Time, TimeError> {
    let g = gcd(TPS_WIDE, unit_den);
    let (tps, den) = (TPS_WIDE / g, unit_den / g);
    let num = count
        .checked_mul(unit_num)
        .and_then(|x| x.checked_mul(tps))
        .ok_or(TimeError::Overflow)?;
    to_time(div_nearest(num, den))
}

/// A regular grid of points in time: point `n` lies at `n × step_num / step_den` ticks (rounded to the nearest
/// tick). Used for frames (step = one frame) and audio samples (step = one sample).
///
/// Invariant: `step_num >= step_den >= 1` (a step is at least one tick), `step_num < 2^101`,
/// `step_den < 2^63`, and the fraction is reduced.
#[derive(Clone, Copy)]
struct Grid {
    step_num: i128,
    step_den: i128,
}

impl Grid {
    /// The grid of a rate of `num / den` points per second (`num, den > 0`, `num <= den × TPS`).
    fn from_rate(num: i128, den: i128) -> Grid {
        // One step lasts den / num seconds = den × TPS / num ticks.
        let g = gcd(num, TPS_WIDE);
        Grid {
            step_num: den * (TPS_WIDE / g),
            step_den: num / g,
        }
    }

    /// The (rounded) tick of point `n`, or `None` if the product overflows `i128`.
    fn point(self, n: i128) -> Option<i128> {
        n.checked_mul(self.step_num)
            .map(|x| div_nearest(x, self.step_den))
    }

    /// The last point at or before tick `t`: the largest `n` with `point(n) <= t`.
    ///
    /// `point(n) <= t` ⇔ `floor(n·s + 1/2) <= t` ⇔ `n·s < t + 1/2` ⇔ `2·n·step_num < (2t + 1)·step_den`,
    /// so `n = ceil((2t + 1)·step_den / (2·step_num)) - 1 = floor(((2t + 1)·step_den - 1) / (2·step_num))`.
    /// When every point is an exact tick this is plain `floor(t / s)`.
    ///
    /// No overflow: `|2t + 1| < 2^64` and `step_den < 2^63`, so the product stays below `2^127`. The result
    /// fits an `i64` because a step is at least one tick, so `|n|` is at most about `|t|`.
    fn floor_index(self, t: Time) -> i128 {
        let x = (2 * i128::from(t.0) + 1) * self.step_den - 1;
        x.div_euclid(2 * self.step_num)
    }

    /// True if every point lies exactly on a tick.
    fn is_exact(self) -> bool {
        self.step_den == 1
    }
}

/// Converts an index that is known to fit (see [`Grid::floor_index`]) without a panic path.
fn index_to_i64(n: i128) -> i64 {
    i64::try_from(n).unwrap_or(if n < 0 { i64::MIN } else { i64::MAX })
}

// ---------------------------------------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------------------------------------

/// A point in time or a length of time, counted in ticks.
/// 1 second = 254_016_000_000 ticks. Integers only, so maths is exact.
/// Negative values are allowed for differences ("3 s earlier").
///
/// In the project file a `Time` is a string of seconds, see the [module documentation](self).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(i64);

impl Time {
    /// Ticks per second: 2^12 · 3^4 · 5^6 · 7^2.
    pub const TICKS_PER_SECOND: i64 = 254_016_000_000;
    /// Zero, the start of a sequence.
    pub const ZERO: Time = Time(0);
    /// The earliest representable time (about 420 days before zero).
    pub const MIN: Time = Time(i64::MIN);
    /// The latest representable time (about 420 days after zero).
    pub const MAX: Time = Time(i64::MAX);

    /// A time of exactly `ticks` ticks.
    pub const fn from_ticks(ticks: i64) -> Time {
        Time(ticks)
    }

    /// The number of ticks.
    pub const fn ticks(self) -> i64 {
        self.0
    }

    /// A whole number of seconds.
    pub fn from_seconds(seconds: i64) -> Result<Time, TimeError> {
        seconds
            .checked_mul(TPS)
            .map(Time)
            .ok_or(TimeError::Overflow)
    }

    /// `count × unit_seconds` seconds, rounded to the nearest tick (ties toward the later tick).
    ///
    /// This is the general "timestamp to time" conversion: an FFmpeg timestamp `pts` in time base
    /// `time_base` is `Time::from_units(pts, time_base)`. It is exact for every timescale listed in ADR 0005
    /// (600, 1000, 12800, 15360, 90000, 1000000). The media layer's `pts_to_time` should be a thin wrapper
    /// around this function so there is only one conversion.
    pub fn from_units(count: i64, unit_seconds: Rational) -> Result<Time, TimeError> {
        let (num, den) = normalized(unit_seconds)?;
        units_to_ticks(i128::from(count), num, den)
    }

    /// The time at which frame `frame` starts (frame 0 starts at 0).
    ///
    /// Exact for every rate listed in ADR 0005. For other rates the nearest tick, computed from the frame
    /// number each time, so errors never add up.
    pub fn from_frame(frame: i64, rate: FrameRate) -> Result<Time, TimeError> {
        rate.grid()
            .point(i128::from(frame))
            .ok_or(TimeError::Overflow)
            .and_then(to_time)
    }

    /// The number of the frame showing at this time: the last frame that started at or before it.
    ///
    /// Rounds down, also for negative times (-1 tick is in frame -1). Never fails: a frame lasts at least
    /// one tick, so the frame number always fits.
    pub fn frame_floor(self, rate: FrameRate) -> i64 {
        index_to_i64(rate.grid().floor_index(self))
    }

    /// The frame start nearest to this time. On a tie (exactly between two frames), the later frame wins.
    ///
    /// Fails only if the nearest frame start lies beyond [`Time::MAX`].
    pub fn snap_to_frame(self, rate: FrameRate) -> Result<Time, TimeError> {
        let grid = rate.grid();
        let t = i128::from(self.0);
        let n = grid.floor_index(self);
        let before = grid.point(n).ok_or(TimeError::Overflow)?; // <= t
        let after = grid.point(n + 1).ok_or(TimeError::Overflow)?; // > t
        to_time(if t - before < after - t {
            before
        } else {
            after
        })
    }

    /// This time multiplied by `factor` (for example a clip speed), rounded down to a whole tick.
    ///
    /// Computed in `i128`, so the intermediate product never overflows; only a result outside the `Time`
    /// range is an error.
    pub fn mul_rational_floor(self, factor: Rational) -> Result<Time, TimeError> {
        let (num, den) = normalized(factor)?;
        // |ticks × num| <= 2^63 · 2^63 = 2^126 fits an i128.
        to_time((i128::from(self.0) * num).div_euclid(den))
    }

    /// The time at which audio sample number `sample` starts, at `rate` samples per second.
    ///
    /// Exact for every sample rate listed in ADR 0005. For other rates the nearest tick.
    pub fn from_samples(sample: u64, rate: u32) -> Result<Time, TimeError> {
        if rate == 0 {
            return Err(TimeError::ZeroSampleRate);
        }
        Grid::from_rate(i128::from(rate), 1)
            .point(i128::from(sample))
            .ok_or(TimeError::Overflow)
            .and_then(to_time)
    }

    /// The number of the audio sample playing at this time (the last one that started at or before it),
    /// at `rate` samples per second. The inverse of [`Time::from_samples`].
    pub fn to_samples(self, rate: u32) -> Result<u64, TimeError> {
        if rate == 0 {
            return Err(TimeError::ZeroSampleRate);
        }
        if self.0 < 0 {
            return Err(TimeError::NegativeTime(self));
        }
        let n = Grid::from_rate(i128::from(rate), 1).floor_index(self);
        u64::try_from(n).map_err(|_| TimeError::Overflow)
    }

    /// `self + other`, or [`TimeError::Overflow`].
    pub fn checked_add(self, other: Time) -> Result<Time, TimeError> {
        self.0
            .checked_add(other.0)
            .map(Time)
            .ok_or(TimeError::Overflow)
    }

    /// `self - other`, or [`TimeError::Overflow`].
    pub fn checked_sub(self, other: Time) -> Result<Time, TimeError> {
        self.0
            .checked_sub(other.0)
            .map(Time)
            .ok_or(TimeError::Overflow)
    }

    /// `-self`, or [`TimeError::Overflow`] for [`Time::MIN`].
    pub fn checked_neg(self) -> Result<Time, TimeError> {
        self.0.checked_neg().map(Time).ok_or(TimeError::Overflow)
    }

    /// Approximate seconds as a float, **for display only** (ruler labels, durations in the UI). Never use it
    /// for timing maths or to decide which frame is shown.
    pub fn as_seconds_f64(self) -> f64 {
        // Split first so large values keep their precision.
        let whole = self.0.div_euclid(TPS);
        let rest = self.0.rem_euclid(TPS);
        whole as f64 + rest as f64 / TPS as f64
    }

    /// Reads a seconds string as written in the project file: a decimal (`"2.5"`, `"-10"`) or a fraction
    /// (`"1001/30000"`, `"-1/3"`).
    ///
    /// Accepted forms: an optional `-`, then either digits with an optional `.` and more digits, or
    /// `digits/digits` where both numbers fit an `i64` and the denominator is not 0. No `+`, spaces or
    /// exponents. A value that is not a whole number of ticks is rounded to the nearest tick (ties toward the
    /// later tick) and comes back with a [`RoundingWarning`].
    pub fn parse_seconds(text: &str) -> Result<(Time, Option<RoundingWarning>), TimeError> {
        let fail = |reason| TimeError::Parse {
            text: text.to_owned(),
            expected: "seconds",
            reason,
        };
        let (negative, body) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };

        let (ticks, exact) = if let Some((num, den)) = body.split_once('/') {
            let num = parse_i64_digits(num).map_err(fail)?;
            let den = parse_i64_digits(den).map_err(fail)?;
            if den == 0 {
                return Err(fail("the denominator is 0"));
            }
            let num = if negative {
                -i128::from(num)
            } else {
                i128::from(num)
            };
            // |num × TPS| < 2^63 · 2^38, no overflow.
            let scaled = num * TPS_WIDE;
            let den = i128::from(den);
            (div_nearest(scaled, den), scaled % den == 0)
        } else {
            let (int_part, frac_part) = match body.split_once('.') {
                Some((int_part, frac_part)) => (int_part, Some(frac_part)),
                None => (body, None),
            };
            let int_digits =
                digits(int_part).ok_or_else(|| fail("expected a number like 2.5 or 1001/30000"))?;
            let frac_digits = match frac_part {
                Some(f) => {
                    digits(f).ok_or_else(|| fail("expected digits after the decimal point"))?
                }
                None => &[],
            };
            let mut whole: i128 = 0;
            for &d in int_digits {
                whole = whole
                    .checked_mul(10)
                    .and_then(|w| w.checked_add(i128::from(d - b'0')))
                    .ok_or_else(|| fail("out of range (more than about 420 days)"))?;
            }
            let (frac_ticks, rest) = fraction_times_tps(frac_digits);
            let magnitude = whole
                .checked_mul(TPS_WIDE)
                .and_then(|m| m.checked_add(i128::from(frac_ticks)))
                .ok_or_else(|| fail("out of range (more than about 420 days)"))?;
            // Round to nearest, ties toward +infinity: a positive value goes up on a tie, a negative value's
            // magnitude only goes up when the rest is strictly more than half a tick.
            let ticks = if negative {
                -(magnitude + i128::from(rest == Rest::AboveHalf))
            } else {
                magnitude + i128::from(matches!(rest, Rest::Half | Rest::AboveHalf))
            };
            (ticks, rest == Rest::Zero)
        };

        let time = to_time(ticks).map_err(|_| fail("out of range (more than about 420 days)"))?;
        let warning = (!exact).then(|| RoundingWarning {
            text: text.to_owned(),
            rounded: time,
        });
        Ok((time, warning))
    }

    /// The seconds string written to the project file: a decimal when the value has one (`"2.5"`, `"10"`,
    /// `"-0.04"`), otherwise a reduced fraction (`"1001/30000"`, `"-1/3"`). [`Time::parse_seconds`] reads it
    /// back exactly. The `Display` implementation prints the same text.
    pub fn to_seconds_string(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let magnitude = self.0.unsigned_abs();
        let tps = TPS.unsigned_abs();
        let g = gcd(i128::from(magnitude), i128::from(tps)) as u64; // gcd(0, tps) = tps
        let (num, den) = (magnitude / g, tps / g);

        if !has_finite_decimal(den) {
            return format!("{sign}{num}/{den}");
        }
        let whole = magnitude / tps;
        let mut rest = magnitude % tps;
        let mut out = format!("{sign}{whole}");
        if rest != 0 {
            out.push('.');
            // At most 12 digits, because den divides 2^12 · 5^6. rest × 10 < 10 · TPS fits a u64.
            while rest != 0 {
                rest *= 10;
                out.push(char::from(b'0' + (rest / tps) as u8));
                rest %= tps;
            }
        }
        out
    }
}

impl fmt::Display for Time {
    /// Seconds, as in the project file (`2.5`, `1001/30000`). No unit is appended.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_seconds_string())
    }
}

impl Serialize for Time {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_seconds_string())
    }
}

impl<'de> Deserialize<'de> for Time {
    /// Reads a seconds string. Inexact values are rounded and reported to [`collect_rounding_warnings`].
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Time, D::Error> {
        struct SecondsVisitor;
        impl de::Visitor<'_> for SecondsVisitor {
            type Value = Time;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a time in seconds as a string, like \"2.5\" or \"1001/30000\"")
            }
            fn visit_str<E: de::Error>(self, text: &str) -> Result<Time, E> {
                let (time, warning) = Time::parse_seconds(text).map_err(E::custom)?;
                if let Some(warning) = warning {
                    report_rounding(warning);
                }
                Ok(time)
            }
        }
        deserializer.deserialize_str(SecondsVisitor)
    }
}

/// The non-empty, all-ASCII-digit bytes of `s`, or `None`.
fn digits(s: &str) -> Option<&[u8]> {
    let bytes = s.as_bytes();
    (!bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit)).then_some(bytes)
}

fn parse_i64_digits(s: &str) -> Result<i64, &'static str> {
    let bytes = digits(s).ok_or("expected a number like 2.5 or 1001/30000")?;
    let mut value: i64 = 0;
    for &d in bytes {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(i64::from(d - b'0')))
            .ok_or("the numbers of a fraction must fit in 64 bits")?;
    }
    Ok(value)
}

/// What is left over after rounding a fraction of a tick down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rest {
    Zero,
    BelowHalf,
    Half,
    AboveHalf,
}

/// Multiplies the decimal fraction `0.d1 d2 d3 …` by the tick rate, exactly and for any number of digits.
///
/// Returns the whole ticks (`< TPS`) and how big the leftover fraction of a tick is. This is schoolbook
/// multiplication from the last digit to the first: each step produces one digit of the leftover and carries
/// the rest to the next digit. The carry stays below TPS, so everything fits a `u64`.
fn fraction_times_tps(frac_digits: &[u8]) -> (u64, Rest) {
    let tps = TPS.unsigned_abs();
    let mut carry: u64 = 0;
    let mut leftover_nonzero_after_first = false;
    let mut first_leftover_digit = 0u64;
    for (i, &d) in frac_digits.iter().enumerate().rev() {
        let product = u64::from(d - b'0') * tps + carry;
        let leftover_digit = product % 10;
        carry = product / 10;
        if i == 0 {
            first_leftover_digit = leftover_digit;
        } else if leftover_digit != 0 {
            leftover_nonzero_after_first = true;
        }
    }
    let rest = match (first_leftover_digit, leftover_nonzero_after_first) {
        (0, false) => Rest::Zero,
        (5, false) => Rest::Half,
        (d, _) if d >= 5 => Rest::AboveHalf,
        _ => Rest::BelowHalf,
    };
    (carry, rest)
}

/// True if `1/den` has a finite decimal expansion (den has no prime factors besides 2 and 5).
fn has_finite_decimal(mut den: u64) -> bool {
    if den == 0 {
        return false;
    }
    while den.is_multiple_of(2) {
        den /= 2;
    }
    while den.is_multiple_of(5) {
        den /= 5;
    }
    den == 1
}

// ---------------------------------------------------------------------------------------------------------
// FrameRate
// ---------------------------------------------------------------------------------------------------------

/// Frames per second, an exact fraction greater than 0. `"30"` or `"30000/1001"` in the file.
///
/// A rate may be at most [`Time::TICKS_PER_SECOND`] frames per second, so that every frame lasts at least one
/// tick and distinct frames always start at distinct times.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameRate(Rational);

impl FrameRate {
    /// Checks and stores a rate. Fails unless `0 < rate <= 254016000000`.
    pub fn new(rate: Rational) -> Result<FrameRate, TimeError> {
        let invalid = || TimeError::InvalidFrameRate(format!("{}/{}", rate.numer(), rate.denom()));
        let (num, den) = normalized(rate).map_err(|_| invalid())?;
        if num <= 0 || num > den * TPS_WIDE {
            return Err(invalid());
        }
        let num = i64::try_from(num).map_err(|_| invalid())?;
        let den = i64::try_from(den).map_err(|_| invalid())?;
        Ok(FrameRate(Rational::new_raw(num, den))) // already reduced with den > 0
    }

    /// `num / den` frames per second, e.g. `FrameRate::from_fraction(30000, 1001)` for NTSC 29.97.
    pub fn from_fraction(num: i64, den: i64) -> Result<FrameRate, TimeError> {
        // `Ratio::new` would panic on a zero denominator, so build it raw; `new` reduces and checks it.
        FrameRate::new(Rational::new_raw(num, den))
    }

    /// A whole number of frames per second, e.g. 30.
    pub fn from_integer(fps: u32) -> Result<FrameRate, TimeError> {
        FrameRate::from_fraction(i64::from(fps), 1)
    }

    /// The rate as a reduced fraction with a positive denominator.
    pub fn as_rational(self) -> Rational {
        self.0
    }

    /// For display and estimates only; exact maths stays in rationals.
    pub fn as_f64(self) -> f64 {
        *self.0.numer() as f64 / *self.0.denom() as f64
    }

    /// True if every frame starts exactly on a tick, so [`Time::from_frame`] never rounds. True for every
    /// frame rate listed in ADR 0005.
    pub fn has_exact_frame_times(self) -> bool {
        self.grid().is_exact()
    }

    /// Reads `"30"` or `"30000/1001"`. Decimals such as `"29.97"` are refused on purpose: they are not the
    /// NTSC rate.
    pub fn parse(text: &str) -> Result<FrameRate, TimeError> {
        let rational = parse_rational_as(text, "a frame rate")?;
        FrameRate::new(rational)
    }

    fn grid(self) -> Grid {
        Grid::from_rate(i128::from(*self.0.numer()), i128::from(*self.0.denom()))
    }
}

impl TryFrom<Rational> for FrameRate {
    type Error = TimeError;
    fn try_from(rate: Rational) -> Result<FrameRate, TimeError> {
        FrameRate::new(rate)
    }
}

impl FromStr for FrameRate {
    type Err = TimeError;
    fn from_str(text: &str) -> Result<FrameRate, TimeError> {
        FrameRate::parse(text)
    }
}

impl fmt::Display for FrameRate {
    /// `30` or `30000/1001`, as in the project file.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_rational(self.0))
    }
}

impl Serialize for FrameRate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format_rational(self.0))
    }
}

impl<'de> Deserialize<'de> for FrameRate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<FrameRate, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        FrameRate::parse(&text).map_err(de::Error::custom)
    }
}

// ---------------------------------------------------------------------------------------------------------
// Fractions as text
// ---------------------------------------------------------------------------------------------------------

/// Writes a fraction the way the project file stores it: `"2"`, `"1/2"`, `"-30000/1001"` (reduced, sign on
/// the numerator). Used for frame rates and clip speeds.
pub fn format_rational(r: Rational) -> String {
    match normalized(r) {
        Ok((num, 1)) => num.to_string(),
        Ok((num, den)) => format!("{num}/{den}"),
        // Only reachable through `Ratio::new_raw(_, 0)`; write it as is rather than panic.
        Err(_) => format!("{}/{}", r.numer(), r.denom()),
    }
}

/// Reads `"2"`, `"1/2"` or `"-30000/1001"` exactly. Both numbers must fit an `i64`; the denominator must not
/// be 0. Decimals are refused.
pub fn parse_rational(text: &str) -> Result<Rational, TimeError> {
    parse_rational_as(text, "a fraction")
}

fn parse_rational_as(text: &str, expected: &'static str) -> Result<Rational, TimeError> {
    let fail = |reason| TimeError::Parse {
        text: text.to_owned(),
        expected,
        reason,
    };
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (num, den) = match body.split_once('/') {
        Some((num, den)) => (
            parse_rational_digits(num).map_err(fail)?,
            parse_rational_digits(den).map_err(fail)?,
        ),
        None => (parse_rational_digits(body).map_err(fail)?, 1),
    };
    if den == 0 {
        return Err(fail("the denominator is 0"));
    }
    let num = if negative { -num } else { num }; // num >= 0, so negating cannot overflow
    Ok(Rational::new(num, den)) // den > 0: reduces without panicking
}

fn parse_rational_digits(s: &str) -> Result<i64, &'static str> {
    parse_i64_digits(s).map_err(|reason| {
        if s.contains('.') {
            "write an exact fraction like 30000/1001 instead of a decimal"
        } else {
            reason
        }
    })
}

/// Serde helpers to store a [`Rational`] as a string (`"1/2"`), for `#[serde(with = "...")]` fields such as
/// clip speeds:
///
/// ```
/// use cts_core::time::Rational;
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// struct Speed {
///     #[serde(with = "cts_core::time::rational_string")]
///     rate: Rational,
/// }
/// let json = serde_json::to_string(&Speed { rate: Rational::new(1, 2) }).unwrap();
/// assert_eq!(json, r#"{"rate":"1/2"}"#);
/// ```
pub mod rational_string {
    use super::{Rational, format_rational, parse_rational};
    use serde::{Deserialize, Deserializer, Serializer, de};

    /// Writes the fraction as `"n"` or `"n/d"`.
    pub fn serialize<S: Serializer>(value: &Rational, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format_rational(*value))
    }

    /// Reads `"n"` or `"n/d"`.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Rational, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        parse_rational(&text).map_err(de::Error::custom)
    }
}

// ---------------------------------------------------------------------------------------------------------
// TimeRange
// ---------------------------------------------------------------------------------------------------------

/// A stretch of time from `start` up to, but not including, `end` (half-open: `[start, end)`).
///
/// A clip from 0 s to 2 s and one from 2 s to 4 s touch but do not overlap. A range with `start == end` is
/// empty. `start > end` is invalid; [`TimeRange::new`] refuses it, but the fields are public, so code that
/// builds a range directly must keep `start <= end` itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TimeRange {
    pub start: Time,
    pub end: Time,
}

impl TimeRange {
    /// The range `[start, end)`. Fails if `start > end`.
    pub fn new(start: Time, end: Time) -> Result<TimeRange, TimeError> {
        if start > end {
            return Err(TimeError::InvalidRange { start, end });
        }
        Ok(TimeRange { start, end })
    }

    /// The range that starts at `start` and lasts `duration` (which must not be negative).
    pub fn from_start_duration(start: Time, duration: Time) -> Result<TimeRange, TimeError> {
        TimeRange::new(start, start.checked_add(duration)?)
    }

    /// `end - start`.
    pub fn duration(self) -> Result<Time, TimeError> {
        self.end.checked_sub(self.start)
    }

    /// True if the range contains no time at all.
    pub fn is_empty(self) -> bool {
        self.start >= self.end
    }

    /// True if `t` lies in `[start, end)`.
    pub fn contains(self, t: Time) -> bool {
        self.start <= t && t < self.end
    }

    /// True if both ranges share some time. Touching ranges (`a.end == b.start`) do not overlap.
    pub fn overlaps(self, other: TimeRange) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// The time both ranges share, or `None` if they do not overlap.
    pub fn intersection(self, other: TimeRange) -> Option<TimeRange> {
        let range = TimeRange {
            start: self.start.max(other.start),
            end: self.end.min(other.end),
        };
        (!range.is_empty()).then_some(range)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_rate_factorisation() {
        assert_eq!(
            TPS,
            2_i64.pow(12) * 3_i64.pow(4) * 5_i64.pow(6) * 7_i64.pow(2)
        );
    }

    #[test]
    fn div_nearest_ties_go_up() {
        assert_eq!(div_nearest(5, 2), 3); // 2.5 -> 3
        assert_eq!(div_nearest(-5, 2), -2); // -2.5 -> -2
        assert_eq!(div_nearest(7, 3), 2); // 2.33 -> 2
        assert_eq!(div_nearest(-7, 3), -2); // -2.33 -> -2
        assert_eq!(div_nearest(-8, 3), -3); // -2.67 -> -3
    }

    #[test]
    fn fraction_times_tps_classifies_rest() {
        let tps = TPS.unsigned_abs();
        // 0.5 s = TPS / 2 ticks, exact.
        assert_eq!(fraction_times_tps(b"5"), (tps / 2, Rest::Zero));
        // 10^-13 s = 0.0254016 ticks.
        assert_eq!(fraction_times_tps(b"0000000000001"), (0, Rest::BelowHalf));
        // 5·10^-12 s = 1.27008 ticks.
        assert_eq!(fraction_times_tps(b"000000000005"), (1, Rest::BelowHalf));
        // 6·10^-12 s = 1.524096 ticks.
        assert_eq!(fraction_times_tps(b"000000000006"), (1, Rest::AboveHalf));
        // 7.8125·10^-9 s = 5^7 / 10^13 s = 3969/2 = 1984.5 ticks: an exact tie.
        assert_eq!(fraction_times_tps(b"0000000078125"), (1984, Rest::Half));
        // 7.81250000000000000001·10^-9 s is just above the tie.
        assert_eq!(
            fraction_times_tps(b"00000000781250000000000000001"),
            (1984, Rest::AboveHalf)
        );
        // Trailing zeros never matter.
        assert_eq!(
            fraction_times_tps(b"5000000000000000000000000000"),
            (tps / 2, Rest::Zero)
        );
    }

    #[test]
    fn exact_half_tick_ties_round_toward_plus_infinity() {
        // Decimal path: 1984.5 ticks -> 1985, -1984.5 ticks -> -1984.
        let (t, w) = Time::parse_seconds("0.0000000078125").unwrap();
        assert_eq!((t.ticks(), w.is_some()), (1985, true));
        let (t, w) = Time::parse_seconds("-0.0000000078125").unwrap();
        assert_eq!((t.ticks(), w.is_some()), (-1984, true));
        // Fraction path: 1/(2·TPS) s is exactly half a tick.
        let text = format!("1/{}", 2 * TPS);
        let (t, w) = Time::parse_seconds(&text).unwrap();
        assert_eq!((t.ticks(), w.is_some()), (1, true));
        let (t, _) = Time::parse_seconds(&format!("-{text}")).unwrap();
        assert_eq!(t.ticks(), 0);
    }

    #[test]
    fn grid_floor_index_matches_rounded_points_for_exotic_rates() {
        for (num, den) in [
            (11, 1),
            (7, 3),
            (1_000_000_007, 1),
            (TPS, 1),
            (TPS - 1, 1),
            (2 * TPS - 1, 2),
        ] {
            let grid = Grid::from_rate(i128::from(num), i128::from(den));
            for n in -2000..2000_i128 {
                let p = grid.point(n).unwrap();
                assert_eq!(
                    grid.floor_index(Time(p as i64)),
                    n,
                    "rate {num}/{den} frame {n}"
                );
                assert_eq!(
                    grid.floor_index(Time(p as i64 - 1)),
                    n - 1,
                    "rate {num}/{den} frame {n}"
                );
            }
        }
    }

    #[test]
    fn frame_rate_as_f64_for_display() {
        assert_eq!(FrameRate::from_integer(30).unwrap().as_f64(), 30.0);
        let ntsc = FrameRate::from_fraction(30000, 1001).unwrap().as_f64();
        assert!((ntsc - 30000.0 / 1001.0).abs() < 1e-12, "{ntsc}");
    }
}
