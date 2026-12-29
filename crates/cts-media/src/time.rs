//! Converting FFmpeg timestamps into [`Time`] (ADR 0002 "One conversion function only", ADR 0005 section 2).
//!
//! FFmpeg gives every packet and frame a timestamp: an integer count in the stream's *time base*, a fraction
//! of a second such as 1/90000. [`pts_to_time`] turns such a count into exact ticks. It is the **only**
//! function in the workspace that does this. Frame index lookups compare times produced by it, so if any
//! other code converted timestamps differently (even by one tick), a lookup could pick the wrong frame.

use cts_core::time::{FrameRate, Rational, Time, format_rational};
use ffmpeg_next as ffmpeg;

use crate::MediaError;

/// FFmpeg's "no timestamp" marker, `AV_NOPTS_VALUE`. `ffmpeg-next` doesn't export it as a constant.
pub(crate) const NO_TIMESTAMP: i64 = i64::MIN;

/// The time base FFmpeg uses for container-wide values such as the file duration (`AV_TIME_BASE_Q`):
/// one microsecond.
pub(crate) const MICROSECONDS: Rational = Rational::new_raw(1, 1_000_000);

/// Converts the timestamp `pts`, counted in units of `time_base` seconds, into a [`Time`].
///
/// - **Exact** whenever the time base's denominator divides 254,016,000,000. That covers every timescale
///   ADR 0005 lists (600, 1000, 12800, 15360, 90000, 1000000, all audio sample rates, GIF's 1/100).
///   Any other time base is rounded to the nearest tick (ties toward the later tick); two different
///   timestamps would have to be less than 4 picoseconds apart to land on the same tick.
/// - **Never silent on overflow.** Results beyond about ±420 days, FFmpeg's "no timestamp" marker and
///   time bases that are not positive fractions are errors, never wrapped or clamped values.
///
/// Built on [`Time::from_units`], which does the arithmetic in `i128`.
pub fn pts_to_time(pts: i64, time_base: Rational) -> Result<Time, MediaError> {
    if pts == NO_TIMESTAMP {
        return Err(MediaError::MissingTimestamp);
    }
    check_time_base(time_base)?;
    Time::from_units(pts, time_base).map_err(|source| MediaError::Timestamp {
        pts,
        time_base: format_rational(time_base),
        source,
    })
}

/// Fails unless `time_base` is a fraction greater than zero.
fn check_time_base(time_base: Rational) -> Result<(), MediaError> {
    let num = *time_base.numer();
    let den = *time_base.denom();
    // Positive means: numerator and denominator are non-zero and have the same sign. (A value built with
    // `Ratio::new_raw` can have a negative denominator.)
    let positive = num != 0 && den != 0 && (num > 0) == (den > 0);
    if positive {
        Ok(())
    } else {
        Err(MediaError::InvalidTimeBase { num, den })
    }
}

/// A stream time base from FFmpeg as our [`Rational`], checked to be positive.
pub(crate) fn time_base_from_ffmpeg(time_base: ffmpeg::Rational) -> Result<Rational, MediaError> {
    let num = i64::from(time_base.numerator());
    let den = i64::from(time_base.denominator());
    // Check before `Rational::new`, which panics on a zero denominator.
    let raw = Rational::new_raw(num, den);
    check_time_base(raw)?;
    Ok(Rational::new(num, den))
}

/// A frame rate from FFmpeg, or `None` when FFmpeg doesn't know it (it reports `0/0` then).
pub(crate) fn frame_rate_from_ffmpeg(rate: ffmpeg::Rational) -> Option<FrameRate> {
    let num = i64::from(rate.numerator());
    let den = i64::from(rate.denominator());
    if num <= 0 || den <= 0 {
        return None;
    }
    FrameRate::from_fraction(num, den).ok()
}

/// `Some(ts)` unless `ts` is FFmpeg's "no timestamp" marker.
pub(crate) fn known_timestamp(ts: i64) -> Option<i64> {
    if ts == NO_TIMESTAMP { None } else { Some(ts) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TPS: i64 = Time::TICKS_PER_SECOND;

    fn tb(num: i64, den: i64) -> Rational {
        Rational::new(num, den)
    }

    #[test]
    fn common_time_bases_are_exact() {
        // (time base denominator, a timestamp, the expected ticks computed by hand)
        let cases = [
            (90_000, 3_003, 3_003 * (TPS / 90_000)),
            (1_000, 33, 33 * (TPS / 1_000)),
            (600, 20, 20 * (TPS / 600)),
            (15_360, 512, 512 * (TPS / 15_360)),
            (12_800, 1, TPS / 12_800),
            (1_000_000, 1, TPS / 1_000_000),
            (48_000, 1_024, 1_024 * (TPS / 48_000)),
            (44_100, 1_024, 1_024 * (TPS / 44_100)),
            (100, 7, 7 * (TPS / 100)),
            (25, 1, TPS / 25),
        ];
        for (den, pts, ticks) in cases {
            assert_eq!(
                TPS % den,
                0,
                "test setup: 1/{den} should divide the tick rate"
            );
            assert_eq!(
                pts_to_time(pts, tb(1, den)).unwrap(),
                Time::from_ticks(ticks),
                "1/{den}"
            );
        }
    }

    #[test]
    fn whole_seconds_round_trip_for_ntsc_style_time_bases() {
        // 1001/30000 s per unit: 30000 units are exactly 1001 seconds.
        assert_eq!(
            pts_to_time(30_000, tb(1001, 30_000)).unwrap(),
            Time::from_seconds(1001).unwrap()
        );
    }

    #[test]
    fn negative_timestamps_work() {
        // Edit lists and B-frames produce negative timestamps; they are ordinary times before zero.
        assert_eq!(
            pts_to_time(-4_608, tb(1, 15_360)).unwrap(),
            Time::from_ticks(-4_608 * (TPS / 15_360))
        );
    }

    #[test]
    fn unusual_time_base_rounds_to_nearest_tick() {
        // 1/11 s does not divide the tick rate: 254016000000 / 11 = 23092363636.36..., rounded down.
        assert_eq!(
            pts_to_time(1, tb(1, 11)).unwrap(),
            Time::from_ticks(23_092_363_636)
        );
        // 2/11 = 46184727272.72..., rounded up.
        assert_eq!(
            pts_to_time(2, tb(1, 11)).unwrap(),
            Time::from_ticks(46_184_727_273)
        );
    }

    #[test]
    fn conversion_never_reorders_timestamps() {
        // Rounding must keep order, otherwise "largest timestamp <= t" could pick the wrong frame.
        let time_base = tb(1, 11);
        let mut previous = pts_to_time(-50, time_base).unwrap();
        for pts in -49..50 {
            let time = pts_to_time(pts, time_base).unwrap();
            assert!(time > previous, "pts {pts}");
            previous = time;
        }
    }

    #[test]
    fn overflow_is_an_error_not_a_wrapped_value() {
        // i64::MAX microseconds is about 292,000 years, far beyond the ±420 days a Time holds.
        let err = pts_to_time(i64::MAX, MICROSECONDS).unwrap_err();
        assert!(
            matches!(err, MediaError::Timestamp { pts: i64::MAX, .. }),
            "{err}"
        );
        let err = pts_to_time(i64::MIN + 1, tb(1, 1)).unwrap_err();
        assert!(matches!(err, MediaError::Timestamp { .. }), "{err}");
    }

    #[test]
    fn largest_representable_times_still_convert() {
        // 420 days in microseconds is fine; Time::MAX is about 420.4 days.
        let micros = 420 * 24 * 3600 * 1_000_000_i64;
        assert!(pts_to_time(micros, MICROSECONDS).is_ok());
    }

    #[test]
    fn no_timestamp_marker_is_rejected() {
        assert!(matches!(
            pts_to_time(NO_TIMESTAMP, tb(1, 90_000)),
            Err(MediaError::MissingTimestamp)
        ));
    }

    #[test]
    fn invalid_time_bases_are_rejected() {
        for (num, den) in [(0, 1), (-1, 90_000), (1, 0), (1, -90_000)] {
            let raw = Rational::new_raw(num, den);
            assert!(
                matches!(pts_to_time(1, raw), Err(MediaError::InvalidTimeBase { .. })),
                "{num}/{den}"
            );
        }
        // Both negative is the positive fraction 1/90000.
        assert_eq!(
            pts_to_time(90_000, Rational::new_raw(-1, -90_000)).unwrap(),
            Time::from_seconds(1).unwrap()
        );
    }

    #[test]
    fn ffmpeg_rationals_are_checked() {
        assert_eq!(
            time_base_from_ffmpeg(ffmpeg::Rational::new(1, 90_000)).unwrap(),
            tb(1, 90_000)
        );
        assert!(time_base_from_ffmpeg(ffmpeg::Rational::new(0, 0)).is_err());
        assert!(time_base_from_ffmpeg(ffmpeg::Rational::new(1, 0)).is_err());
        assert_eq!(frame_rate_from_ffmpeg(ffmpeg::Rational::new(0, 0)), None);
        assert_eq!(
            frame_rate_from_ffmpeg(ffmpeg::Rational::new(30_000, 1_001)),
            Some(FrameRate::from_fraction(30_000, 1_001).unwrap())
        );
    }
}
