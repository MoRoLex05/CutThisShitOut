//! Validation rules (ADR 0005, section 7) and the sequence queries (plan task C4).

use std::collections::BTreeMap;

use cts_core::id::{ClipId, LinkId, MediaId, SequenceId, TrackId, TransitionId};
use cts_core::model::{
    Clip, ClipContent, Color, Fades, Fingerprint, MediaKind, MediaSource, Mix, Probe, Project,
    QuickHash, RelPath, Repeat, RepeatMode, Sequence, SequenceSettings, Speed, TextSpec, Timing,
    Track, Transition, TransitionKind, VideoInfo,
};
use cts_core::time::{FrameRate, Rational, Time, TimeRange};
use cts_core::validate::{MAX_CANVAS_SIDE, ValidationError as E};

const V1: u64 = 1;
const A1: u64 = 2;
const MEDIA: u64 = 1;
const SEQ: u64 = 1;

fn t(seconds: i64) -> Time {
    Time::from_seconds(seconds).unwrap()
}

fn ticks(n: i64) -> Time {
    Time::from_ticks(n)
}

fn cid(n: u64) -> ClipId {
    ClipId::from_u64(n)
}

fn tid(n: u64) -> TrackId {
    TrackId::from_u64(n)
}

fn mid(n: u64) -> MediaId {
    MediaId::from_u64(n)
}

fn play(source_in: Time, rate: Rational) -> Timing {
    Timing::Play {
        source_in,
        speed: Speed {
            rate,
            reverse: false,
        },
        repeat: None,
    }
}

fn clip(id: u64, track: u64, start: i64, duration: i64) -> Clip {
    let content = if track == A1 {
        ClipContent::Audio {
            media: mid(MEDIA),
            stream: 0,
            mix: Mix::default(),
        }
    } else {
        ClipContent::Visual {
            media: mid(MEDIA),
            look: Default::default(),
        }
    };
    Clip {
        id: cid(id),
        track: tid(track),
        start: t(start),
        duration: t(duration),
        link: None,
        content,
        timing: play(Time::ZERO, Rational::from_integer(1)),
        fades: Fades::default(),
        effects: Vec::new(),
    }
}

/// A valid project: one 10 s video and an empty sequence with V1 and A1, plus the given clips.
fn project(clips: Vec<Clip>) -> Project {
    let mut p = Project::new("t");
    p.media.insert(
        mid(MEDIA),
        MediaSource {
            id: mid(MEDIA),
            name: "a.mp4".into(),
            path: RelPath::new("media/a.mp4"),
            imported_from: None,
            fingerprint: Fingerprint {
                size: 1,
                quick_hash: QuickHash::from_bytes([0; 32]),
            },
            kind: MediaKind::Video,
            probe: Probe {
                duration: Some(t(10)),
                video: Some(VideoInfo {
                    width: 1920,
                    height: 1080,
                    rotation: 270,
                    mirrored: false,
                    time_base: Rational::new(1, 90000),
                    nominal_rate: None,
                    variable_rate: false,
                    pixel_format: None,
                    bit_depth: None,
                    hdr: false,
                }),
                audio: Vec::new(),
            },
        },
    );
    let id = SequenceId::from_u64(SEQ);
    p.sequences.insert(
        id,
        Sequence {
            id,
            name: "Main".into(),
            settings: SequenceSettings {
                width: 1080,
                height: 1920,
                frame_rate: FrameRate::from_integer(30).unwrap(),
                sample_rate: 48000,
                background: Color::default(),
            },
            video_tracks: vec![Track::new(tid(V1))],
            audio_tracks: vec![Track::new(tid(A1))],
            clips: clips.into_iter().map(|c| (c.id, c)).collect(),
            transitions: BTreeMap::new(),
        },
    );
    p
}

fn seq(p: &mut Project) -> &mut Sequence {
    p.sequences.values_mut().next().unwrap()
}

fn errors(p: &Project) -> Vec<E> {
    p.validate().err().unwrap_or_default()
}

fn one(clip: Clip) -> Vec<E> {
    errors(&project(vec![clip]))
}

fn transition(left: u64, right: u64, duration: Time) -> Transition {
    Transition {
        id: TransitionId::from_u64(1),
        track: tid(V1),
        left: cid(left),
        right: cid(right),
        kind: TransitionKind::CrossFade,
        duration,
    }
}

fn with_transition(clips: Vec<Clip>, tr: Transition) -> Vec<E> {
    let mut p = project(clips);
    seq(&mut p).transitions.insert(tr.id, tr);
    errors(&p)
}

#[test]
fn a_good_project_passes() {
    let link = Some(LinkId::from_u64(1));
    let mut a = clip(1, V1, 0, 4);
    let mut b = clip(2, A1, 0, 4);
    (a.link, b.link) = (link, link);
    let mut p = project(vec![a, b, clip(3, V1, 4, 6)]);
    seq(&mut p)
        .transitions
        .insert(TransitionId::from_u64(1), transition(1, 3, t(4)));
    assert_eq!(p.validate(), Ok(()));
}

#[test]
fn rule1_overlap() {
    let p = project(vec![clip(1, V1, 0, 5), clip(2, V1, 4, 2)]);
    let overlap = |first, second| E::Overlap {
        track: tid(V1),
        first: cid(first),
        second: cid(second),
    };
    assert_eq!(errors(&p), [overlap(1, 2)]);
    // A long clip is compared with every clip under it, not only the next one.
    let p = project(vec![
        clip(1, V1, 0, 9),
        clip(2, V1, 1, 1),
        clip(3, V1, 5, 1),
    ]);
    assert_eq!(errors(&p), [overlap(1, 2), overlap(1, 3)]);
}

#[test]
fn rule2_negative_start_and_empty_duration() {
    assert_eq!(
        one(clip(1, V1, -1, 2)),
        [E::NegativeStart {
            clip: cid(1),
            track: tid(V1),
            start: t(-1)
        }]
    );
    for duration in [0, -1] {
        assert_eq!(
            one(clip(1, V1, 0, duration)),
            [E::EmptyClip {
                clip: cid(1),
                track: tid(V1),
                duration: t(duration)
            }]
        );
    }
}

#[test]
fn rule3_unknown_track_and_wrong_kind() {
    assert_eq!(
        one(clip(1, 9, 0, 1)),
        [E::UnknownTrack {
            clip: cid(1),
            track: tid(9)
        }]
    );
    let mut c = clip(1, V1, 0, 1);
    c.track = tid(A1);
    let wrong = E::WrongTrackKind {
        clip: cid(1),
        track: tid(A1),
    };
    assert_eq!(one(c.clone()), std::slice::from_ref(&wrong));
    c.content = ClipContent::Text {
        text: TextSpec {
            content: "hi".into(),
        },
        look: Default::default(),
    };
    assert_eq!(one(c), [wrong]);
    let mut c = clip(1, A1, 0, 1);
    c.track = tid(V1);
    assert!(matches!(one(c)[..], [E::WrongTrackKind { .. }]));
}

#[test]
fn rule4_unknown_media() {
    let mut p = project(vec![clip(1, V1, 0, 1)]);
    p.media.clear();
    assert_eq!(
        errors(&p),
        [E::UnknownMedia {
            clip: cid(1),
            track: tid(V1),
            media: mid(MEDIA)
        }]
    );
}

#[test]
fn rule4_source_length() {
    let past = [E::PastSourceEnd {
        clip: cid(1),
        track: tid(V1),
        media: mid(MEDIA),
        length: t(10),
    }];
    let with = |duration: Time, timing: Timing| {
        let mut c = clip(1, V1, 0, 1);
        c.duration = duration;
        c.timing = timing;
        one(c)
    };
    let normal = Rational::from_integer(1);
    // One tick of surplus is rounding, two are not.
    assert!(with(ticks(t(10).ticks() + 1), play(Time::ZERO, normal)).is_empty());
    assert_eq!(
        with(ticks(t(10).ticks() + 2), play(Time::ZERO, normal)),
        past
    );
    assert_eq!(with(t(10), play(t(1), normal)), past);
    // Speed: 5 s at 2x is exactly the source; 1/3x shows only a third.
    assert!(with(t(5), play(Time::ZERO, Rational::from_integer(2))).is_empty());
    assert_eq!(
        with(t(6), play(Time::ZERO, Rational::from_integer(2))),
        past
    );
    assert!(with(t(30), play(Time::ZERO, Rational::new(1, 3))).is_empty());
    assert_eq!(with(t(31), play(Time::ZERO, Rational::new(1, 3))), past);
    // Exactness: a third of (30 s + 3 ticks) is 10 s + 1 tick; one more tick is over.
    let base = t(30).ticks();
    assert!(with(ticks(base + 3), play(Time::ZERO, Rational::new(1, 3))).is_empty());
    assert_eq!(
        with(ticks(base + 4), play(Time::ZERO, Rational::new(1, 3))),
        past
    );
    // Freeze.
    assert!(with(t(99), Timing::Freeze { at: t(10) }).is_empty());
    assert_eq!(with(t(1), Timing::Freeze { at: t(11) }), past);
}

#[test]
fn rule4_repeat_still_and_image_sequence() {
    let mut c = clip(1, V1, 0, 100);
    c.timing = Timing::Play {
        source_in: t(1),
        speed: Speed::default(),
        repeat: Some(Repeat {
            length: t(2),
            mode: RepeatMode::Loop,
            offset: Time::ZERO,
        }),
    };
    assert!(one(c.clone()).is_empty());
    let Timing::Play { repeat, .. } = &mut c.timing else {
        unreachable!()
    };
    repeat.as_mut().unwrap().length = Time::ZERO;
    assert!(matches!(one(c)[..], [E::EmptyRepeat { .. }]));

    let mut p = project(vec![clip(1, V1, 0, 100)]);
    let media = p.media.get_mut(&mid(MEDIA)).unwrap();
    media.kind = MediaKind::Image;
    media.probe.duration = None;
    assert_eq!(p.validate(), Ok(()));

    // 48 photos at 24 per second are 2 s.
    let media = p.media.get_mut(&mid(MEDIA)).unwrap();
    media.kind = MediaKind::ImageSequence {
        frame_rate: FrameRate::from_integer(24).unwrap(),
        count: 48,
    };
    assert!(matches!(errors(&p)[..], [E::PastSourceEnd { .. }]));
}

#[test]
fn source_times_speeds_and_extreme_values() {
    let mut c = clip(1, V1, 0, 1);
    c.timing = play(ticks(-1), Rational::from_integer(1));
    assert!(matches!(one(c.clone())[..], [E::NegativeSourceTime { .. }]));
    c.timing = Timing::Freeze { at: ticks(-1) };
    assert!(matches!(one(c.clone())[..], [E::NegativeSourceTime { .. }]));

    for rate in [
        Rational::new_raw(1, 0),
        Rational::new_raw(0, 0),
        Rational::from_integer(0),
        Rational::from_integer(-1),
    ] {
        c.timing = play(Time::ZERO, rate);
        assert!(matches!(one(c.clone())[..], [E::BadSpeed { .. }]));
    }

    // Nothing panics, whatever the numbers are.
    for value in [Time::MIN, Time::MAX] {
        for rate in [
            Rational::new_raw(i64::MAX, 1),
            Rational::new_raw(1, i64::MAX),
            Rational::new_raw(i64::MIN, i64::MIN),
        ] {
            let mut a = clip(1, V1, 0, 1);
            (a.start, a.duration) = (value, value);
            a.timing = play(value, rate);
            let b = clip(2, V1, 0, 1);
            let mut p = project(vec![a, b]);
            seq(&mut p)
                .transitions
                .insert(TransitionId::from_u64(1), transition(1, 2, value));
            p.media.get_mut(&mid(MEDIA)).unwrap().probe.duration = Some(value);
            assert!(p.validate().is_err());
            seq(&mut p).gaps(tid(V1));
        }
    }
    let mut c = clip(1, V1, 0, 1);
    c.start = Time::MAX;
    assert_eq!(
        one(c),
        [E::EndOutOfRange {
            clip: cid(1),
            track: tid(V1)
        }]
    );
}

#[test]
fn rule5_links() {
    let link = LinkId::from_u64(7);
    let mut a = clip(1, V1, 0, 1);
    a.link = Some(link);
    assert_eq!(
        one(a.clone()),
        [E::LonelyLink {
            link,
            clip: cid(1),
            track: tid(V1)
        }]
    );
    let mut b = clip(2, V1, 1, 1);
    b.link = Some(link);
    assert_eq!(
        errors(&project(vec![a, b])),
        [E::LinkOnOneTrack {
            link,
            track: tid(V1),
            first: cid(1),
            second: cid(2)
        }]
    );
}

#[test]
fn rule6_transitions() {
    let pair = || vec![clip(1, V1, 0, 2), clip(2, V1, 2, 3)];
    assert!(with_transition(pair(), transition(1, 2, t(2))).is_empty());
    for bad in [t(0), ticks(t(2).ticks() + 1)] {
        assert_eq!(
            with_transition(pair(), transition(1, 2, bad)),
            [E::TransitionLength {
                transition: TransitionId::from_u64(1),
                track: tid(V1),
                clip: cid(1)
            }]
        );
    }
    assert!(matches!(
        with_transition(pair(), transition(1, 9, t(1)))[..],
        [E::TransitionUnknownClip { .. }]
    ));
    let gap = vec![clip(1, V1, 0, 2), clip(2, V1, 3, 2)];
    assert!(matches!(
        with_transition(gap, transition(1, 2, t(1)))[..],
        [E::TransitionNotTouching { .. }]
    ));
    let other_track = vec![clip(1, V1, 0, 2), clip(2, A1, 2, 2)];
    assert!(matches!(
        with_transition(other_track, transition(1, 2, t(1)))[..],
        [E::TransitionWrongTrack { .. }]
    ));
}

#[test]
fn off_grid_edges_are_accepted() {
    let mut c = clip(1, V1, 0, 1);
    c.start = ticks(1);
    assert!(one(c).is_empty());
}

#[test]
fn settings_rotation_and_map_keys() {
    let mut p = project(Vec::new());
    seq(&mut p).settings.width = 0;
    assert!(matches!(errors(&p)[..], [E::ZeroCanvas { .. }]));
    let mut p = project(Vec::new());
    seq(&mut p).settings.height = 0;
    assert!(matches!(errors(&p)[..], [E::ZeroCanvas { .. }]));
    let mut p = project(Vec::new());
    seq(&mut p).settings.width = MAX_CANVAS_SIDE;
    assert!(errors(&p).is_empty());
    seq(&mut p).settings.width = MAX_CANVAS_SIDE + 1;
    assert!(matches!(errors(&p)[..], [E::HugeCanvas { .. }]));
    let mut p = project(Vec::new());
    seq(&mut p).settings.sample_rate = 0;
    assert!(matches!(errors(&p)[..], [E::ZeroSampleRate { .. }]));

    let mut p = project(Vec::new());
    let video = p.media.get_mut(&mid(MEDIA)).unwrap().probe.video.as_mut();
    video.unwrap().rotation = 45;
    assert_eq!(
        errors(&p),
        [E::BadRotation {
            media: mid(MEDIA),
            rotation: 45
        }]
    );

    let is_key_error = |p: &Project, kind: &str| matches!(&errors(p)[..], [E::KeyMismatch { what, .. }] if *what == kind);
    let mut p = project(Vec::new());
    p.media.get_mut(&mid(MEDIA)).unwrap().id = mid(5);
    assert!(is_key_error(&p, "media"));
    let mut p = project(Vec::new());
    seq(&mut p).id = SequenceId::from_u64(5);
    assert!(is_key_error(&p, "sequence"));
    let mut p = project(vec![clip(1, V1, 0, 1)]);
    seq(&mut p).clips.get_mut(&cid(1)).unwrap().id = cid(5);
    assert!(is_key_error(&p, "clip"));
    let mut p = project(vec![clip(1, V1, 0, 1), clip(2, V1, 1, 1)]);
    let mut tr = transition(1, 2, t(1));
    tr.id = TransitionId::from_u64(5);
    seq(&mut p)
        .transitions
        .insert(TransitionId::from_u64(1), tr);
    assert!(is_key_error(&p, "transition"));
}

#[test]
fn messages_name_the_ids() {
    let p = project(vec![clip(1, V1, 0, 5), clip(2, V1, 4, 2)]);
    assert_eq!(
        errors(&p)[0].to_string(),
        "clips 0000000000000001 and 0000000000000002 overlap on track 0000000000000001"
    );
}

fn range(start: i64, end: i64) -> TimeRange {
    TimeRange::new(t(start), t(end)).unwrap()
}

#[test]
fn queries() {
    // V1: gap, [2,4), [4,5), gap, [7,8), gap up to the end of A1 at 10. Ids are not in time order.
    let mut p = project(vec![
        clip(3, V1, 2, 2),
        clip(1, V1, 7, 1),
        clip(2, V1, 4, 1),
        clip(4, A1, 0, 10),
    ]);
    let s = seq(&mut p);
    let ids = |clips: Vec<&Clip>| clips.iter().map(|c| c.id).collect::<Vec<_>>();

    assert_eq!(ids(s.clips_on(tid(V1))), [cid(3), cid(2), cid(1)]);
    assert_eq!(s.gaps(tid(V1)), [range(0, 2), range(5, 7), range(8, 10)]);
    assert!(s.gaps(tid(A1)).is_empty());
    assert!(s.gaps(tid(9)).is_empty());

    assert_eq!(ids(s.clips_in(tid(V1), range(3, 7))), [cid(3), cid(2)]);
    assert!(s.clips_in(tid(V1), range(5, 7)).is_empty());
    assert!(s.clips_in(tid(V1), range(3, 3)).is_empty());

    assert_eq!(s.clip_at(tid(V1), t(4)).map(|c| c.id), Some(cid(2)));
    assert!(s.clip_at(tid(V1), t(5)).is_none());

    let link = LinkId::from_u64(1);
    assert!(s.link_group(link).is_empty());
    for id in [4, 1] {
        s.clips.get_mut(&cid(id)).unwrap().link = Some(link);
    }
    assert_eq!(s.link_group(link), [cid(1), cid(4)]);

    s.clips.clear();
    assert!(s.gaps(tid(V1)).is_empty());
}

#[test]
fn duplicate_tracks_and_negative_fades() {
    let mut p = project(vec![]);
    let s = seq(&mut p);
    s.audio_tracks.push(Track::new(tid(V1)));
    let sequence = s.id;
    assert_eq!(
        errors(&p),
        [E::DuplicateTrack {
            sequence,
            track: tid(V1)
        }]
    );

    let mut c = clip(1, V1, 0, 2);
    c.fades.fade_out = ticks(-1);
    assert_eq!(
        one(c),
        [E::NegativeFade {
            clip: cid(1),
            track: tid(V1)
        }]
    );
}
