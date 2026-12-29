//! ADR 0005 section 6, the move and trim rows and "Snapping while dragging".
//!
//! | ADR row | Tests |
//! |---|---|
//! | Move: the link group moves, the old place is a gap | `move_*` |
//! | Move overwrites where it lands | `move_onto_*` |
//! | Trim In: start, duration and source_in together | `trim_in_*` |
//! | Trim Out: duration | `trim_out_*` |
//! | Trim limits: source start/end, one frame, neighbour; images have no end | `trim_stops_*`, `trim_a_still_*` |
//! | Link partners are trimmed by the same amount | `trim_in_*`, `trim_out_*` |
//! | Snapping (frame grid always, edges, playhead, 0, toggle) | `snap_*` |

mod edit_support;

use cts_core::edit::{Command, Edge};
use cts_core::editor::Editor;
use cts_core::model::{ClipContent, Look};
use cts_core::snap::{SnapTargets, snap};
use cts_core::time::{FrameRate, Time};
use edit_support::*;

fn moved(mut editor: Editor, clip: u64, to: i64) -> Editor {
    run(
        &mut editor,
        Command::Move {
            clip: cid(clip),
            start: f(to),
        },
    );
    editor
}

#[test]
fn move_takes_the_link_group_along_and_leaves_a_gap() {
    let mut clips = vec![vclip(9, 90, 30, 0)];
    clips.extend(pair(1, 0, 30, 0));
    let editor = moved(editor(clips), 1, 45);
    assert_eq!(spans(&editor, V1), frames(&[(45, 30, 0), (90, 30, 0)]));
    assert_eq!(spans(&editor, A1), frames(&[(45, 30, 0)]));
}

#[test]
fn move_via_the_audio_clip_moves_the_video() {
    let editor = moved(editor(pair(1, 0, 30, 0).into()), 2, 45);
    assert_eq!(spans(&editor, V1), frames(&[(45, 30, 0)]));
}

#[test]
fn move_before_zero_stops_at_zero_or_is_refused() {
    let mut editor = editor(pair(1, 30, 30, 0).into());
    let _ = editor.execute(Command::Move {
        clip: cid(1),
        start: f(-30),
    });
    editor.project().validate().unwrap();
}

#[test]
fn move_onto_another_pair_overwrites_it() {
    let mut clips = pair(1, 0, 30, 0).to_vec();
    clips.extend(pair(3, 60, 60, 0));
    let editor = moved(editor(clips), 1, 75);
    let expected = frames(&[(60, 15, 0), (75, 30, 0), (105, 15, 45)]);
    assert_eq!(spans(&editor, V1), expected);
    assert_eq!(spans(&editor, A1), expected);
}

#[test]
fn move_onto_its_own_old_place_only_shifts() {
    let editor = moved(editor(pair(1, 0, 60, 0).into()), 1, 30);
    assert_eq!(spans(&editor, V1), frames(&[(30, 60, 0)]));
    assert_eq!(spans(&editor, A1), frames(&[(30, 60, 0)]));
}

#[test]
fn move_lands_on_the_frame_grid() {
    let mut editor = editor(vec![vclip(1, 0, 30, 0)]);
    let start = Time::from_ticks(f(45).ticks() + 1000);
    run(
        &mut editor,
        Command::Move {
            clip: cid(1),
            start,
        },
    );
    assert_eq!(get(&editor, 1).start, f(45));
}

fn trimmed(mut editor: Editor, edge: Edge, to: i64) -> Editor {
    run(
        &mut editor,
        Command::Trim {
            clip: cid(1),
            edge,
            to: f(to),
        },
    );
    editor
}

#[test]
fn trim_in_changes_start_duration_and_source_together() {
    let editor = trimmed(editor(pair(1, 30, 90, 15).into()), Edge::In, 50);
    let expected = frames(&[(50, 70, 35)]);
    assert_eq!(spans(&editor, V1), expected);
    assert_eq!(spans(&editor, A1), expected);
}

#[test]
fn trim_in_keeps_the_picture_at_a_fixed_time() {
    let original = editor(vec![vclip(1, 30, 90, 15)]);
    let before = get(&original, 1).source_time_at(f(80));
    let editor = trimmed(original, Edge::In, 50);
    assert_eq!(get(&editor, 1).source_time_at(f(80)), before);
}

#[test]
fn trim_out_changes_only_the_duration() {
    let editor = trimmed(editor(pair(1, 30, 90, 15).into()), Edge::Out, 100);
    let expected = frames(&[(30, 70, 15)]);
    assert_eq!(spans(&editor, V1), expected);
    assert_eq!(spans(&editor, A1), expected);
}

#[test]
fn trim_stops_at_the_source_start() {
    let editor = trimmed(editor(pair(1, 60, 30, 15).into()), Edge::In, 0);
    assert_eq!(spans(&editor, V1), frames(&[(45, 45, 0)]));
}

#[test]
fn trim_stops_at_the_source_end() {
    let editor = trimmed(editor(pair(1, 0, 30, 0).into()), Edge::Out, 500);
    assert_eq!(spans(&editor, V1), frames(&[(0, 300, 0)]));
}

#[test]
fn trim_stops_at_one_frame_from_the_in_edge() {
    let editor = trimmed(editor(vec![vclip(1, 30, 30, 0)]), Edge::In, 200);
    assert_eq!(spans(&editor, V1), frames(&[(59, 1, 29)]));
}

#[test]
fn trim_stops_at_one_frame_from_the_out_edge() {
    let editor = trimmed(editor(vec![vclip(1, 30, 30, 0)]), Edge::Out, 0);
    assert_eq!(spans(&editor, V1), frames(&[(30, 1, 0)]));
}

#[test]
fn trim_stops_at_the_next_clip_without_overwriting_it() {
    let editor = trimmed(
        editor(vec![vclip(1, 0, 30, 0), vclip(2, 60, 30, 0)]),
        Edge::Out,
        80,
    );
    assert_eq!(spans(&editor, V1), frames(&[(0, 60, 0), (60, 30, 0)]));
}

#[test]
fn trim_stops_at_the_previous_clip() {
    let editor = trimmed(
        editor(vec![vclip(1, 60, 30, 100), vclip(2, 0, 30, 0)]),
        Edge::In,
        10,
    );
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0), (30, 60, 70)]));
}

#[test]
fn trim_stops_at_a_neighbour_of_the_link_partner() {
    let mut clips = pair(1, 0, 30, 0).to_vec();
    clips.push(aclip(9, 60, 30, 0));
    let editor = trimmed(editor(clips), Edge::Out, 90);
    assert_eq!(spans(&editor, V1), frames(&[(0, 60, 0)]));
    assert_eq!(spans(&editor, A1), frames(&[(0, 60, 0), (60, 30, 0)]));
}

#[test]
fn trim_a_still_image_past_any_source_end() {
    let mut clip = vclip(1, 0, 30, 0);
    clip.content = ClipContent::Visual {
        media: IMAGE,
        look: Look::default(),
    };
    let editor = trimmed(editor(vec![clip]), Edge::Out, 3000);
    assert_eq!(get(&editor, 1).duration, f(3000));
}

/// A clip on V1 at 30..60 and one on A1 at 100..130; the playhead is at 200.
fn targets(editor: &Editor) -> SnapTargets {
    SnapTargets::collect(sequence(editor), f(200), &[])
}

fn snapped(at: i64, edges_on: bool) -> Time {
    let editor = editor(vec![vclip(1, 30, 30, 0), aclip(2, 100, 30, 0)]);
    snap(f(at), &targets(&editor), f(3), edges_on).0
}

#[test]
fn snap_reaches_clip_edges_on_any_track_the_playhead_and_zero() {
    for (at, to) in [
        (32, 30),
        (58, 60),
        (98, 100),
        (132, 130),
        (202, 200),
        (2, 0),
    ] {
        assert_eq!(snapped(at, true), f(to), "from frame {at}");
    }
}

#[test]
fn snap_does_not_reach_beyond_the_tolerance() {
    assert_eq!(snapped(34, true), f(34));
}

#[test]
fn snap_toggle_off_ignores_edges() {
    assert_eq!(snapped(32, false), f(32));
}

#[test]
fn snap_ignores_excluded_clips() {
    let editor = editor(vec![vclip(1, 30, 30, 0)]);
    let targets = SnapTargets::collect(sequence(&editor), f(200), &[cid(1)]);
    assert_eq!(snap(f(32), &targets, f(3), true).0, f(32));
}

#[test]
fn snap_result_is_on_the_ntsc_grid() {
    let ntsc = FrameRate::from_fraction(30000, 1001).unwrap();
    let mut project = project(vec![]);
    project.sequences.get_mut(&SEQ).unwrap().settings.frame_rate = ntsc;
    let targets = SnapTargets::collect(&project.sequences[&SEQ], Time::ZERO, &[]);
    for edges_on in [true, false] {
        let (t, _) = snap(f(100), &targets, f(1), edges_on);
        assert_eq!(t.snap_to_frame(ntsc).unwrap(), t);
    }
}
