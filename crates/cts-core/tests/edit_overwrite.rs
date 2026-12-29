//! ADR 0005 section 6, "Overwrite", through `AddToTimeline` (moves are in `edit_move_trim.rs`).
//!
//! | ADR sentence | Tests |
//! |---|---|
//! | A partly covered clip is shortened | `a_covered_head_*`, `a_covered_tail_*` |
//! | A clip covered in the middle is split, the middle removed | `a_middle_cut_*` |
//! | A fully covered clip is deleted | `a_fully_covered_*` |
//! | Nothing outside the covered range moves | `clips_outside_*` |
//! | Linked partners lose the same range (video-only GIF cuts audio) | `a_gif_*`, `an_audio_file_*` |
//! | Right-hand pieces of a middle cut get a new shared link | `a_middle_cut_gives_*` |
//! | Detach first to keep the audio | `a_gif_leaves_detached_audio_*` |
//! | Overwrite plus placement is one undo step | `overwrite_is_one_undo_step` |

mod edit_support;

use cts_core::edit::Command;
use cts_core::editor::Editor;
use cts_core::id::MediaId;
use cts_core::model::Clip;
use edit_support::*;

fn drop_at(clips: Vec<Clip>, media: MediaId, at: i64) -> Editor {
    let mut editor = editor(clips);
    run(&mut editor, Command::AddToTimeline { media, at: f(at) });
    editor
}

#[test]
fn a_covered_head_is_shortened_and_its_source_advances() {
    // SHORT covers 30..90 of a clip at 60..150.
    let editor = drop_at(pair(1, 60, 90, 0).into(), SHORT, 30);
    let expected = frames(&[(30, 60, 0), (90, 60, 30)]);
    assert_eq!(spans(&editor, V1), expected);
    assert_eq!(spans(&editor, A1), expected);
}

#[test]
fn a_covered_tail_is_shortened() {
    let editor = drop_at(pair(1, 0, 90, 0).into(), SHORT, 60);
    let expected = frames(&[(0, 60, 0), (60, 60, 0)]);
    assert_eq!(spans(&editor, V1), expected);
    assert_eq!(spans(&editor, A1), expected);
}

fn middle_cut() -> Editor {
    drop_at(pair(1, 0, 300, 0).into(), SHORT, 90)
}

#[test]
fn a_middle_cut_splits_the_clip_and_removes_the_middle() {
    let editor = middle_cut();
    let expected = frames(&[(0, 90, 0), (90, 60, 0), (150, 150, 150)]);
    assert_eq!(spans(&editor, V1), expected);
    assert_eq!(spans(&editor, A1), expected);
}

#[test]
fn a_middle_cut_gives_the_right_pieces_a_new_shared_link() {
    let editor = middle_cut();
    let (video, audio) = (links(&editor, V1), links(&editor, A1));
    assert_eq!(video, audio);
    assert!(video.iter().all(Option::is_some));
    assert!(video[2] != video[0] && video[2] != video[1] && video[0] != video[1]);
}

#[test]
fn a_fully_covered_clip_is_deleted() {
    let editor = drop_at(pair(1, 15, 30, 0).into(), SHORT, 0);
    assert_eq!(sequence(&editor).clips.len(), 2);
    assert_eq!(spans(&editor, V1), frames(&[(0, 60, 0)]));
    assert_eq!(spans(&editor, A1), frames(&[(0, 60, 0)]));
}

#[test]
fn clips_outside_the_covered_range_do_not_move() {
    // One ends exactly where the drop starts, one starts exactly where it ends, one is far away.
    let editor = drop_at(
        vec![
            vclip(1, 0, 30, 0),
            vclip(2, 90, 30, 0),
            vclip(3, 200, 30, 0),
        ],
        SHORT,
        30,
    );
    assert_eq!(
        spans(&editor, V1),
        frames(&[(0, 30, 0), (30, 60, 0), (90, 30, 0), (200, 30, 0)])
    );
}

#[test]
fn a_gif_cuts_the_linked_audio_under_it() {
    let editor = drop_at(pair(1, 0, 90, 0).into(), GIF, 30);
    assert_eq!(spans(&editor, A1), frames(&[(0, 30, 0), (60, 30, 60)]));
}

#[test]
fn a_gif_leaves_detached_audio_alone() {
    let editor = drop_at(vec![vclip(1, 0, 90, 0), aclip(2, 0, 90, 0)], GIF, 30);
    assert_eq!(spans(&editor, A1), frames(&[(0, 90, 0)]));
}

#[test]
fn an_audio_file_cuts_the_linked_video_above_it() {
    let editor = drop_at(pair(1, 0, 150, 0).into(), SOUND, 30);
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0), (90, 60, 90)]));
}

#[test]
fn overwrite_is_one_undo_step() {
    let mut editor = middle_cut();
    assert!(editor.undo().unwrap());
    assert!(!editor.can_undo());
    assert_eq!(*editor.project(), project(pair(1, 0, 300, 0).into()));
}
