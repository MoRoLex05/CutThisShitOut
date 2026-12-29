//! ADR 0005 section 6, the gap table (delete, delete gap, close all gaps, split), and section 2 for split
//! points. Computed gaps themselves are covered by `validate.rs`.
//!
//! | ADR row | Tests |
//! |---|---|
//! | Delete clip: nothing moves | `delete_*` |
//! | Delete gap (`CloseGap`) | `close_gap_*` |
//! | Close all gaps on track (`CloseAllGaps`) | `close_all_*` |
//! | Split (and "a split never changes what you see") | `split_*` |

mod edit_support;

use cts_core::edit::Command;
use cts_core::id::TrackId;
use cts_core::model::{Clip, Speed, Timing, Track};
use cts_core::time::{Rational, Time};
use edit_support::*;

#[test]
fn delete_leaves_a_gap_and_moves_nothing() {
    let mut editor = editor(vec![
        vclip(1, 0, 30, 0),
        vclip(2, 30, 30, 30),
        vclip(3, 60, 30, 60),
    ]);
    run(
        &mut editor,
        Command::Delete {
            clips: vec![cid(2)],
        },
    );
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0), (60, 30, 60)]));
}

#[test]
fn delete_removes_several_clips_in_one_step() {
    let mut editor = editor(vec![vclip(1, 0, 30, 0), vclip(2, 30, 30, 30)]);
    run(
        &mut editor,
        Command::Delete {
            clips: vec![cid(1), cid(2)],
        },
    );
    assert!(editor.undo().unwrap());
    assert_eq!(sequence(&editor).clips.len(), 2);
}

fn close(track: TrackId, at: i64) -> Command {
    Command::CloseGap { track, at: f(at) }
}

#[test]
fn close_gap_shifts_every_later_clip_by_the_gap_length() {
    let mut editor = editor(vec![
        vclip(1, 0, 30, 0),
        vclip(2, 60, 30, 0),
        vclip(3, 120, 30, 0),
    ]);
    let outcome = run(&mut editor, close(V1, 40));
    assert_eq!(
        spans(&editor, V1),
        frames(&[(0, 30, 0), (30, 30, 0), (90, 30, 0)])
    );
    assert_eq!(outcome.notice, None);
}

#[test]
fn close_gap_closes_the_gap_before_the_first_clip() {
    let mut editor = editor(vec![vclip(1, 45, 30, 0)]);
    run(&mut editor, close(V1, 0));
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0)]));
}

#[test]
fn close_gap_shifts_link_partners_with_their_clips() {
    let mut editor = editor(pair(1, 45, 30, 0).into());
    run(&mut editor, close(V1, 0));
    assert_eq!(spans(&editor, A1), frames(&[(0, 30, 0)]));
}

#[test]
fn close_gap_on_the_audio_track_shifts_the_video_partner() {
    let mut editor = editor(pair(1, 45, 30, 0).into());
    run(&mut editor, close(A1, 0));
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0)]));
}

#[test]
fn close_gap_leaves_unlinked_clips_on_other_tracks_alone() {
    let mut editor = editor(vec![vclip(1, 45, 30, 0), aclip(2, 90, 30, 0)]);
    run(&mut editor, close(V1, 0));
    assert_eq!(spans(&editor, A1), frames(&[(90, 30, 0)]));
}

/// V1 has a gap 30..90 before a linked pair; on A1 an unrelated clip ends at 54, so the pair can only move
/// 36 frames (1.2 s) instead of 60.
fn partly_blocked() -> Vec<Clip> {
    let mut clips = vec![vclip(1, 0, 30, 0), aclip(9, 30, 24, 0)];
    clips.extend(pair(3, 90, 30, 0));
    clips.push(vclip(5, 150, 30, 0));
    clips
}

#[test]
fn close_gap_shortens_the_gap_as_far_as_a_partner_allows() {
    let mut editor = editor(partly_blocked());
    run(&mut editor, close(V1, 40));
    // The clip after the pair moves by the same reduced amount.
    assert_eq!(
        spans(&editor, V1),
        frames(&[(0, 30, 0), (54, 30, 0), (114, 30, 0)])
    );
    assert_eq!(spans(&editor, A1), frames(&[(30, 24, 0), (54, 30, 0)]));
}

#[test]
fn close_gap_says_which_track_shortened_the_gap() {
    let mut editor = editor(partly_blocked());
    let notice = run(&mut editor, close(V1, 40)).notice.expect("a notice");
    assert!(notice.text.contains("A1"), "{}", notice.text);
}

fn fully_blocked() -> Vec<Clip> {
    // The A1 clip ends exactly where the pair starts.
    let mut clips = vec![aclip(9, 0, 60, 0)];
    clips.extend(pair(3, 60, 30, 0));
    clips
}

#[test]
fn close_gap_changes_nothing_when_nothing_fits() {
    let mut editor = editor(fully_blocked());
    let before = editor.project().clone();
    run(&mut editor, close(V1, 0));
    assert_eq!(*editor.project(), before);
    assert!(!editor.can_undo());
}

#[test]
fn close_gap_says_why_nothing_fits() {
    let mut editor = editor(fully_blocked());
    let notice = run(&mut editor, close(V1, 0)).notice.expect("a notice");
    assert!(notice.text.contains("A1"), "{}", notice.text);
}

#[test]
fn close_gap_where_there_is_a_clip_changes_nothing() {
    let mut editor = editor(vec![vclip(1, 30, 30, 0)]);
    unchanged(&mut editor, close(V1, 40));
}

#[test]
fn close_gap_after_the_last_clip_changes_nothing() {
    let mut editor = editor(vec![vclip(1, 0, 30, 0), aclip(2, 0, 90, 0)]);
    unchanged(&mut editor, close(V1, 60));
}

#[test]
fn close_gap_on_a_missing_track_is_refused() {
    let mut editor = editor(vec![vclip(1, 30, 30, 0)]);
    refused(&mut editor, close(TrackId::from_u64(0xdead), 0));
}

fn close_all(track: TrackId) -> Command {
    Command::CloseAllGaps { track }
}

#[test]
fn close_all_gaps_packs_the_track_and_its_partners() {
    let mut clips = vec![vclip(1, 30, 30, 0)];
    clips.extend(pair(3, 90, 30, 0));
    clips.push(vclip(5, 150, 30, 0));
    let mut editor = editor(clips);
    let outcome = run(&mut editor, close_all(V1));
    assert_eq!(
        spans(&editor, V1),
        frames(&[(0, 30, 0), (30, 30, 0), (60, 30, 0)])
    );
    assert_eq!(spans(&editor, A1), frames(&[(30, 30, 0)]));
    assert_eq!(outcome.notice, None);
}

#[test]
fn close_all_gaps_is_one_undo_step() {
    let mut editor = editor(vec![vclip(1, 30, 30, 0), vclip(2, 90, 30, 0)]);
    run(&mut editor, close_all(V1));
    assert!(editor.undo().unwrap());
    assert!(!editor.can_undo());
}

/// The second gap on V1 can only be shortened: the pair's audio is stopped by the A1 clip at 40..50.
fn one_of_two_blocked() -> Vec<Clip> {
    let mut clips = vec![vclip(1, 30, 30, 0), aclip(9, 40, 10, 0)];
    clips.extend(pair(3, 90, 30, 0));
    clips
}

#[test]
fn close_all_gaps_shortens_only_the_blocked_gap() {
    let mut editor = editor(one_of_two_blocked());
    run(&mut editor, close_all(V1));
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0), (50, 30, 0)]));
    assert_eq!(spans(&editor, A1), frames(&[(40, 10, 0), (50, 30, 0)]));
}

#[test]
fn close_all_gaps_reports_the_shortened_gap() {
    let mut editor = editor(one_of_two_blocked());
    let notice = run(&mut editor, close_all(V1)).notice.expect("a notice");
    assert!(notice.text.contains("A1"), "{}", notice.text);
}

#[test]
fn close_all_gaps_on_a_packed_track_makes_no_undo_step() {
    let mut editor = editor(vec![vclip(1, 0, 30, 0), vclip(2, 30, 30, 0)]);
    run(&mut editor, close_all(V1));
    assert!(!editor.can_undo());
}

const A2: TrackId = TrackId::from_u64(0x1003);

/// Twelve clips on V1 with a gap before all but the first, every other one with linked audio on A1. Two clips
/// on A1 are in the way of later pairs. A2 is locked; it holds the audio of the first clip, which never moves.
fn many_gaps() -> cts_core::editor::Editor {
    let mut clips = Vec::new();
    for i in 0..12 {
        let (id, start) = (10 * (i as u64 + 1), 60 * i);
        if i == 0 {
            let [video, mut audio] = pair(id, start, 30, 0);
            audio.track = A2;
            clips.extend([video, audio]);
        } else if i % 2 == 0 {
            clips.extend(pair(id, start, 30, 0));
        } else {
            clips.push(vclip(id, start, 30, 0));
        }
    }
    clips.push(aclip(1, 190, 20, 0));
    clips.push(aclip(2, 430, 20, 0));
    let mut unrelated = aclip(3, 300, 20, 0);
    unrelated.track = A2;
    clips.push(unrelated);

    let mut project = project(clips);
    let sequence = project.sequences.get_mut(&SEQ).unwrap();
    let mut locked = Track::new(A2);
    locked.locked = true;
    sequence.audio_tracks.push(locked);
    project.validate().expect("the fixture must be valid");
    cts_core::editor::Editor::new(project, Box::new(cts_core::id::SequentialIds::new()))
}

#[test]
fn close_all_gaps_gives_what_closing_them_one_by_one_gives() {
    let mut at_once = many_gaps();
    let notice = run(&mut at_once, close_all(V1)).notice.expect("a notice");
    assert!(notice.text.contains("A1"), "{}", notice.text);

    let mut one_by_one = many_gaps();
    let order: Vec<_> = sequence(&one_by_one)
        .clips_on(V1)
        .iter()
        .map(|c| c.id)
        .collect();
    let mut end = Time::ZERO;
    let mut closed = 0;
    for id in order {
        if sequence(&one_by_one).clips[&id].start > end {
            run(&mut one_by_one, Command::CloseGap { track: V1, at: end });
            closed += 1;
        }
        let clip = &sequence(&one_by_one).clips[&id];
        end = clip.start.checked_add(clip.duration).unwrap();
    }
    assert_eq!(closed, 11);
    assert_eq!(at_once.project(), one_by_one.project());
}

#[test]
fn close_all_gaps_is_refused_when_a_partner_that_has_to_move_is_locked() {
    let mut clips = vec![vclip(1, 30, 30, 0)];
    let [video, mut audio] = pair(3, 90, 30, 0);
    audio.track = A2;
    clips.extend([video, audio]);
    let mut project = project(clips);
    let sequence = project.sequences.get_mut(&SEQ).unwrap();
    let mut locked = Track::new(A2);
    locked.locked = true;
    sequence.audio_tracks.push(locked);
    let mut editor =
        cts_core::editor::Editor::new(project, Box::new(cts_core::id::SequentialIds::new()));
    refused(&mut editor, close_all(V1));
}

fn split(clip: u64, at: Time) -> Command {
    Command::Split {
        clip: cid(clip),
        at,
    }
}

#[test]
fn split_makes_two_touching_clips_with_matching_source_times() {
    let mut editor = editor(vec![vclip(1, 30, 90, 15)]);
    run(&mut editor, split(1, f(60)));
    assert_eq!(spans(&editor, V1), frames(&[(30, 30, 15), (60, 60, 45)]));
}

#[test]
fn split_keeps_the_left_id_and_gives_the_right_part_a_new_one() {
    let mut editor = editor(vec![vclip(1, 0, 90, 0)]);
    run(&mut editor, split(1, f(30)));
    let ids: Vec<_> = sequence(&editor)
        .clips_on(V1)
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids[0], cid(1));
    assert_ne!(ids[1], cid(1));
}

#[test]
fn split_off_the_frame_grid_lands_on_the_nearest_frame() {
    let mut editor = editor(vec![vclip(1, 0, 90, 0)]);
    let almost_31 = Time::from_ticks(f(31).ticks() - 1000);
    run(&mut editor, split(1, almost_31));
    assert_eq!(spans(&editor, V1), frames(&[(0, 31, 0), (31, 59, 31)]));
}

#[test]
fn split_after_the_first_frame_works() {
    let mut editor = editor(vec![vclip(1, 0, 90, 0)]);
    run(&mut editor, split(1, f(1)));
    assert_eq!(spans(&editor, V1), frames(&[(0, 1, 0), (1, 89, 1)]));
}

#[test]
fn split_before_the_last_frame_works() {
    let mut editor = editor(vec![vclip(1, 0, 90, 0)]);
    run(&mut editor, split(1, f(89)));
    assert_eq!(spans(&editor, V1), frames(&[(0, 89, 0), (89, 1, 89)]));
}

#[test]
fn split_at_or_outside_the_clip_edges_changes_nothing() {
    for at in [0, 30, 120, 150] {
        let mut editor = editor(vec![vclip(1, 30, 90, 0)]);
        unchanged(&mut editor, split(1, f(at)));
    }
}

/// What the V1 track shows in the middle of each of the first 60 frames.
fn picture(editor: &cts_core::editor::Editor) -> Vec<Option<Time>> {
    (0..60)
        .map(|n| {
            let t = Time::from_ticks(f(n).ticks() + 1000);
            sequence(editor)
                .clip_at(V1, t)
                .and_then(|c| c.source_time_at(t))
        })
        .collect()
}

#[test]
fn split_never_changes_what_is_shown_at_any_speed() {
    for (num, den, reverse) in [(1, 1, false), (2, 1, false), (1, 3, false), (1, 1, true)] {
        let mut clip = vclip(1, 0, 60, 0);
        clip.timing = Timing::Play {
            source_in: f(7),
            speed: Speed {
                rate: Rational::new(num, den),
                reverse,
            },
            repeat: None,
        };
        let mut editor = editor(vec![clip]);
        let before = picture(&editor);
        run(&mut editor, split(1, f(23)));
        assert_eq!(picture(&editor), before, "{num}/{den} reverse={reverse}");
    }
}
