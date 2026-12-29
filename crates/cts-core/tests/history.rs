//! Tests for change sets and the undo history through the public API (plan task C7). The tests that need
//! commands of their own are in `src/editor.rs`.

use std::collections::BTreeMap;

use cts_core::editor::{CHANGED_OUTSIDE, Editor};
use cts_core::history::{Change, ChangeSet};
use cts_core::id::{ClipId, MediaId, SequenceId, SequentialIds, TrackId, TransitionId};
use cts_core::model::{
    Clip, ClipContent, Color, Fades, Fingerprint, Look, MediaKind, MediaSource, Probe, Project,
    QuickHash, RelPath, Sequence, SequenceSettings, Speed, TextSpec, Timing, Track, Transition,
    TransitionKind,
};
use cts_core::time::{FrameRate, Time};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

fn secs(seconds: i64) -> Time {
    Time::from_seconds(seconds).unwrap()
}

fn image(id: u64) -> MediaSource {
    MediaSource {
        id: MediaId::from_u64(id),
        name: format!("{id}.png"),
        path: RelPath::new(format!("media/{id}.png")),
        imported_from: None,
        fingerprint: Fingerprint {
            size: id,
            quick_hash: QuickHash::from_bytes([1; 32]),
        },
        kind: MediaKind::Image,
        probe: Probe::default(),
    }
}

fn sequence(id: u64) -> Sequence {
    Sequence {
        id: SequenceId::from_u64(id),
        name: "Main".to_owned(),
        settings: SequenceSettings {
            width: 1920,
            height: 1080,
            frame_rate: FrameRate::from_integer(30).unwrap(),
            sample_rate: 48000,
            background: Color::default(),
        },
        video_tracks: vec![Track::new(TrackId::from_u64(id * 100))],
        audio_tracks: vec![],
        clips: BTreeMap::new(),
        transitions: BTreeMap::new(),
    }
}

fn text_clip(id: u64, track: TrackId, start: i64) -> Clip {
    Clip {
        id: ClipId::from_u64(id),
        track,
        start: secs(start),
        duration: secs(1),
        link: None,
        content: ClipContent::Text {
            text: TextSpec {
                content: "hi".to_owned(),
            },
            look: Look::default(),
        },
        timing: Timing::Play {
            source_in: Time::ZERO,
            speed: Speed::default(),
            repeat: None,
        },
        fades: Fades::default(),
        effects: Vec::new(),
    }
}

/// Makes one random change of any kind. The result need not be valid: change sets don't care.
fn mutate(project: &mut Project, rng: &mut StdRng) {
    let id = rng.random_range(1..=3);
    let sequence_id = SequenceId::from_u64(id);
    match rng.random_range(0..10) {
        0 => project.name = format!("name {id}"),
        1 => {
            let mut media = image(id);
            media.name = format!("name {}", rng.random_range(0..3));
            project.media.insert(media.id, media);
        }
        2 => {
            project.media.remove(&MediaId::from_u64(id));
        }
        3 => {
            project.sequences.remove(&sequence_id);
        }
        kind => {
            let sequence = project
                .sequences
                .entry(sequence_id)
                .or_insert_with(|| sequence(id));
            let track = sequence.video_tracks[0].id;
            let clip = rng.random_range(1000..1006);
            match kind {
                4 => sequence.settings.width = rng.random_range(1..4) * 640,
                5 => {
                    let new = Track::new(TrackId::from_u64(rng.random()));
                    sequence.video_tracks.push(new);
                }
                6 => {
                    sequence.clips.remove(&ClipId::from_u64(clip));
                }
                7 => {
                    let id = TransitionId::from_u64(rng.random_range(1..3));
                    let transition = Transition {
                        id,
                        track,
                        left: ClipId::from_u64(clip),
                        right: ClipId::from_u64(clip + 1),
                        kind: TransitionKind::CrossFade,
                        duration: secs(1),
                    };
                    if sequence.transitions.remove(&id).is_none() {
                        sequence.transitions.insert(id, transition);
                    }
                }
                _ => {
                    let new = text_clip(clip, track, rng.random_range(0..50));
                    sequence.clips.insert(new.id, new);
                }
            }
        }
    }
}

fn mutate_some(project: &Project, rng: &mut StdRng) -> Project {
    let mut next = project.clone();
    for _ in 0..rng.random_range(1..8) {
        mutate(&mut next, rng);
    }
    next
}

#[test]
fn change_sets_restore_both_sides_exactly() {
    let mut rng = StdRng::seed_from_u64(1);
    let mut a = Project::new("start");
    for _ in 0..2000 {
        let b = mutate_some(&a, &mut rng);
        let changes = ChangeSet::between(&a, &b);
        assert_eq!(changes.is_empty(), a == b);

        // Through JSON as well: the journal of phase 2 stores exactly this.
        let json = serde_json::to_string(&changes).unwrap();
        let changes: ChangeSet = serde_json::from_str(&json).unwrap();

        let mut project = b.clone();
        changes.apply_before(&mut project).unwrap();
        assert_eq!(project, a);
        changes.apply_after(&mut project).unwrap();
        assert_eq!(project, b);
        a = b;
    }
}

#[test]
fn merged_change_sets_equal_one_direct_comparison() {
    let mut rng = StdRng::seed_from_u64(2);
    let mut a = Project::new("start");
    for _ in 0..1000 {
        let b = mutate_some(&a, &mut rng);
        let c = mutate_some(&b, &mut rng);
        let mut merged = ChangeSet::between(&a, &b);
        merged.merge(ChangeSet::between(&b, &c));
        assert_eq!(
            merged.changes().len(),
            ChangeSet::between(&a, &c).changes().len()
        );

        let mut project = c.clone();
        merged.apply_before(&mut project).unwrap();
        assert_eq!(project, a);
        merged.apply_after(&mut project).unwrap();
        assert_eq!(project, c);

        let mut there_and_back = ChangeSet::between(&a, &b);
        there_and_back.merge(ChangeSet::between(&b, &a));
        assert!(there_and_back.is_empty());
        a = b;
    }
}

#[test]
fn only_changed_objects_are_recorded() {
    let mut a = Project::new("p");
    let mut seq = sequence(1);
    let track = seq.video_tracks[0].id;
    for i in 0..5 {
        let clip = text_clip(1000 + i, track, i as i64);
        seq.clips.insert(clip.id, clip);
    }
    a.sequences.insert(seq.id, seq);
    let mut b = a.clone();
    let moved = ClipId::from_u64(1003);
    let seq = b.sequences.values_mut().next().unwrap();
    seq.clips.get_mut(&moved).unwrap().start = secs(40);

    let changes = ChangeSet::between(&a, &b);
    assert!(matches!(changes.changes(), [Change::Clip { id, .. }] if *id == moved));
    let json = serde_json::to_value(&changes).unwrap();
    assert_eq!(json[0]["type"], "clip");
    assert_eq!(json[0]["before"]["start"], "3");
    assert_eq!(json[0]["after"]["start"], "40");
}

#[test]
fn a_change_set_refuses_a_project_it_does_not_fit() {
    let a = Project::new("a");
    let mut b = a.clone();
    b.sequences.insert(SequenceId::from_u64(1), sequence(1));
    let changes = ChangeSet::between(&a, &b);

    assert!(changes.apply_after(&mut b.clone()).is_err());
    assert!(changes.apply_before(&mut a.clone()).is_err());
    // Undoing the new sequence would lose a clip the change set knows nothing about.
    let seq = b.sequences.values_mut().next().unwrap();
    let clip = text_clip(1000, seq.video_tracks[0].id, 0);
    seq.clips.insert(clip.id, clip);
    let error = changes.apply_before(&mut b).unwrap_err();
    assert!(error.to_string().contains("sequence 0000000000000001"));
}

fn named(name: &str) -> Project {
    Project::new(name)
}

#[test]
fn replacing_the_project_can_be_undone() {
    let mut other = named("other");
    other.media.insert(MediaId::from_u64(9), image(9));
    other.sequences.insert(SequenceId::from_u64(1), sequence(1));

    let mut editor = Editor::new(named("mine"), Box::new(SequentialIds::new()));
    editor
        .replace_project(other.clone(), CHANGED_OUTSIDE)
        .unwrap();
    assert_eq!(*editor.project(), other);
    assert_eq!(editor.undo_label(), Some(CHANGED_OUTSIDE));
    assert_eq!(editor.revision(), 1);
    let (old_snapshot, revision) = editor.snapshot();
    assert_eq!(revision, 1);

    assert!(editor.undo().unwrap());
    assert_eq!(*editor.project(), named("mine"));
    assert_eq!(*old_snapshot, other, "snapshots never change");
    assert!(editor.redo().unwrap());
    assert_eq!(*editor.project(), other);

    // Same content: nothing to record. Invalid content: refused.
    editor
        .replace_project(other.clone(), CHANGED_OUTSIDE)
        .unwrap();
    assert_eq!(editor.revision(), 3);
    let mut broken = other.clone();
    let seq = broken.sequences.values_mut().next().unwrap();
    let mut clip = text_clip(1000, seq.video_tracks[0].id, 0);
    clip.duration = Time::ZERO;
    seq.clips.insert(clip.id, clip);
    assert!(editor.replace_project(broken, CHANGED_OUTSIDE).is_err());
    assert_eq!(*editor.project(), other);
    assert_eq!(editor.revision(), 3);
}

#[test]
fn the_oldest_entries_are_dropped_at_the_limit() {
    let mut editor = Editor::new(named("0"), Box::new(SequentialIds::new()));
    for i in 1..=1005 {
        editor
            .replace_project(named(&i.to_string()), "Rename")
            .unwrap();
    }
    let mut undone = 0;
    while editor.undo().unwrap() {
        undone += 1;
    }
    assert_eq!(undone, 1000);
    assert_eq!(editor.project().name, "5");
    while editor.redo().unwrap() {}
    assert_eq!(editor.project().name, "1005");
}
