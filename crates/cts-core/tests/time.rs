//! Tests for `cts_core::time` (plan task C1). The rate lists come from ADR 0005, "Premiere ticks".

use cts_core::time::{
    FrameRate, Rational, Time, TimeError, TimeRange, collect_rounding_warnings, format_rational,
    parse_rational,
};

const TPS: i64 = Time::TICKS_PER_SECOND;

/// Frame rates ADR 0005 lists as exact.
const FRAME_RATES: [(i64, i64); 13] = [
    (24, 1),
    (25, 1),
    (30, 1),
    (48, 1),
    (50, 1),
    (60, 1),
    (90, 1),
    (100, 1),
    (120, 1),
    (240, 1),
    (24000, 1001),
    (30000, 1001),
    (60000, 1001),
];

/// Audio sample rates ADR 0005 lists as exact.
const SAMPLE_RATES: [u32; 10] = [
    8000, 11025, 16000, 22050, 32000, 44100, 48000, 88200, 96000, 192000,
];

/// File timescales (time base 1/N) ADR 0005 lists as exact.
const TIMESCALES: [i64; 6] = [600, 1000, 90000, 12800, 15360, 1_000_000];

fn rate(num: i64, den: i64) -> FrameRate {
    FrameRate::from_fraction(num, den).unwrap()
}

fn ticks(t: i64) -> Time {
    Time::from_ticks(t)
}

fn secs(text: &str) -> Time {
    let (t, warning) = Time::parse_seconds(text).unwrap();
    assert_eq!(warning, None, "{text} should be exact");
    t
}

// ----- exactness ---------------------------------------------------------------------------------------------

#[test]
fn every_listed_frame_rate_is_exact() {
    let frames = [
        0,
        1,
        2,
        999,
        1000,
        1001,
        24000,
        30000,
        60000,
        1_000_000,
        123_456_789,
        -1,
        -1001,
        -987_654,
    ];
    for (num, den) in FRAME_RATES {
        let r = rate(num, den);
        assert!(r.has_exact_frame_times(), "{num}/{den}");
        for n in frames {
            let t = Time::from_frame(n, r).unwrap();
            // Exact: t · num == n · den · TPS, with no remainder anywhere.
            assert_eq!(
                i128::from(t.ticks()) * i128::from(num),
                i128::from(n) * i128::from(den) * i128::from(TPS),
                "frame {n} at {num}/{den}"
            );
            assert_eq!(t.frame_floor(r), n);
            assert_eq!(ticks(t.ticks() - 1).frame_floor(r), n - 1);
            assert_eq!(t.snap_to_frame(r).unwrap(), t);
        }
    }
}

#[test]
fn every_listed_sample_rate_is_exact() {
    let samples = [0_u64, 1, 2, 47_999, 48_000, 44_100, 1 << 32, 10_000_000_000];
    for sr in SAMPLE_RATES {
        assert_eq!(TPS % i64::from(sr), 0, "{sr} Hz divides the tick rate");
        for n in samples {
            let t = Time::from_samples(n, sr).unwrap();
            assert_eq!(
                i128::from(t.ticks()) * i128::from(sr),
                i128::from(n) * i128::from(TPS),
                "{n} @ {sr}"
            );
            assert_eq!(t.to_samples(sr).unwrap(), n);
            if n > 0 {
                assert_eq!(ticks(t.ticks() - 1).to_samples(sr).unwrap(), n - 1);
            }
        }
    }
}

#[test]
fn every_listed_timescale_is_exact() {
    let pts_values = [
        0,
        1,
        -1,
        7,
        512,
        1001,
        90_000,
        123_456_789,
        -98_765_432,
        1 << 32,
    ];
    for scale in TIMESCALES {
        assert_eq!(TPS % scale, 0, "timescale {scale} divides the tick rate");
        let unit = Rational::new(1, scale);
        for pts in pts_values {
            let t = Time::from_units(pts, unit).unwrap();
            assert_eq!(
                i128::from(t.ticks()) * i128::from(scale),
                i128::from(pts) * i128::from(TPS)
            );
        }
    }
    // A time base like 1001/30000 (one frame per tick of the time base) is exact as well.
    assert_eq!(
        Time::from_units(3, Rational::new(1001, 30000)).unwrap(),
        Time::from_frame(3, rate(30000, 1001)).unwrap()
    );
}

#[test]
fn nanoseconds_are_not_exact_and_round_to_nearest() {
    // ADR 0005: nanoseconds do not divide the tick rate. 1 ns = 254.016 ticks -> 254.
    let unit = Rational::new(1, 1_000_000_000);
    assert_eq!(Time::from_units(1, unit).unwrap().ticks(), 254);
    // 2 ns = 508.032 -> 508; 500 ns = 127008 exactly; 1 s exactly.
    assert_eq!(Time::from_units(2, unit).unwrap().ticks(), 508);
    assert_eq!(Time::from_units(500, unit).unwrap().ticks(), 127_008);
    assert_eq!(Time::from_units(1_000_000_000, unit).unwrap().ticks(), TPS);
    // The spike bug: 45 ms in ns × ticks/s overflows i64 (4.5e7 · 2.54e11 ≈ 1.1e19). Here it does not.
    assert_eq!(Time::from_units(45_000_000, unit).unwrap(), secs("0.045"));
    assert_eq!(
        Time::from_units(3_600_000_000_000, unit).unwrap(),
        Time::from_seconds(3600).unwrap()
    );
}

// ----- frames ------------------------------------------------------------------------------------------------

#[test]
fn ntsc_round_trip_for_a_million_frames() {
    let r = rate(30000, 1001);
    let mut previous = None;
    for n in 0..1_000_000_i64 {
        let t = Time::from_frame(n, r).unwrap();
        assert_eq!(t.ticks(), n * 8_475_667_200, "frame {n}"); // 1001 · TPS / 30000 ticks per frame
        assert_eq!(t.frame_floor(r), n, "frame {n}");
        assert_eq!(t.snap_to_frame(r).unwrap(), t, "frame {n}");
        if let Some(p) = previous {
            assert!(p < t);
        }
        previous = Some(t);
    }
}

#[test]
fn frame_floor_rounds_down_including_negative_times() {
    let r = rate(30, 1);
    let frame = TPS / 30;
    assert_eq!(ticks(0).frame_floor(r), 0);
    assert_eq!(ticks(frame - 1).frame_floor(r), 0);
    assert_eq!(ticks(frame).frame_floor(r), 1);
    assert_eq!(ticks(-1).frame_floor(r), -1);
    assert_eq!(ticks(-frame).frame_floor(r), -1);
    assert_eq!(ticks(-frame - 1).frame_floor(r), -2);
}

#[test]
fn snap_goes_to_nearest_frame_and_ties_go_later() {
    let r = rate(30, 1);
    let frame = TPS / 30; // even, so half a frame is a whole tick
    let half = frame / 2;
    assert_eq!(ticks(half - 1).snap_to_frame(r).unwrap(), ticks(0));
    assert_eq!(ticks(half).snap_to_frame(r).unwrap(), ticks(frame)); // tie -> later
    assert_eq!(ticks(half + 1).snap_to_frame(r).unwrap(), ticks(frame));
    assert_eq!(ticks(-half).snap_to_frame(r).unwrap(), ticks(0)); // tie -> later, also below zero
    assert_eq!(ticks(-half - 1).snap_to_frame(r).unwrap(), ticks(-frame));
    // Shifting by whole frames never changes the decision.
    for k in [-5, 0, 7] {
        let base = k * frame;
        assert_eq!(
            ticks(base + half).snap_to_frame(r).unwrap(),
            ticks(base + frame)
        );
    }
}

#[test]
fn exotic_rates_round_frame_starts_and_stay_consistent() {
    for (num, den) in [
        (11, 1),
        (7, 3),
        (13, 1),
        (1_000_000_007, 1000),
        (Time::TICKS_PER_SECOND, 1),
    ] {
        let r = rate(num, den);
        for n in -3000..3000 {
            let t = Time::from_frame(n, r).unwrap();
            // Nearest tick: |t·num - n·den·TPS| <= num/2.
            let error = i128::from(t.ticks()) * i128::from(num)
                - i128::from(n) * i128::from(den) * i128::from(TPS);
            assert!(2 * error.abs() <= i128::from(num), "{num}/{den} frame {n}");
            assert_eq!(t.frame_floor(r), n, "{num}/{den} frame {n}");
            assert_eq!(
                ticks(t.ticks() - 1).frame_floor(r),
                n - 1,
                "{num}/{den} frame {n}"
            );
            assert_eq!(t.snap_to_frame(r).unwrap(), t);
        }
    }
    assert!(!rate(11, 1).has_exact_frame_times());
    // 1/11 s = 23092363636.36… ticks -> 23092363636.
    assert_eq!(
        Time::from_frame(1, rate(11, 1)).unwrap().ticks(),
        23_092_363_636
    );
}

// ----- time × speed ------------------------------------------------------------------------------------------

#[test]
fn mul_rational_floor_rounds_down() {
    let two_s = Time::from_seconds(2).unwrap();
    assert_eq!(
        two_s.mul_rational_floor(Rational::new(1, 2)).unwrap(),
        Time::from_seconds(1).unwrap()
    );
    assert_eq!(
        two_s.mul_rational_floor(Rational::new(3, 1)).unwrap(),
        Time::from_seconds(6).unwrap()
    );
    assert_eq!(
        ticks(1).mul_rational_floor(Rational::new(1, 2)).unwrap(),
        ticks(0)
    );
    assert_eq!(
        ticks(-1).mul_rational_floor(Rational::new(1, 2)).unwrap(),
        ticks(-1)
    );
    assert_eq!(
        ticks(10).mul_rational_floor(Rational::new(-1, 3)).unwrap(),
        ticks(-4)
    );
    // Unreduced fractions with a negative denominator are fine.
    assert_eq!(
        ticks(10)
            .mul_rational_floor(Rational::new_raw(2, -6))
            .unwrap(),
        ticks(-4)
    );
    // The intermediate product needs i128: MAX × (i64::MAX / i64::MAX) is just MAX.
    assert_eq!(
        Time::MAX
            .mul_rational_floor(Rational::new_raw(i64::MAX, i64::MAX))
            .unwrap(),
        Time::MAX
    );
    assert_eq!(
        Time::MAX
            .mul_rational_floor(Rational::new(i64::MAX - 1, i64::MAX))
            .unwrap(),
        ticks(i64::MAX - 1)
    );
    assert_eq!(
        ticks(1).mul_rational_floor(Rational::new_raw(1, 0)),
        Err(TimeError::ZeroDenominator)
    );
}

// ----- strings -----------------------------------------------------------------------------------------------

#[test]
fn canonical_strings_round_trip_exactly() {
    for text in [
        "2.5",
        "10",
        "1001/30000",
        "-1/3",
        "0",
        "-2.5",
        "14.957",
        "0.000001",
        "0.04",
        "-0.04",
        "1/3",
        "10/3",
        "1/254016000000",
        "-1/254016000000",
        "36310201",
    ] {
        let t = secs(text);
        assert_eq!(t.to_seconds_string(), text);
        assert_eq!(t.to_string(), text);
    }
    assert_eq!(secs("2.5").ticks(), 5 * TPS / 2);
    assert_eq!(secs("10").ticks(), 10 * TPS);
    assert_eq!(
        secs("1001/30000"),
        Time::from_frame(1, rate(30000, 1001)).unwrap()
    );
    assert_eq!(secs("-1/3").ticks(), -TPS / 3);
}

#[test]
fn formatting_picks_decimal_or_fraction() {
    assert_eq!(Time::ZERO.to_seconds_string(), "0");
    assert_eq!(
        Time::from_frame(1, rate(25, 1))
            .unwrap()
            .to_seconds_string(),
        "0.04"
    );
    assert_eq!(
        Time::from_frame(1, rate(30, 1))
            .unwrap()
            .to_seconds_string(),
        "1/30"
    );
    assert_eq!(
        Time::from_frame(1, rate(24000, 1001))
            .unwrap()
            .to_seconds_string(),
        "1001/24000"
    );
    assert_eq!(
        Time::from_samples(1, 48000).unwrap().to_seconds_string(),
        "1/48000"
    );
    assert_eq!(
        Time::from_samples(1, 32000).unwrap().to_seconds_string(),
        "0.00003125"
    );
    // The smallest decimal step is 3^4 · 7^2 = 3969 ticks = 1/64000000 s, which has 12 decimal places.
    assert_eq!(ticks(3969).to_seconds_string(), "0.000000015625");
    assert_eq!(ticks(3968).to_seconds_string(), "31/1984500000");
    // Extremes format and parse back.
    for t in [Time::MAX, Time::MIN, ticks(1), ticks(-1)] {
        let text = t.to_seconds_string();
        assert_eq!(secs(&text), t, "{text}");
    }
}

#[test]
fn non_canonical_strings_parse_to_the_same_value() {
    assert_eq!(secs("2.50"), secs("2.5"));
    assert_eq!(secs("002.5"), secs("2.5"));
    assert_eq!(secs("5/2"), secs("2.5"));
    assert_eq!(secs("-0"), Time::ZERO);
    assert_eq!(secs("2/6"), secs("1/3"));
    assert_eq!(
        secs("10.000000000000000000000000000000000000000000"),
        secs("10")
    );
    assert_eq!(
        secs("0000000000000000000000000000000000000000000001"),
        secs("1")
    );
}

#[test]
fn inexact_strings_round_to_nearest_with_a_warning() {
    let (t, warning) = Time::parse_seconds("1/11").unwrap();
    assert_eq!(t.ticks(), 23_092_363_636); // 23092363636.36…
    let warning = warning.unwrap();
    assert_eq!(warning.text, "1/11");
    assert_eq!(warning.rounded, t);
    assert!(warning.to_string().contains("1/11"));

    let (t, warning) = Time::parse_seconds("-1/11").unwrap();
    assert_eq!((t.ticks(), warning.is_some()), (-23_092_363_636, true));
    // 2/11 s = 46184727272.72… -> up.
    assert_eq!(
        Time::parse_seconds("2/11").unwrap().0.ticks(),
        46_184_727_273
    );
    // 10^-13 s is 0.0254 ticks -> 0, with a warning.
    let (t, warning) = Time::parse_seconds("0.0000000000001").unwrap();
    assert_eq!((t, warning.is_some()), (Time::ZERO, true));
    // A long decimal: 1/3 to 40 digits is within half a tick of 1/3.
    let (t, warning) = Time::parse_seconds("0.3333333333333333333333333333333333333333").unwrap();
    assert_eq!((t, warning.is_some()), (secs("1/3"), true));
}

#[test]
fn malformed_strings_are_errors() {
    for text in [
        "", "-", "+1", " 1", "1 ", "1e3", "1.", ".5", "-.5", "1/0", "1/-3", "-1/-3", "--1",
        "1/2/3", "abc", "1,5", "1.5/2", "/2", "2/", "0x10", "١",
    ] {
        assert!(
            matches!(Time::parse_seconds(text), Err(TimeError::Parse { .. })),
            "{text:?} should fail"
        );
    }
    // Fractions must fit in 64 bits.
    assert!(Time::parse_seconds("1/99999999999999999999").is_err());
}

// ----- overflow ----------------------------------------------------------------------------------------------

#[test]
fn overflow_at_the_i64_limit_is_an_error_not_a_panic() {
    let one = ticks(1);
    assert_eq!(Time::MAX.checked_add(one), Err(TimeError::Overflow));
    assert_eq!(Time::MIN.checked_sub(one), Err(TimeError::Overflow));
    assert_eq!(Time::MIN.checked_neg(), Err(TimeError::Overflow));
    assert_eq!(Time::MAX.checked_add(Time::ZERO), Ok(Time::MAX));
    assert_eq!(
        Time::MAX.checked_neg().unwrap().checked_sub(one),
        Ok(Time::MIN)
    );

    assert_eq!(Time::from_seconds(i64::MAX), Err(TimeError::Overflow));
    assert_eq!(Time::from_seconds(36_310_202), Err(TimeError::Overflow)); // just past i64::MAX / TPS
    assert!(Time::from_seconds(36_310_201).is_ok());

    let r = rate(30, 1);
    assert_eq!(Time::from_frame(i64::MAX, r), Err(TimeError::Overflow));
    assert_eq!(Time::from_frame(i64::MIN, r), Err(TimeError::Overflow));
    assert_eq!(
        Time::from_frame(1, rate(1, i64::MAX)),
        Err(TimeError::Overflow)
    );
    let last_frame = Time::MAX.frame_floor(r);
    assert!(Time::from_frame(last_frame, r).is_ok());
    assert_eq!(
        Time::from_frame(last_frame + 1, r),
        Err(TimeError::Overflow)
    );

    assert_eq!(
        Time::MAX.mul_rational_floor(Rational::new(2, 1)),
        Err(TimeError::Overflow)
    );
    assert_eq!(
        Time::MIN.mul_rational_floor(Rational::new(-1, 1)),
        Err(TimeError::Overflow)
    );
    assert_eq!(
        Time::MIN.mul_rational_floor(Rational::new(i64::MIN, 1)),
        Err(TimeError::Overflow)
    );

    assert_eq!(
        Time::from_units(i64::MAX, Rational::new(i64::MAX, 1)),
        Err(TimeError::Overflow)
    );
    assert_eq!(
        Time::from_units(i64::MIN, Rational::new(i64::MIN + 1, 1)),
        Err(TimeError::Overflow)
    );
    assert_eq!(Time::from_samples(u64::MAX, 1), Err(TimeError::Overflow));
    assert_eq!(
        Time::from_samples(u64::MAX, 192_000),
        Err(TimeError::Overflow)
    );

    assert!(matches!(
        Time::parse_seconds("40000000"),
        Err(TimeError::Parse { .. })
    ));
    assert!(matches!(
        Time::parse_seconds("-40000000"),
        Err(TimeError::Parse { .. })
    ));
    assert!(matches!(
        Time::parse_seconds("9223372036854775807/1"),
        Err(TimeError::Parse { .. })
    ));
    assert!(Time::parse_seconds(&"9".repeat(200)).is_err());
}

#[test]
fn extreme_times_and_rates_never_panic() {
    let rates = [
        rate(1, i64::MAX),
        rate(1, 1),
        rate(30000, 1001),
        rate(11, 1),
        rate(i64::MAX, i64::MAX - 1),
        rate(i64::MAX - 2, 1_000_000_000_000),
        rate(TPS, 1),
    ];
    for r in rates {
        for t in [
            Time::MIN,
            ticks(i64::MIN + 1),
            ticks(-1),
            Time::ZERO,
            ticks(1),
            ticks(i64::MAX - 1),
            Time::MAX,
        ] {
            let n = t.frame_floor(r);
            // The frame containing t starts at or before t, unless that start is outside the range.
            if let Ok(start) = Time::from_frame(n, r) {
                assert!(start <= t);
            }
            if let Ok(next) = Time::from_frame(n.saturating_add(1), r) {
                assert!(n == i64::MAX || next > t);
            }
            let _ = t.snap_to_frame(r);
        }
    }
    // At one frame per tick, every tick is a frame.
    let r = rate(TPS, 1);
    assert_eq!(Time::MAX.frame_floor(r), i64::MAX);
    assert_eq!(Time::MIN.frame_floor(r), i64::MIN);
    assert_eq!(Time::MAX.snap_to_frame(r), Ok(Time::MAX));
    assert_eq!(Time::MIN.snap_to_frame(r), Ok(Time::MIN));
    // MAX is 0.077 s after the last whole second. At 1 fps it snaps back to that second; at 10 fps the
    // nearest frame (0.1 s after the second) lies past MAX, which is an error.
    let last_second = Time::from_seconds(i64::MAX / TPS).unwrap();
    assert_eq!(Time::MAX.frame_floor(rate(1, 1)), i64::MAX / TPS);
    assert_eq!(Time::MAX.snap_to_frame(rate(1, 1)), Ok(last_second));
    assert_eq!(
        Time::MAX.snap_to_frame(rate(10, 1)),
        Err(TimeError::Overflow)
    );
}

// ----- samples -----------------------------------------------------------------------------------------------

#[test]
fn sample_errors() {
    assert_eq!(Time::from_samples(1, 0), Err(TimeError::ZeroSampleRate));
    assert_eq!(Time::ZERO.to_samples(0), Err(TimeError::ZeroSampleRate));
    assert_eq!(
        ticks(-1).to_samples(48000),
        Err(TimeError::NegativeTime(ticks(-1)))
    );
    // Max time in samples at 192 kHz fits easily.
    assert!(Time::MAX.to_samples(192_000).is_ok());
}

#[test]
fn unusual_sample_rates_round_to_nearest() {
    // 11 Hz does not divide the tick rate.
    assert_eq!(Time::from_samples(1, 11).unwrap().ticks(), 23_092_363_636);
    for n in 0..5000 {
        let t = Time::from_samples(n, 11).unwrap();
        assert_eq!(t.to_samples(11).unwrap(), n);
    }
}

// ----- frame rates -------------------------------------------------------------------------------------------

#[test]
fn frame_rate_validation() {
    assert!(matches!(
        FrameRate::from_fraction(0, 1),
        Err(TimeError::InvalidFrameRate(_))
    ));
    assert!(matches!(
        FrameRate::from_fraction(-30, 1),
        Err(TimeError::InvalidFrameRate(_))
    ));
    assert!(matches!(
        FrameRate::from_fraction(30, 0),
        Err(TimeError::InvalidFrameRate(_))
    ));
    assert!(matches!(
        FrameRate::from_fraction(TPS + 1, 1),
        Err(TimeError::InvalidFrameRate(_))
    ));
    assert!(matches!(
        FrameRate::from_fraction(i64::MIN, -1),
        Err(TimeError::InvalidFrameRate(_))
    ));
    assert!(FrameRate::from_fraction(TPS, 1).is_ok());
    assert!(FrameRate::from_integer(0).is_err());
    assert_eq!(FrameRate::from_fraction(-30, -1).unwrap(), rate(30, 1));
    assert_eq!(FrameRate::from_fraction(60, 2).unwrap(), rate(30, 1));
    assert_eq!(rate(60, 2).as_rational(), Rational::new(30, 1));
    assert_eq!(
        FrameRate::try_from(Rational::new(24000, 1001)).unwrap(),
        rate(24000, 1001)
    );
}

#[test]
fn frame_rate_text() {
    assert_eq!(rate(30, 1).to_string(), "30");
    assert_eq!(rate(30000, 1001).to_string(), "30000/1001");
    assert_eq!(FrameRate::parse("30000/1001").unwrap(), rate(30000, 1001));
    assert_eq!("25".parse::<FrameRate>().unwrap(), rate(25, 1));
    assert!(FrameRate::parse("29.97").is_err());
    assert!(FrameRate::parse("0").is_err());
    assert!(FrameRate::parse("-30").is_err());
    assert!(FrameRate::parse("30/0").is_err());

    assert_eq!(format_rational(Rational::new(1, 2)), "1/2");
    assert_eq!(format_rational(Rational::new(-4, 2)), "-2");
    assert_eq!(format_rational(Rational::new_raw(2, -4)), "-1/2");
    assert_eq!(parse_rational("-1/2").unwrap(), Rational::new(-1, 2));
    assert_eq!(parse_rational("3").unwrap(), Rational::new(3, 1));
    assert!(parse_rational("0.5").is_err());
}

// ----- serde -------------------------------------------------------------------------------------------------

#[test]
fn serde_writes_and_reads_strings() {
    let t = secs("2.5");
    assert_eq!(serde_json::to_string(&t).unwrap(), r#""2.5""#);
    assert_eq!(serde_json::from_str::<Time>(r#""2.5""#).unwrap(), t);
    let ntsc = Time::from_frame(1, rate(30000, 1001)).unwrap();
    assert_eq!(serde_json::to_string(&ntsc).unwrap(), r#""1001/30000""#);
    assert_eq!(
        serde_json::from_str::<Time>(r#""1001/30000""#).unwrap(),
        ntsc
    );

    assert_eq!(
        serde_json::to_string(&rate(30000, 1001)).unwrap(),
        r#""30000/1001""#
    );
    assert_eq!(
        serde_json::from_str::<FrameRate>(r#""30""#).unwrap(),
        rate(30, 1)
    );

    // Numbers and malformed strings are refused.
    assert!(serde_json::from_str::<Time>("2.5").is_err());
    assert!(serde_json::from_str::<Time>("635040000000").is_err());
    assert!(serde_json::from_str::<Time>(r#""2,5""#).is_err());
    assert!(serde_json::from_str::<FrameRate>("30").is_err());
    assert!(serde_json::from_str::<FrameRate>(r#""29.97""#).is_err());
}

#[test]
fn rounding_warnings_reach_the_collector() {
    #[derive(serde::Deserialize)]
    struct Clip {
        start: Time,
        duration: Time,
    }
    let json = r#"{ "start": "1/11", "duration": "2.5" }"#;
    let (clip, warnings) = collect_rounding_warnings(|| serde_json::from_str::<Clip>(json));
    let clip = clip.unwrap();
    assert_eq!(clip.start.ticks(), 23_092_363_636);
    assert_eq!(clip.duration, secs("2.5"));
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].text, "1/11");
    assert_eq!(warnings[0].rounded, clip.start);

    // Without a collector the value is still rounded, just not reported.
    assert_eq!(
        serde_json::from_str::<Time>(r#""1/11""#).unwrap().ticks(),
        23_092_363_636
    );

    // Nested collectors: each sees only its own warnings; the outer one is restored afterwards.
    let ((inner, after), outer) = collect_rounding_warnings(|| {
        let (_, inner) =
            collect_rounding_warnings(|| serde_json::from_str::<Time>(r#""1/7000000000000""#));
        let after = serde_json::from_str::<Time>(r#""2/11""#);
        (inner, after)
    });
    assert!(after.is_ok());
    assert_eq!(inner.len(), 1);
    assert_eq!(outer.len(), 1);
    assert_eq!(outer[0].text, "2/11");

    // A panic inside does not leave a collector behind.
    let result = std::panic::catch_unwind(|| {
        collect_rounding_warnings(|| {
            let _ = serde_json::from_str::<Time>(r#""1/11""#);
            if std::hint::black_box(true) {
                panic!("boom");
            }
        })
    });
    assert!(result.is_err());
    let (_, none) = collect_rounding_warnings(|| ());
    assert!(none.is_empty());
}

// ----- ranges ------------------------------------------------------------------------------------------------

#[test]
fn time_ranges_are_half_open() {
    let s = |n| Time::from_seconds(n).unwrap();
    let a = TimeRange::new(s(0), s(2)).unwrap();
    let b = TimeRange::new(s(2), s(4)).unwrap();
    assert!(a.contains(s(0)));
    assert!(!a.contains(s(2)));
    assert!(!a.overlaps(b));
    assert_eq!(a.intersection(b), None);
    let c = TimeRange::from_start_duration(s(1), s(2)).unwrap();
    assert!(a.overlaps(c));
    assert_eq!(a.intersection(c), Some(TimeRange::new(s(1), s(2)).unwrap()));
    assert_eq!(c.duration(), Ok(s(2)));
    assert!(TimeRange::new(s(1), s(1)).unwrap().is_empty());
    assert_eq!(
        TimeRange::new(s(2), s(1)),
        Err(TimeError::InvalidRange {
            start: s(2),
            end: s(1)
        })
    );
    assert!(TimeRange::from_start_duration(s(1), s(-1)).is_err());
    assert_eq!(
        TimeRange {
            start: Time::MIN,
            end: Time::MAX
        }
        .duration(),
        Err(TimeError::Overflow)
    );
}
