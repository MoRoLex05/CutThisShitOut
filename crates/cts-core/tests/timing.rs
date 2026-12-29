//! Source time mapping, edge changes and render queries (plan task C5).

use std::collections::BTreeMap;

use cts_core::id::{ClipId, MediaId, SequenceId, TrackId};
use cts_core::model::{
    Clip, ClipContent, Color, Fades, Look, Mix, Motion, Repeat, RepeatMode, Sequence,
    SequenceSettings, Speed, Timing, Track,
};
use cts_core::time::{FrameRate, Rational, Time, TimeRange};

const TPS: i64 = Time::TICKS_PER_SECOND;

fn t(ticks: i64) -> Time {
    Time::from_ticks(ticks)
}

fn ntsc() -> FrameRate {
    FrameRate::from_fraction(30000, 1001).unwrap()
}

fn fps30() -> FrameRate {
    FrameRate::from_integer(30).unwrap()
}

fn frame(n: i64, rate: FrameRate) -> Time {
    Time::from_frame(n, rate).unwrap()
}

fn play(source_in: Time, rate: (i64, i64), reverse: bool, repeat: Option<Repeat>) -> Timing {
    Timing::Play {
        source_in,
        speed: Speed {
            rate: Rational::new(rate.0, rate.1),
            reverse,
        },
        repeat,
    }
}

fn repeat(length: Time, mode: RepeatMode) -> Option<Repeat> {
    Some(Repeat {
        length,
        mode,
        offset: Time::ZERO,
    })
}

fn clip(id: u64, track: u64, start: Time, duration: Time, timing: Timing) -> Clip {
    Clip {
        id: ClipId::from_u64(id),
        track: TrackId::from_u64(track),
        start,
        duration,
        link: None,
        content: ClipContent::Visual {
            media: MediaId::from_u64(9),
            look: Look::default(),
        },
        timing,
        fades: Fades::default(),
        effects: Vec::new(),
    }
}

fn audio(mut clip: Clip, muted: bool) -> Clip {
    clip.content = ClipContent::Audio {
        media: MediaId::from_u64(9),
        stream: 1,
        mix: Mix { volume: 0.5, muted },
    };
    clip
}

/// Tracks 1 and 2 are V1 and V2, 3 and 4 are A1 and A2.
fn sequence(clips: Vec<Clip>) -> Sequence {
    let track = |n| Track::new(TrackId::from_u64(n));
    Sequence {
        id: SequenceId::from_u64(1),
        name: "s".to_owned(),
        settings: SequenceSettings {
            width: 1080,
            height: 1920,
            frame_rate: fps30(),
            sample_rate: 48000,
            background: Color::default(),
        },
        video_tracks: vec![track(1), track(2)],
        audio_tracks: vec![track(3), track(4)],
        clips: clips.into_iter().map(|c| (c.id, c)).collect(),
        transitions: BTreeMap::new(),
    }
}

/// The source frame (at `rate`) shown at each of the clip's output frames.
fn shown(clip: &Clip, rate: FrameRate) -> Vec<i64> {
    let first = clip.start.frame_floor(rate);
    let count = clip.duration.frame_floor(rate);
    (first..first + count)
        .map(|n| {
            let at = clip.source_time_at(frame(n, rate)).unwrap();
            at.frame_floor(rate)
        })
        .collect()
}

#[test]
fn shows_the_expected_source_frames() {
    let f = |n| frame(n, fps30());
    let looped = |mode| repeat(f(3), mode);
    use RepeatMode::{Boomerang, Loop};
    let cases = [
        (
            "normal",
            play(f(5), (1, 1), false, None),
            vec![5, 6, 7, 8, 9, 10, 11, 12],
        ),
        (
            "2x",
            play(f(5), (2, 1), false, None),
            vec![5, 7, 9, 11, 13, 15, 17, 19],
        ),
        (
            "1/2x",
            play(f(5), (1, 2), false, None),
            vec![5, 5, 6, 6, 7, 7, 8, 8],
        ),
        (
            "reverse",
            play(f(5), (1, 1), true, None),
            vec![12, 11, 10, 9, 8, 7, 6, 5],
        ),
        (
            "reverse 2x",
            play(f(5), (2, 1), true, None),
            vec![20, 18, 16, 14, 12, 10, 8, 6],
        ),
        (
            "reverse 1/2x",
            play(f(5), (1, 2), true, None),
            vec![8, 8, 7, 7, 6, 6, 5, 5],
        ),
        (
            "loop",
            play(f(5), (1, 1), false, looped(Loop)),
            vec![5, 6, 7, 5, 6, 7, 5, 6],
        ),
        (
            "loop reverse",
            play(f(5), (1, 1), true, looped(Loop)),
            vec![7, 6, 5, 7, 6, 5, 7, 6],
        ),
        (
            "boomerang",
            play(f(5), (1, 1), false, looped(Boomerang)),
            vec![5, 6, 7, 7, 6, 5, 5, 6],
        ),
        (
            "boomerang reverse",
            play(f(5), (1, 1), true, looped(Boomerang)),
            vec![7, 6, 5, 5, 6, 7, 7, 6],
        ),
        ("freeze", Timing::Freeze { at: f(4) }, vec![4; 8]),
    ];
    for (name, timing, expected) in cases {
        // The place on the timeline must not matter.
        for start in [0, 7] {
            let c = clip(1, 1, f(start), f(8), timing.clone());
            assert_eq!(shown(&c, fps30()), expected, "{name} at frame {start}");
        }
    }
}

#[test]
fn ntsc_third_speed_is_exact() {
    let rate = ntsc();
    let c = clip(
        1,
        1,
        frame(4, rate),
        frame(9, rate),
        play(t(10), (1, 3), false, None),
    );
    for n in 0..9 {
        let at = c.source_time_at(frame(4 + n, rate)).unwrap();
        assert_eq!(at.ticks(), 10 + n * 8_475_667_200 / 3);
    }
}

#[test]
fn a_whole_source_reversed_at_an_odd_speed_starts_on_its_last_frame() {
    // Neither edge lies on a whole source tick, but the span is whole: the first frame must not read past it.
    let rate = ntsc();
    let span = frame(5, rate);
    let c = clip(
        1,
        1,
        frame(3, rate),
        frame(85, rate),
        play(Time::ZERO, (1, 17), true, None),
    );
    assert_ne!(frame(3, rate).ticks() % 17, 0);
    assert_eq!(c.source_time_at(c.start), Some(t(span.ticks() - 1)));
    assert_eq!(shown(&c, rate).last(), Some(&0));
}

#[test]
fn half_open_range() {
    let timings = [
        play(t(100), (1, 3), false, None),
        play(t(0), (1, 3), true, None),
        play(t(0), (3, 1), true, repeat(t(4), RepeatMode::Boomerang)),
        Timing::Freeze { at: t(7) },
    ];
    for timing in timings {
        let c = clip(1, 1, t(50), t(20), timing);
        assert_eq!(c.source_time_at(t(49)), None);
        assert_eq!(c.source_time_at(t(70)), None);
        for at in 50..70 {
            assert!(c.source_time_at(t(at)).unwrap() >= Time::ZERO);
        }
    }
}

fn all_timings() -> Vec<Timing> {
    let mut all = vec![Timing::Freeze { at: t(77) }];
    for rate in [
        (1, 1),
        (2, 1),
        (1, 2),
        (1, 3),
        (7, 11),
        (13, 9),
        (30011, 29989),
    ] {
        for reverse in [false, true] {
            all.push(play(t(TPS), rate, reverse, None));
            for mode in [RepeatMode::Loop, RepeatMode::Boomerang] {
                all.push(play(t(TPS), rate, reverse, repeat(t(TPS / 7 + 1), mode)));
            }
        }
    }
    all
}

/// Cuts the clip at `at` the way the split command does.
fn cut(c: &Clip, at: Time) -> (Clip, Clip) {
    let (left_timing, right_timing) = c.split_timing(at).unwrap();
    let end = c.start.checked_add(c.duration).unwrap();
    let left = Clip {
        duration: at.checked_sub(c.start).unwrap(),
        timing: left_timing,
        ..c.clone()
    };
    let right = Clip {
        id: ClipId::from_u64(c.id.as_u64() + 100),
        start: at,
        duration: end.checked_sub(at).unwrap(),
        timing: right_timing,
        ..c.clone()
    };
    (left, right)
}

#[test]
fn split_keeps_every_output_frame() {
    let rate = ntsc();
    // The second start is off the frame grid, as an audio clip's may be.
    for start in [frame(3, rate), t(frame(3, rate).ticks() + 12345)] {
        for timing in all_timings() {
            let whole = clip(1, 1, start, frame(60, rate), timing);
            let (left, rest) = cut(&whole, frame(20, rate));
            let (middle, right) = cut(&rest, frame(41, rate));
            let before = sequence(vec![whole.clone()]);
            let after = sequence(vec![left, middle, right]);
            for n in 0..70 {
                let source = |s: &Sequence| -> Vec<Time> {
                    let items = s.active_at(frame(n, rate));
                    items.iter().map(|i| i.source_time).collect()
                };
                assert_eq!(source(&before), source(&after), "frame {n} of {whole:?}");
            }
        }
    }
}

#[test]
fn split_is_exact_at_every_tick() {
    for rate in [(1, 3), (7, 11), (13, 9), (5, 1)] {
        for reverse in [false, true] {
            for rep in [
                None,
                repeat(t(5), RepeatMode::Loop),
                repeat(t(5), RepeatMode::Boomerang),
            ] {
                let whole = clip(1, 1, t(17), t(60), play(t(3), rate, reverse, rep));
                for at in 18..77 {
                    let (left, right) = cut(&whole, t(at));
                    for n in 17..77 {
                        let part = if n < at { &left } else { &right };
                        assert_eq!(part.source_time_at(t(n)), whole.source_time_at(t(n)));
                    }
                }
            }
        }
    }
}

#[test]
fn split_only_strictly_inside() {
    let c = clip(1, 1, t(10), t(10), play(t(0), (1, 1), false, None));
    for at in [9, 10, 20, 21] {
        assert_eq!(c.split_timing(t(at)), None);
    }
    assert!(c.split_timing(t(11)).is_some() && c.split_timing(t(19)).is_some());
}

#[test]
fn runs_match_the_source_times() {
    for rate in [(1, 1), (1, 3), (7, 11), (13, 9), (40, 1)] {
        for reverse in [false, true] {
            for rep in [
                None,
                repeat(t(5), RepeatMode::Loop),
                repeat(t(5), RepeatMode::Boomerang),
            ] {
                let c = clip(1, 1, t(17), t(60), play(t(3), rate, reverse, rep));
                let mut at = c.start;
                while let Some(run) = c.source_run_at(at) {
                    assert!(run.timeline.start == at && run.timeline.end > at);
                    let mut previous = c.source_time_at(at).unwrap();
                    for n in run.timeline.start.ticks()..run.timeline.end.ticks() {
                        let source = c.source_time_at(t(n)).unwrap();
                        match run.motion {
                            Motion::Forward => assert!(source >= previous),
                            Motion::Backward => assert!(source <= previous),
                            Motion::Still => unreachable!(),
                        }
                        previous = source;
                    }
                    at = run.timeline.end;
                }
                assert_eq!(at, t(77));
            }
        }
    }
    let c = clip(
        1,
        1,
        t(0),
        t(20),
        play(t(3), (1, 1), false, repeat(t(8), RepeatMode::Boomerang)),
    );
    let run = c.source_run_at(t(10)).unwrap();
    assert_eq!(run.motion, Motion::Backward);
    assert_eq!(
        run.timeline,
        TimeRange {
            start: t(10),
            end: t(16)
        }
    );
    assert_eq!(
        run.source,
        TimeRange {
            start: t(3),
            end: t(9)
        }
    );
}

/// The largest extension that keeps the played span inside the source, found by trying every position.
#[test]
fn trim_limits_match_brute_force() {
    let length = 100;
    for rate in [(1, 1), (2, 1), (1, 3), (7, 11), (13, 9)] {
        for reverse in [false, true] {
            let c = clip(1, 1, t(500), t(30), play(t(20), rate, reverse, None));
            let limits = c.source_trim_limits(Some(t(length)));
            let fits = |start: i64, end: i64| {
                let range = TimeRange {
                    start: t(start),
                    end: t(end),
                };
                let timing = c.timing_for_range(range).unwrap();
                let Timing::Play { source_in, .. } = timing else {
                    unreachable!()
                };
                let floor = |x: i64| (x * rate.0).div_euclid(rate.1);
                source_in >= Time::ZERO && source_in.ticks() + floor(end) - floor(start) <= length
            };
            let start = (0..=500).find(|s| fits(*s, 530)).unwrap();
            let end = (530..2000).rev().find(|e| fits(500, *e)).unwrap();
            assert_eq!(limits.earliest_start, Some(t(start)), "{rate:?} {reverse}");
            assert_eq!(limits.latest_end, Some(t(end)), "{rate:?} {reverse}");
        }
    }
}

#[test]
fn stills_freezes_and_repeats_have_no_trim_limits() {
    let forward = play(t(0), (1, 1), false, None);
    let looped = play(t(0), (1, 1), false, repeat(t(5), RepeatMode::Loop));
    for (timing, length) in [
        (forward, None),
        (looped, Some(t(10))),
        (Timing::Freeze { at: t(3) }, Some(t(10))),
    ] {
        let limits = clip(1, 1, t(0), t(10), timing).source_trim_limits(length);
        assert_eq!((limits.earliest_start, limits.latest_end), (None, None));
    }
}

#[test]
fn trimming_keeps_the_picture_in_place() {
    for timing in all_timings() {
        let c = clip(1, 1, t(TPS), t(TPS), timing);
        // Longer on both sides, then shorter on both sides.
        for (start, end) in [(TPS / 2 + 1, 2 * TPS + 99), (TPS + 12345, 2 * TPS - 777)] {
            let range = TimeRange {
                start: t(start),
                end: t(end),
            };
            let trimmed = Clip {
                start: range.start,
                duration: range.duration().unwrap(),
                timing: c.timing_for_range(range).unwrap(),
                ..c.clone()
            };
            for at in (TPS + 12345..2 * TPS - 777).step_by(8_467_200 * 97) {
                assert_eq!(trimmed.source_time_at(t(at)), c.source_time_at(t(at)));
            }
        }
    }
}

#[test]
fn active_items_in_layer_order() {
    let normal = || play(t(5), (1, 1), false, None);
    let mut s = sequence(vec![
        audio(clip(1, 4, t(0), t(100), normal()), true),
        audio(clip(2, 3, t(0), t(100), normal()), false),
        clip(3, 2, t(50), t(50), normal()),
        clip(4, 1, t(0), t(100), normal()),
    ]);
    let ids = |s: &Sequence, at| -> Vec<u64> {
        s.active_at(t(at)).iter().map(|i| i.clip.as_u64()).collect()
    };
    assert_eq!(ids(&s, 60), [4, 3, 2, 1]);
    assert_eq!(ids(&s, 49), [4, 2, 1]);
    assert!(ids(&s, 100).is_empty());

    let items = s.active_at(t(60));
    assert_eq!(items[1].source_time, t(15));
    assert_eq!(items[1].media(), Some(MediaId::from_u64(9)));
    assert_eq!(
        items.iter().map(|i| i.is_muted()).collect::<Vec<_>>(),
        [false, false, false, true]
    );
    assert!(matches!(
        items[2].content,
        ClipContent::Audio { stream: 1, .. }
    ));

    s.video_tracks[1].enabled = false;
    s.audio_tracks[0].enabled = false;
    assert_eq!(ids(&s, 60), [4, 1]);
}

#[test]
fn boundaries() {
    let s = sequence(vec![
        clip(1, 1, t(10), t(20), Timing::Freeze { at: t(0) }),
        clip(2, 3, t(25), t(20), Timing::Freeze { at: t(0) }),
    ]);
    let mut at = t(-1);
    let mut all = Vec::new();
    while let Some(next) = s.next_boundary_after(at) {
        all.push(next.ticks());
        at = next;
    }
    assert_eq!(all, [10, 25, 30, 45]);
}

#[test]
fn fades() {
    let mut c = clip(1, 1, t(100), t(100), Timing::Freeze { at: t(0) });
    c.fades = Fades {
        fade_in: t(10),
        fade_out: t(20),
    };
    for (at, expected) in [
        (99, 0.0),
        (100, 0.0),
        (105, 0.5),
        (110, 1.0),
        (180, 1.0),
        (190, 0.5),
        (200, 0.0),
    ] {
        assert_eq!(c.fade_at(t(at)), expected, "at {at}");
    }
    assert_eq!(sequence(vec![c]).active_at(t(105))[0].fade, 0.5);
}

#[test]
fn broken_or_extreme_values_never_panic() {
    let speed = |num, den| Speed {
        rate: Rational::new_raw(num, den),
        reverse: true,
    };
    let empty = repeat(t(0), RepeatMode::Boomerang);
    let mut timings = vec![play(t(0), (1, 1), false, empty)];
    for (num, den) in [
        (0, 1),
        (-1, 2),
        (1, 0),
        (i64::MAX, 1),
        (1, i64::MAX),
        (i64::MIN, i64::MIN),
    ] {
        for rep in [
            None,
            repeat(Time::MAX, RepeatMode::Boomerang),
            repeat(t(1), RepeatMode::Loop),
        ] {
            for source_in in [Time::MIN, Time::ZERO, Time::MAX] {
                let (speed, repeat) = (speed(num, den), rep.clone());
                timings.push(Timing::Play {
                    source_in,
                    speed,
                    repeat,
                });
            }
        }
    }
    let ends = [Time::MIN, t(-1), Time::ZERO, t(1), Time::MAX];
    for timing in timings {
        for start in ends {
            for duration in ends {
                let c = clip(1, 1, start, duration, timing.clone());
                for at in ends {
                    let run = c.source_run_at(at);
                    assert_eq!(run.is_some(), c.source_time_at(at).is_some());
                    c.split_timing(at);
                    c.source_trim_limits(Some(at));
                    c.fade_at(at);
                }
                sequence(vec![c]).next_boundary_after(t(0));
            }
        }
    }
}

#[test]
fn repeat_offset_is_only_written_when_used() {
    let mut r = repeat(t(TPS), RepeatMode::Loop).unwrap();
    let plain = r#"{"length":"1","mode":"loop"}"#;
    assert_eq!(serde_json::to_string(&r).unwrap(), plain);
    assert_eq!(serde_json::from_str::<Repeat>(plain).unwrap(), r);
    r.offset = t(TPS / 2);
    let text = serde_json::to_string(&r).unwrap();
    assert_eq!(text, r#"{"length":"1","mode":"loop","offset":"0.5"}"#);
    assert_eq!(serde_json::from_str::<Repeat>(&text).unwrap(), r);
}
