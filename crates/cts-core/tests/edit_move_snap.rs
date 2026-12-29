//! `Command::Move` must put a clip exactly where `snap_move` said it would land, also where the timeline ends
//! between two frames for a sound.

mod edit_support;

use cts_core::edit::{Command, Edge};
use cts_core::editor::Editor;
use cts_core::id::{SequentialIds, TrackId};
use cts_core::model::{Clip, Repeat, RepeatMode, Timing, Track};
use cts_core::snap::{SnapTargets, snap_move};
use cts_core::time::Time;
use edit_support::*;

/// A second audio track.
const A2: TrackId = TrackId::from_u64(0x1003);

fn plus(t: Time, ticks: i64) -> Time {
    Time::from_ticks(t.ticks() + ticks)
}

/// Drags clip `id` to `wanted`, drops it at the place the drag showed, and returns that place.
fn drag_and_drop(editor: &mut Editor, id: u64, wanted: Time, edges_on: bool) -> Time {
    let sequence = &editor.project().sequences[&SEQ];
    let targets = SnapTargets::for_drag(sequence, f(1000), cid(id));
    let (start, _) = snap_move(sequence, cid(id), wanted, &targets, f(3), edges_on).unwrap();
    let clip = cid(id);
    run(editor, Command::Move { clip, start });
    assert_eq!(get(editor, id).start, start, "asked for {wanted:?}");
    start
}

/// A looped sound so long that there is room for only a little more than `room` behind it.
fn endless_sound(room: Time) -> Clip {
    let mut clip = aclip(1, 0, 30, 0);
    clip.duration = Time::MAX.checked_sub(room).unwrap();
    if let Timing::Play { repeat, .. } = &mut clip.timing {
        *repeat = Some(Repeat {
            length: f(30),
            mode: RepeatMode::Loop,
            offset: Time::ZERO,
        });
    }
    clip
}

#[test]
fn a_sound_pushed_against_the_end_of_time_lands_where_the_drag_showed_it() {
    let half = f(1).ticks() / 2;
    // The last possible start is just before, or just after, the middle between two frames.
    for room in [plus(f(100), half - 1000), plus(f(100), half + 1000)] {
        for edges_on in [false, true] {
            let mut editor = editor(vec![endless_sound(room)]);
            let start = drag_and_drop(&mut editor, 1, f(500), edges_on);
            assert_eq!(start, room);
        }
    }
}

#[test]
fn linked_sounds_pushed_against_zero_land_where_the_drag_showed_them() {
    let one = f(1).ticks();
    // The second sound starts between two frames, 20 frames and a bit after the first.
    for offset in [one / 4, one * 3 / 4] {
        for edges_on in [false, true] {
            let mut second = aclip(2, 30, 10, 0);
            second.start = plus(second.start, offset);
            second.track = A2;
            let mut clips = [aclip(1, 10, 10, 0), second];
            for clip in &mut clips {
                clip.link = Some(lid(1));
            }
            let mut project = project(vec![]);
            let sequence = project.sequences.get_mut(&SEQ).unwrap();
            sequence.audio_tracks.push(Track::new(A2));
            sequence.clips.extend(clips.map(|c| (c.id, c)));
            project.validate().unwrap();
            let mut editor = Editor::new(project, Box::new(SequentialIds::new()));
            let start = drag_and_drop(&mut editor, 2, Time::ZERO, edges_on);
            assert_eq!(get(&editor, 1).start, Time::ZERO, "no gap before the first");
            assert_eq!(start, plus(f(20), offset));
        }
    }
}

#[test]
fn a_scrap_of_sound_at_the_end_of_time_can_be_trimmed() {
    // Overwriting most of an endless sound can leave less than a frame of it. There is no room for a whole one.
    let mut scrap = endless_sound(Time::ZERO);
    scrap.duration = Time::from_ticks(1000);
    scrap.start = Time::MAX.checked_sub(scrap.duration).unwrap();
    let mut editor = editor(vec![scrap.clone()]);
    for to in [f(0), scrap.start, Time::MAX] {
        let (clip, edge) = (cid(1), Edge::Out);
        run(&mut editor, Command::Trim { clip, edge, to });
        assert_eq!(*get(&editor, 1), scrap);
    }
}
