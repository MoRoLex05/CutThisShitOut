//! ADR 0005 section 5, linked clips.
//!
//! | ADR bullet | Tests |
//! |---|---|
//! | A video with audio gives two linked clips; a file without audio gives one, no link | `adding_*` |
//! | Every command treats the link group as one unit | `splitting_*`, `deleting_the_video_*`, `muting_through_*` (move and trim: `edit_move_trim.rs`) |
//! | Detach audio | `detach_*` |
//! | Delete just the audio; a group of one loses its link | `deleting_the_audio_*` |
//! | Mute sets `Mix::muted`, the link stays | `muting_*`, `unmuting_*` |
//! | A split gives the right-hand parts a new shared link | `splitting_*` |

mod edit_support;

use cts_core::edit::Command;
use cts_core::id::MediaId;
use cts_core::model::ClipContent;
use cts_core::time::Time;
use edit_support::*;

fn add(media: MediaId) -> Command {
    Command::AddToTimeline {
        media,
        at: Time::ZERO,
    }
}

#[test]
fn adding_a_video_with_audio_gives_two_clips_with_the_same_times() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(SHORT));
    assert_eq!(spans(&editor, V1), frames(&[(0, 60, 0)]));
    assert_eq!(spans(&editor, A1), frames(&[(0, 60, 0)]));
}

#[test]
fn adding_a_video_with_audio_links_the_two_clips() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(SHORT));
    let video = links(&editor, V1);
    assert!(video[0].is_some());
    assert_eq!(video, links(&editor, A1));
}

#[test]
fn adding_a_video_with_audio_puts_visual_on_v1_and_audio_on_a1() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(SHORT));
    let sequence = sequence(&editor);
    assert!(matches!(
        sequence.clips_on(V1)[0].content,
        ClipContent::Visual { media: SHORT, .. }
    ));
    assert!(matches!(
        sequence.clips_on(A1)[0].content,
        ClipContent::Audio { media: SHORT, .. }
    ));
}

#[test]
fn adding_a_gif_gives_one_unlinked_video_clip() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(GIF));
    assert_eq!(links(&editor, V1), [None]);
    assert!(spans(&editor, A1).is_empty());
}

#[test]
fn adding_an_image_gives_one_unlinked_video_clip() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(IMAGE));
    assert_eq!(links(&editor, V1), [None]);
    assert!(spans(&editor, A1).is_empty());
}

#[test]
fn adding_a_video_without_audio_stream_gives_one_unlinked_clip() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(SILENT));
    assert_eq!(links(&editor, V1), [None]);
    assert!(spans(&editor, A1).is_empty());
}

#[test]
fn adding_an_audio_file_gives_only_an_audio_clip() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(SOUND));
    assert!(spans(&editor, V1).is_empty());
    assert_eq!(spans(&editor, A1), frames(&[(0, 60, 0)]));
    assert_eq!(links(&editor, A1), [None]);
}

#[test]
fn adding_unknown_media_is_refused() {
    let mut editor = editor(vec![]);
    refused(&mut editor, add(MediaId::from_u64(0xdead)));
}

#[test]
fn adding_a_zero_length_video_changes_nothing() {
    let mut editor = editor(vec![]);
    unchanged(&mut editor, add(ZERO));
}

fn split_pair() -> cts_core::editor::Editor {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::Split {
            clip: cid(1),
            at: f(30),
        },
    );
    editor
}

#[test]
fn splitting_a_linked_video_also_splits_its_audio() {
    let editor = split_pair();
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0), (30, 60, 30)]));
    assert_eq!(spans(&editor, A1), spans(&editor, V1));
}

#[test]
fn splitting_a_linked_group_keeps_each_half_linked() {
    let editor = split_pair();
    assert_eq!(links(&editor, V1), links(&editor, A1));
}

#[test]
fn splitting_a_linked_group_gives_the_right_half_a_new_link() {
    let editor = split_pair();
    let video = links(&editor, V1);
    assert!(video[0].is_some() && video[1].is_some());
    assert_ne!(video[0], video[1]);
}

#[test]
fn splitting_via_the_audio_clip_splits_the_video_too() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::Split {
            clip: cid(2),
            at: f(30),
        },
    );
    assert_eq!(spans(&editor, V1), frames(&[(0, 30, 0), (30, 60, 30)]));
}

#[test]
fn deleting_the_video_removes_its_linked_audio() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::Delete {
            clips: vec![cid(1)],
        },
    );
    assert!(sequence(&editor).clips.is_empty());
}

#[test]
fn deleting_both_halves_of_a_link_at_once_works() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::Delete {
            clips: vec![cid(1), cid(2)],
        },
    );
    assert!(sequence(&editor).clips.is_empty());
}

// ADR 0005 section 5 "Delete just the audio". Section 6 says "Delete clip removes the clip (and its link
// partners)"; the more specific section 5 bullet is taken to win for the audio part.
#[test]
fn deleting_the_audio_part_keeps_the_video() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::Delete {
            clips: vec![cid(2)],
        },
    );
    assert_eq!(spans(&editor, V1), frames(&[(0, 90, 0)]));
    assert!(spans(&editor, A1).is_empty());
}

#[test]
fn deleting_the_audio_part_clears_the_lonely_link() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::Delete {
            clips: vec![cid(2)],
        },
    );
    assert_eq!(links(&editor, V1), [None]);
}

#[test]
fn detach_audio_removes_the_link_and_changes_nothing_else() {
    let mut editor = editor(pair(1, 30, 90, 15).into());
    let mut expected = editor.project().clone();
    for clip in expected.sequences.get_mut(&SEQ).unwrap().clips.values_mut() {
        clip.link = None;
    }
    run(&mut editor, Command::DetachAudio { clip: cid(1) });
    assert_eq!(*editor.project(), expected);
}

#[test]
fn detach_works_from_the_audio_clip() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(&mut editor, Command::DetachAudio { clip: cid(2) });
    assert_eq!(links(&editor, V1), [None]);
    assert_eq!(links(&editor, A1), [None]);
}

#[test]
fn detach_on_an_unlinked_clip_changes_nothing() {
    let mut editor = editor(vec![vclip(1, 0, 90, 0)]);
    unchanged(&mut editor, Command::DetachAudio { clip: cid(1) });
}

#[test]
fn detached_audio_stays_when_the_video_is_deleted() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(&mut editor, Command::DetachAudio { clip: cid(1) });
    run(
        &mut editor,
        Command::Delete {
            clips: vec![cid(1)],
        },
    );
    assert_eq!(spans(&editor, A1), frames(&[(0, 90, 0)]));
}

#[test]
fn detached_audio_is_not_split_with_the_video() {
    let mut editor = editor(vec![vclip(1, 0, 90, 0), aclip(2, 0, 90, 0)]);
    run(
        &mut editor,
        Command::Split {
            clip: cid(1),
            at: f(30),
        },
    );
    assert_eq!(spans(&editor, A1), frames(&[(0, 90, 0)]));
}

#[test]
fn muting_an_audio_clip_sets_muted_and_keeps_the_link() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::SetMuted {
            clip: cid(2),
            muted: true,
        },
    );
    assert!(muted(get(&editor, 2)));
    assert_eq!(get(&editor, 2).link, Some(lid(101)));
}

#[test]
fn muting_through_the_video_mutes_the_linked_audio() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::SetMuted {
            clip: cid(1),
            muted: true,
        },
    );
    assert!(muted(get(&editor, 2)));
}

#[test]
fn unmuting_restores_the_sound() {
    let mut editor = editor(pair(1, 0, 90, 0).into());
    run(
        &mut editor,
        Command::SetMuted {
            clip: cid(2),
            muted: true,
        },
    );
    run(
        &mut editor,
        Command::SetMuted {
            clip: cid(2),
            muted: false,
        },
    );
    assert!(!muted(get(&editor, 2)));
}

#[test]
fn muting_a_clip_without_any_audio_changes_nothing() {
    let mut editor = editor(vec![vclip(1, 0, 90, 0)]);
    unchanged(
        &mut editor,
        Command::SetMuted {
            clip: cid(1),
            muted: true,
        },
    );
}

#[test]
fn commands_on_a_missing_clip_are_refused() {
    let missing = cid(0xdead);
    for command in [
        Command::Split {
            clip: missing,
            at: f(1),
        },
        Command::Delete {
            clips: vec![missing],
        },
        Command::DetachAudio { clip: missing },
        Command::SetMuted {
            clip: missing,
            muted: true,
        },
    ] {
        let mut editor = editor(pair(1, 0, 90, 0).into());
        refused(&mut editor, command);
    }
}
