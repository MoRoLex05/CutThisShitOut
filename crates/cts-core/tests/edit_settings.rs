//! ADR 0005 section 6 "Sequence settings", section 2 (frame grid) and section 7 rule 4, plus `AddMedia`.
//!
//! | ADR sentence | Tests |
//! |---|---|
//! | The first video sets canvas (portrait 1080x1920) and frame rate | `first_video_*` |
//! | Later videos don't change them | `second_video_*` |
//! | Video clip edges lie on the grid | `added_clips_*` |
//! | Changing the frame rate snaps all video edges, in one step | `changing_the_frame_rate_*`, `ntsc_*` |

mod edit_support;

use cts_core::edit::Command;
use cts_core::id::MediaId;
use cts_core::model::{Color, MediaKind, SequenceSettings};
use cts_core::test_support;
use cts_core::time::{FrameRate, Time};
use edit_support::*;

fn add(media: MediaId, at: Time) -> Command {
    Command::AddToTimeline { media, at }
}

/// Canvas and frame rate after adding `media` to the empty 640x480, 30 fps timeline.
fn first(media: MediaId) -> (u32, u32, FrameRate) {
    let mut editor = editor(vec![]);
    run(&mut editor, add(media, Time::ZERO));
    let settings = &sequence(&editor).settings;
    (settings.width, settings.height, settings.frame_rate)
}

#[test]
fn first_video_sets_the_canvas_upright_for_portrait_phone_video() {
    let (width, height, _) = first(PHONE);
    assert_eq!((width, height), (1080, 1920));
}

#[test]
fn first_video_average_rate_snaps_to_the_nearest_standard_rate() {
    assert_eq!(first(PHONE).2, rate());
}

#[test]
fn first_video_keeps_an_ntsc_rate() {
    let ntsc = FrameRate::from_fraction(30000, 1001).unwrap();
    assert_eq!(first(NTSC).2, ntsc);
}

#[test]
fn second_video_does_not_change_the_settings() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(SHORT, Time::ZERO));
    let settings = sequence(&editor).settings.clone();
    run(&mut editor, add(PHONE, f(60)));
    assert_eq!(sequence(&editor).settings, settings);
}

#[test]
fn added_clips_snap_to_the_frame_grid() {
    let mut editor = editor(vec![]);
    run(&mut editor, add(SHORT, Time::ZERO));
    let off_grid = Time::from_ticks(f(90).ticks() + 1000);
    run(&mut editor, add(SHORT, off_grid));
    assert_eq!(spans(&editor, V1), frames(&[(0, 60, 0), (90, 60, 0)]));
}

#[test]
fn added_clips_from_a_source_of_uneven_length_end_on_the_grid_within_the_source() {
    // 29.97 fps sequence, source of exactly 10 s = 299.7 frames.
    let mut editor = editor(vec![]);
    run(&mut editor, add(NTSC, Time::ZERO));
    let grid = sequence(&editor).settings.frame_rate;
    let duration = sequence(&editor).clips_on(V1)[0].duration;
    assert_eq!(duration.snap_to_frame(grid).unwrap(), duration);
    assert!(duration <= f(300));
    assert!(duration >= Time::from_frame(299, grid).unwrap());
}

fn settings(frame_rate: FrameRate) -> SequenceSettings {
    SequenceSettings {
        frame_rate,
        background: Color { r: 1, g: 2, b: 3 },
        ..test_support::settings(1080, 1080)
    }
}

fn set(settings: SequenceSettings) -> Command {
    Command::SetSequenceSettings { settings }
}

#[test]
fn changing_canvas_and_background_keeps_the_clips() {
    let mut editor = editor(pair(1, 31, 30, 0).into());
    let clips = sequence(&editor).clips.clone();
    run(&mut editor, set(settings(rate())));
    assert_eq!(sequence(&editor).settings, settings(rate()));
    assert_eq!(sequence(&editor).clips, clips);
}

#[test]
fn changing_the_frame_rate_snaps_video_edges_to_the_nearest_new_frame() {
    let fps24 = FrameRate::from_integer(24).unwrap();
    // Edges at 31, 62 and 93 frames of 30 fps are 24.8, 49.6 and 74.4 frames of 24 fps.
    let mut editor = editor(vec![vclip(1, 31, 31, 0), vclip(2, 62, 31, 40)]);
    run(&mut editor, set(settings(fps24)));
    let at = |n| Time::from_frame(n, fps24).unwrap();
    let edges: Vec<_> = sequence(&editor)
        .clips_on(V1)
        .iter()
        .map(|c| (c.start, c.start.checked_add(c.duration).unwrap()))
        .collect();
    assert_eq!(edges, [(at(25), at(50)), (at(50), at(74))]);
}

#[test]
fn changing_the_frame_rate_of_a_full_length_clip_never_reads_past_the_source() {
    // 10 s is 299.7 frames at 29.97: rounding the end up would break rule 4.
    let ntsc = FrameRate::from_fraction(30000, 1001).unwrap();
    let mut editor = editor(pair(1, 0, 300, 0).into());
    run(&mut editor, set(settings(ntsc)));
    let duration = get(&editor, 1).duration;
    assert_eq!(duration.snap_to_frame(ntsc).unwrap(), duration);
}

#[test]
fn ntsc_grid_is_used_for_splits() {
    let ntsc = FrameRate::from_fraction(30000, 1001).unwrap();
    let at = |n| Time::from_frame(n, ntsc).unwrap();
    let mut editor = editor(vec![]);
    run(&mut editor, add(NTSC, Time::ZERO));
    let clip = sequence(&editor).clips_on(V1)[0].id;
    let off_grid = Time::from_ticks(at(100).ticks() + 1000);
    run(&mut editor, Command::Split { clip, at: off_grid });
    assert_eq!(sequence(&editor).clips_on(V1)[1].start, at(100));
}

#[test]
fn a_zero_canvas_is_refused() {
    let mut editor = editor(vec![]);
    let mut bad = settings(rate());
    bad.width = 0;
    refused(&mut editor, set(bad));
}

#[test]
fn add_media_adds_the_file_and_touches_no_sequence() {
    let id = MediaId::from_u64(0x4001);
    let media = source(id, MediaKind::Image, None, None, false);
    let mut editor = editor(vec![]);
    let mut expected = editor.project().clone();
    expected.media.insert(id, media.clone());
    run(&mut editor, Command::AddMedia { media });
    assert_eq!(*editor.project(), expected);
}
