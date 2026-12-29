//! The basic questions every crate asks the model: where a clip ends, what it holds, which sequence and tracks.

use cts_core::id::{ClipId, MediaId, SequenceId, TrackId};
use cts_core::model::{Clip, ClipContent, Look, Mix, Project, Sequence, Track};
use cts_core::test_support;
use cts_core::time::{Time, TimeRange};

fn text() -> ClipContent {
    test_support::text("hi")
}

fn clip(id: u64, start: i64, duration: i64) -> Clip {
    test_support::clip(
        ClipId::from_u64(id),
        TrackId::from_u64(1),
        Time::from_ticks(start),
        Time::from_ticks(duration),
        text(),
    )
}

#[test]
fn a_clip_ends_after_its_duration_and_saturates() {
    let c = clip(1, 10, 5);
    assert_eq!(c.end(), Time::from_ticks(15));
    let expected = TimeRange::new(Time::from_ticks(10), Time::from_ticks(15)).unwrap();
    assert_eq!(c.range(), expected);
    assert_eq!(clip(1, i64::MAX - 1, 5).end(), Time::MAX);
    assert_eq!(clip(1, i64::MIN + 1, -5).end(), Time::MIN);
}

#[test]
fn content_says_whether_it_is_sound_and_what_it_reads() {
    let media = MediaId::from_u64(7);
    let look = Look::default();
    let picture = ClipContent::Visual { media, look };
    let sound = ClipContent::Audio {
        media,
        stream: 0,
        mix: Mix::default(),
    };
    assert!(sound.is_audio());
    assert!(!picture.is_audio() && !text().is_audio());
    assert_eq!(
        (picture.media(), sound.media(), text().media()),
        (Some(media), Some(media), None)
    );
}

#[test]
fn the_sequence_knows_its_tracks_and_end() {
    let mut project = Project::new("p");
    assert!(project.sequence().is_none() && project.sequence_mut().is_none());
    let id = SequenceId::from_u64(1);
    let mut sequence = Sequence {
        id,
        name: "Main".into(),
        settings: test_support::settings(1920, 1080),
        video_tracks: vec![Track::new(TrackId::from_u64(1))],
        audio_tracks: vec![Track::new(TrackId::from_u64(2))],
        clips: Default::default(),
        transitions: Default::default(),
    };
    assert_eq!(sequence.end(), Time::ZERO);
    for c in [clip(3, 20, 5), clip(4, 0, 10)] {
        sequence.clips.insert(c.id, c);
    }
    assert_eq!(sequence.end(), Time::from_ticks(25));
    let tracks: Vec<u64> = sequence.tracks().map(|t| t.id.as_u64()).collect();
    assert_eq!(tracks, [1, 2]);
    project.sequences.insert(id, sequence);
    assert_eq!(project.sequence().map(|s| s.id), Some(id));
    assert_eq!(project.sequence_mut().map(|s| s.id), Some(id));
}
