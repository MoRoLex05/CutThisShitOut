//! Seeded random moves and trims over odd speeds, reverse, loops, freezes, stills, NTSC and inexact frame rates
//! and linked clips of slightly different length. A move or trim must never be refused, whatever position is
//! asked for, and must touch nothing but what ADR 0005 section 6 says.

mod edit_support;

use cts_core::edit::{Command, Edge, EditError};
use cts_core::editor::Editor;
use cts_core::id::{MediaId, SequentialIds, TrackId};
use cts_core::model::{
    Clip, ClipContent, Look, MediaKind, Mix, Project, Repeat, RepeatMode, Sequence, Speed, Timing,
};
use cts_core::snap::{SnapTargets, snap_move};
use cts_core::time::{FrameRate, Rational, Time};
use edit_support::*;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

const RATES: [(i64, i64); 7] = [
    (30, 1),
    (25, 1),
    (24000, 1001),
    (30000, 1001),
    (60000, 1001),
    // Frames are not a whole number of ticks.
    (2997, 125),
    (1000, 37),
];
const SPEEDS: [(i64, i64); 9] = [
    (1, 1),
    (1, 1),
    (2, 1),
    (1, 2),
    (13, 11),
    (7, 11),
    (1, 3),
    (1009, 1000),
    (37, 1),
];

fn ticks(n: i64) -> Time {
    Time::from_ticks(n)
}

fn end(clip: &Clip) -> Time {
    clip.start.checked_add(clip.duration).unwrap()
}

fn is_picture(clip: &Clip) -> bool {
    !matches!(clip.content, ClipContent::Audio { .. })
}

fn seq(project: &Project) -> &Sequence {
    &project.sequences[&SEQ]
}

/// A row of clips, each with a file of its own that is often used right up to one end or both.
fn random_project(rng: &mut StdRng) -> Project {
    let (n, d) = RATES[rng.random_range(0..RATES.len())];
    let rate = FrameRate::from_fraction(n, d).unwrap();
    let frame = |n: i64| Time::from_frame(n, rate).unwrap();
    let one = frame(1).ticks();
    let mut project = project(vec![]);
    project.sequences.get_mut(&SEQ).unwrap().settings.frame_rate = rate;
    let mut cursor = 0;
    for slot in 0..rng.random_range(3..8u64) {
        // Room for sound that is a little longer than its picture.
        cursor += if rng.random_bool(0.5) {
            1
        } else {
            rng.random_range(2..30)
        };
        let tight = rng.random_bool(0.4) && slot > 0;
        if tight {
            cursor -= 1;
        }
        let len = if rng.random_bool(0.2) {
            1
        } else {
            rng.random_range(2..60)
        };
        let (start, stop) = (frame(cursor), frame(cursor + len));
        cursor += len;
        let duration = stop.checked_sub(start).unwrap();

        let kind = rng.random_range(0..6);
        let (picture, sound) = (kind != 0, kind <= 3);
        let (n, d) = SPEEDS[rng.random_range(0..SPEEDS.len())];
        let speed = Speed {
            rate: Rational::new(n, d),
            reverse: rng.random_bool(0.3),
        };
        let sound_length = match rng.random_range(0..3) {
            0 if len > 1 => ticks(duration.ticks() - rng.random_range(1..one)),
            // The next clip may start right behind the picture.
            1 if picture && sound && rng.random_bool(0.5) => {
                cursor += 1;
                ticks(duration.ticks() + rng.random_range(1..one))
            }
            _ => duration,
        };
        let longest = duration.max(sound_length).ticks();
        let span = -ticks(-longest)
            .mul_rational_floor(speed.rate)
            .unwrap()
            .ticks();
        let spare = |rng: &mut StdRng| {
            if rng.random_bool(0.4) {
                0
            } else {
                rng.random_range(0..40 * one)
            }
        };
        let source_in = spare(rng);
        // Validation accepts one tick too many.
        let length = (source_in + span + spare(rng) - i64::from(rng.random_bool(0.3))).max(1);
        let media = MediaId::from_u64(0x9000 + slot);
        let still = kind == 5 && rng.random_bool(0.5);
        let media_kind = if still {
            MediaKind::Image
        } else {
            MediaKind::Video
        };
        let duration_known = (!still).then_some(ticks(length));
        let info = project.media[&VIDEO].probe.video.clone();
        project
            .media
            .insert(media, source(media, media_kind, duration_known, info, true));

        let timing = match rng.random_range(0..8) {
            0 => Timing::Freeze {
                at: ticks(source_in),
            },
            1 => Timing::Play {
                source_in: ticks(source_in),
                speed,
                repeat: Some(Repeat {
                    length: ticks(rng.random_range(1..20 * one)),
                    mode: [RepeatMode::Loop, RepeatMode::Boomerang][rng.random_range(0..2)],
                    offset: Time::ZERO,
                }),
            },
            _ => Timing::Play {
                source_in: ticks(source_in),
                speed,
                repeat: None,
            },
        };
        let link = (picture && sound).then(|| lid(slot + 1));
        let clips = &mut project.sequences.get_mut(&SEQ).unwrap().clips;
        let mut put = |id: u64, base: Clip, duration: Time, content: ClipContent| {
            let clip = Clip {
                start,
                duration,
                link,
                content,
                timing: timing.clone(),
                ..base
            };
            clips.insert(cid(id), clip);
        };
        if picture {
            let look = Look::default();
            let id = slot * 2 + 1;
            put(
                id,
                vclip(id, 0, 1, 0),
                duration,
                ClipContent::Visual { media, look },
            );
        }
        if sound {
            let id = slot * 2 + 2;
            let content = ClipContent::Audio {
                media,
                stream: 0,
                mix: Mix::default(),
            };
            put(id, aclip(id, 0, 1, 0), sound_length, content);
        }
    }
    project
}

/// Close to an edge, anywhere, or far out of range.
fn random_time(rng: &mut StdRng, sequence: &Sequence) -> Time {
    let clips: Vec<&Clip> = sequence.clips.values().collect();
    let clip = clips[rng.random_range(0..clips.len())];
    let second = Time::TICKS_PER_SECOND;
    match rng.random_range(0..10) {
        0 => Time::MIN,
        1 => ticks(-rng.random_range(1..second)),
        2 | 3 => clip.start,
        4 | 5 => end(clip),
        6 | 7 => ticks(
            clip.start
                .ticks()
                .saturating_add(rng.random_range(-second..second)),
        ),
        _ => ticks(rng.random_range(0..12 * second)),
    }
}

fn group(sequence: &Sequence, clip: &Clip) -> Vec<Clip> {
    sequence
        .clips
        .values()
        .filter(|c| c.id == clip.id || (clip.link.is_some() && c.link == clip.link))
        .cloned()
        .collect()
}

/// Which source moment of which file `track` shows at `t`.
fn shown(project: &Project, track: TrackId, t: Time) -> Option<(MediaId, i64)> {
    let clip = seq(project).clip_at(track, t)?;
    let media = match clip.content {
        ClipContent::Visual { media, .. } | ClipContent::Audio { media, .. } => media,
        ClipContent::Text { .. } => unreachable!(),
    };
    // Stills show the same whatever the time.
    if project.media[&media].kind == MediaKind::Image {
        return Some((media, 0));
    }
    Some((media, clip.source_time_at(t).unwrap().ticks()))
}

/// Equal up to the ticks that rounding time × speed can cost.
fn same(a: Option<(MediaId, i64)>, b: Option<(MediaId, i64)>) -> bool {
    match (a, b) {
        (Some((m, s)), Some((n, t))) => m == n && s.abs_diff(t) <= 2,
        (a, b) => a == b,
    }
}

fn check_grid(project: &Project, context: &str) {
    let rate = seq(project).settings.frame_rate;
    for clip in seq(project).clips.values().filter(|c| is_picture(c)) {
        for edge in [clip.start, end(clip)] {
            let off = edge
                .snap_to_frame(rate)
                .unwrap()
                .ticks()
                .abs_diff(edge.ticks());
            // A clip of one frame, moved to a frame that is a tick longer than its whole source, stays a tick
            // short. Only possible where frames are not a whole number of ticks.
            let allowed = u64::from(!rate.has_exact_frame_times());
            assert!(off <= allowed, "{context}: {off} ticks off the grid");
        }
    }
}

fn check_trim(before: &Project, after: &Project, id: u64, edge: Edge, to: Time, context: &str) {
    let old_group = group(seq(before), &seq(before).clips[&cid(id)]);
    let mut shifts = Vec::new();
    for old in seq(before).clips.values() {
        let new = &seq(after).clips[&old.id];
        if !old_group.iter().any(|c| c.id == old.id) {
            assert_eq!(new, old, "{context}: another clip changed");
            continue;
        }
        let (moved, fixed) = match edge {
            Edge::In => ((old.start, new.start), (end(old), end(new))),
            Edge::Out => ((end(old), end(new)), (old.start, new.start)),
        };
        assert_eq!(fixed.0, fixed.1, "{context}: the other edge moved");
        shifts.push(moved.1.checked_sub(moved.0).unwrap());
        let from = old.start.max(new.start);
        let last = ticks(end(old).min(end(new)).ticks() - 1);
        for t in [from, last] {
            let (a, b) = (shown(before, old.track, t), shown(after, old.track, t));
            assert!(same(a, b), "{context}: the picture moved, {a:?} {b:?}");
        }
    }
    assert!(
        shifts.windows(2).all(|s| s[0] == s[1]),
        "{context}: {shifts:?}"
    );
    let asked = match edge {
        Edge::In => seq(before).clips[&cid(id)].start,
        Edge::Out => end(&seq(before).clips[&cid(id)]),
    };
    let one = Time::from_frame(1, seq(before).settings.frame_rate).unwrap();
    let asked = i128::from(to.ticks()) - i128::from(asked.ticks());
    let got = i128::from(shifts[0].ticks());
    // Never further than asked, apart from the grid, and never the other way.
    let slack = i128::from(one.ticks());
    assert!(
        got >= asked.min(0) - slack && got <= asked.max(0) + slack,
        "{context}: asked {asked}, got {got}"
    );
    let exact = old_group.iter().all(|c| match &c.timing {
        Timing::Play { speed, .. } => speed.rate.is_integer(),
        Timing::Freeze { .. } => true,
    });
    // Stopped short: one frame more must break a rule.
    if exact && (asked - got).abs() > slack {
        let mut further = after.clone();
        let step = if asked > 0 {
            one
        } else {
            one.checked_neg().unwrap()
        };
        let mut refused = false;
        for old in &old_group {
            // Validation lets a clip read one tick too far. A trim does not aim for that tick.
            if let ClipContent::Visual { media, .. } | ClipContent::Audio { media, .. } =
                old.content
                && let Some(length) = &mut further.media.get_mut(&media).unwrap().probe.duration
            {
                *length = before.media[&media].probe.duration.unwrap();
                *length = ticks(length.ticks() - 1);
            }
            let clips = &mut further.sequences.get_mut(&SEQ).unwrap().clips;
            let clip = clips.get_mut(&old.id).unwrap();
            let mut range =
                cts_core::time::TimeRange::from_start_duration(clip.start, clip.duration).unwrap();
            match edge {
                Edge::In => range.start = range.start.checked_add(step).unwrap(),
                Edge::Out => match range.end.checked_add(step) {
                    Ok(end) => range.end = end,
                    // A still that already ends at the largest representable time.
                    Err(_) => return,
                },
            }
            // Before 0, or shorter than one frame.
            if range.start < Time::ZERO
                || range.start >= range.end
                || range.duration().unwrap().ticks() + 1 < one.ticks()
            {
                refused = true;
                break;
            }
            clip.timing = clip.timing_for_range(range).unwrap();
            clip.start = range.start;
            clip.duration = range.duration().unwrap();
        }
        assert!(
            refused || further.validate().is_err(),
            "{context}: could have gone further, asked {asked}, got {got}"
        );
    }
}

fn check_move(before: &Project, after: &Project, id: u64, context: &str, rng: &mut StdRng) {
    let rate = seq(before).settings.frame_rate;
    let old_group = group(seq(before), &seq(before).clips[&cid(id)]);
    let mut touched = Vec::new();
    let mut shifts = Vec::new();
    for old in &old_group {
        let new = &seq(after).clips[&old.id];
        assert_eq!((new.link, new.track), (old.link, old.track), "{context}");
        let change = new.duration.ticks() - old.duration.ticks();
        // Where frames are not a whole number of ticks, the length can change by a tick. If the source has
        // not even that tick left, the clip ends one frame earlier.
        let inexact = !rate.has_exact_frame_times();
        let one = Time::from_frame(1, rate).unwrap().ticks();
        assert!(
            change == 0 || inexact && (change.abs() <= 1 || (change + one).abs() <= 2),
            "{context}: the length changed by {change}"
        );
        shifts.push(new.start.checked_sub(old.start).unwrap());
        touched.push((old.start, end(old)));
        let whole_end = Time::from_frame(end(new).frame_floor(rate) + 1, rate).unwrap_or(Time::MAX);
        let whole_start = Time::from_frame(new.start.frame_floor(rate), rate).unwrap();
        touched.push((whole_start, whole_end));
    }
    assert!(
        shifts.windows(2).all(|s| s[0] == s[1]),
        "{context}: {shifts:?}"
    );
    for _ in 0..30 {
        let t = ticks(rng.random_range(0..15 * Time::TICKS_PER_SECOND));
        if touched.iter().any(|(from, to)| (*from..*to).contains(&t)) {
            continue;
        }
        for track in [V1, A1] {
            let (a, b) = (shown(before, track, t), shown(after, track, t));
            assert!(
                same(a, b),
                "{context}: {track} changed at {t:?}: {a:?} {b:?}"
            );
        }
    }
}

#[test]
fn random_moves_and_trims_always_succeed_and_stay_valid() {
    let (mut moves, mut trims) = (0, 0);
    for seed in 0..200 {
        let mut rng = StdRng::seed_from_u64(seed);
        let project = random_project(&mut rng);
        project
            .validate()
            .unwrap_or_else(|e| panic!("fixture {seed}: {e:?}"));
        let mut editor = Editor::new(project, Box::new(SequentialIds::starting_at(0x10_0000)));
        for step in 0..12 {
            let before = editor.project().clone();
            let sequence = seq(&before);
            if sequence.clips.is_empty() {
                break;
            }
            let ids: Vec<u64> = sequence.clips.keys().map(|id| id.as_u64()).collect();
            let id = ids[rng.random_range(0..ids.len())];
            let clip = cid(id);
            let to = random_time(&mut rng, sequence);
            match rng.random_range(0..10) {
                0 => {
                    // Not C10's, but it makes new pieces. Outside the clip it is refused.
                    let result = editor.execute(Command::Split { clip, at: to });
                    let invalid = matches!(result, Err(EditError::Invalid(_)));
                    assert!(!invalid, "seed {seed}, step {step}: {result:?}");
                }
                1..5 => {
                    let playhead = random_time(&mut rng, sequence);
                    let targets = SnapTargets::for_drag(sequence, playhead, clip);
                    let tolerance = ticks(rng.random_range(0..Time::TICKS_PER_SECOND));
                    let on = rng.random_bool(0.5);
                    let snapped = snap_move(sequence, clip, to, &targets, tolerance, on);
                    // Without snapping, the raw position must do as well.
                    let start = if on { snapped.unwrap().0 } else { to };
                    let context = format!("seed {seed}, step {step}: move {id} to {start:?}");
                    run(&mut editor, Command::Move { clip, start });
                    let landed = get(&editor, id).start;
                    assert_eq!(
                        landed,
                        snapped.unwrap().0,
                        "{context}: not where it snapped"
                    );
                    check_move(&before, editor.project(), id, &context, &mut rng);
                    moves += 1;
                }
                _ => {
                    let edge = [Edge::In, Edge::Out][rng.random_range(0..2)];
                    // A still would really get that long, and cutting it later can overflow its source times.
                    let still = before.sequences[&SEQ].clips[&clip].content.clone();
                    let still = matches!(still, ClipContent::Visual { media, .. }
                        if before.media[&media].kind == MediaKind::Image);
                    let to = if rng.random_bool(0.1) && !still {
                        Time::MAX
                    } else {
                        to
                    };
                    let context = format!("seed {seed}, step {step}: trim {id} {edge:?} to {to:?}");
                    run(&mut editor, Command::Trim { clip, edge, to });
                    check_trim(&before, editor.project(), id, edge, to, &context);
                    trims += 1;
                }
            }
            check_grid(editor.project(), &format!("seed {seed}, step {step}"));
        }
    }
    assert!(moves > 700 && trims > 700, "{moves} moves, {trims} trims");
}

#[test]
fn a_still_can_be_trimmed_to_the_end_of_time() {
    for (rate, reverse) in [(1, false), (37, true)] {
        let mut clip = vclip(1, 30, 30, 5);
        clip.content = ClipContent::Visual {
            media: IMAGE,
            look: Look::default(),
        };
        clip.timing = Timing::Play {
            source_in: f(5),
            speed: Speed {
                rate: Rational::from_integer(rate),
                reverse,
            },
            repeat: None,
        };
        let mut editor = editor(vec![clip]);
        let trim = Command::Trim {
            clip: cid(1),
            edge: Edge::Out,
            to: Time::MAX,
        };
        run(&mut editor, trim);
        assert!(get(&editor, 1).duration > f(1_000_000_000));
    }
}
