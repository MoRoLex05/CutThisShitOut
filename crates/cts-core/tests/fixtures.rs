//! Project files kept in `tests/fixtures/` (plan task Q1), read and written with `Project`'s own JSON
//! functions.
//!
//! - `v1-*.ctso.json` are canonical: exactly what format version 1 writes. They are kept forever and never
//!   edited; after a format bump they are what the migrations are tested against.
//! - All other fixtures are written by hand: they must load, and be stable from the first save on.

use std::path::{Path, PathBuf};

use cts_core::id::ClipId;
use cts_core::model::{ClipContent, MediaKind, Project, SAVED_BY, Timing};
use cts_core::time::{Time, collect_rounding_warnings};

const CANONICAL: [&str; 4] = [
    "v1-full.ctso.json",
    "v1-missing-media.ctso.json",
    "v1-ntsc.ctso.json",
    "v1-vfr.ctso.json",
];
const HAND_WRITTEN: [&str; 2] = ["adr0004-example.ctso.json", "hand-off-grid.ctso.json"];

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(fixture_dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn load(name: &str) -> Project {
    Project::from_json_str(&read(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Every project file in the folder, so a newly added fixture is covered without being listed.
fn all_fixtures() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(fixture_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".ctso.json"))
        .collect();
    names.sort();
    names
}

/// `saved_by` names the program version that wrote the file, which changes without the format changing.
fn with_current_saved_by(text: &str) -> String {
    text.lines()
        .map(|line| match line.starts_with("  \"saved_by\": ") {
            true => format!("  \"saved_by\": \"{SAVED_BY}\",\n"),
            false => format!("{line}\n"),
        })
        .collect()
}

#[test]
fn no_fixture_has_gone_missing() {
    let present = all_fixtures();
    for name in CANONICAL.iter().chain(&HAND_WRITTEN) {
        assert!(present.iter().any(|n| n == name), "{name} is missing");
    }
}

#[test]
fn every_fixture_passes_validation() {
    for name in all_fixtures() {
        assert_eq!(load(&name).validate(), Ok(()), "{name}");
    }
}

#[test]
fn canonical_fixtures_save_back_byte_identical() {
    for name in CANONICAL {
        let saved = load(name).to_json_string().unwrap();
        assert_eq!(saved, with_current_saved_by(&read(name)), "{name}");
    }
}

#[test]
fn every_fixture_is_stable_after_the_first_save() {
    for name in all_fixtures() {
        let loaded = load(&name);
        let first = loaded.to_json_string().unwrap();
        let reloaded = Project::from_json_str(&first).unwrap();
        assert_eq!(reloaded, loaded, "{name}");
        assert_eq!(reloaded.to_json_string().unwrap(), first, "{name}");
    }
}

#[test]
fn full_project_uses_every_media_kind() {
    let project = load("v1-full.ctso.json");
    let has = |wanted: fn(&MediaKind) -> bool| project.media.values().any(|m| wanted(&m.kind));
    assert!(has(|k| *k == MediaKind::Video));
    assert!(has(|k| *k == MediaKind::Audio));
    assert!(has(|k| *k == MediaKind::Image));
    assert!(has(|k| *k == MediaKind::AnimatedImage));
    assert!(has(|k| matches!(k, MediaKind::ImageSequence { .. })));
}

#[test]
fn full_project_uses_every_content_and_timing_kind() {
    let project = load("v1-full.ctso.json");
    let sequence = project.sequences.values().next().unwrap();
    let has = |wanted: fn(&ClipContent, &Timing) -> bool| {
        sequence
            .clips
            .values()
            .any(|c| wanted(&c.content, &c.timing))
    };
    assert!(has(|c, _| matches!(c, ClipContent::Visual { .. })));
    assert!(has(|c, _| matches!(c, ClipContent::Audio { .. })));
    assert!(has(|c, _| matches!(c, ClipContent::Text { .. })));
    assert!(has(|_, t| matches!(t, Timing::Freeze { .. })));
    assert!(has(|_, t| matches!(
        t,
        Timing::Play {
            repeat: Some(_),
            ..
        }
    )));
    assert!(!sequence.transitions.is_empty());
}

#[test]
fn ntsc_clip_edges_are_exactly_on_frames() {
    let project = load("v1-ntsc.ctso.json");
    let sequence = project.sequences.values().next().unwrap();
    let rate = sequence.settings.frame_rate;
    for clip in sequence.clips.values() {
        let end = clip.start.checked_add(clip.duration).unwrap();
        for edge in [clip.start, end] {
            assert_eq!(edge.snap_to_frame(rate).unwrap(), edge, "clip {}", clip.id);
        }
    }
}

#[test]
fn vfr_probe_keeps_the_facts_needed_for_variable_rate_video() {
    let project = load("v1-vfr.ctso.json");
    let video = project.media.values().next().unwrap();
    let video = video.probe.video.as_ref().unwrap();
    assert!(video.variable_rate);
    assert_eq!(*video.time_base.denom(), 90_000);
    assert_eq!(
        (video.rotation, video.mirrored, video.hdr),
        (270, true, true)
    );
}

/// Loading must work from the probe data alone; whether the files exist is checked elsewhere.
#[test]
fn missing_media_project_loads_without_its_files() {
    let project = load("v1-missing-media.ctso.json");
    assert_eq!(project.media.len(), 2);
    for media in project.media.values() {
        assert!(!fixture_dir().join(media.path.as_str()).exists());
    }
    assert_eq!(project.validate(), Ok(()));
}

#[test]
fn hand_edit_keeps_off_grid_times_across_a_save() {
    let project = load("hand-off-grid.ctso.json");
    let saved = project.to_json_string().unwrap();
    assert_ne!(saved, read("hand-off-grid.ctso.json"));

    let reloaded = Project::from_json_str(&saved).unwrap();
    let sequence = reloaded.sequences.values().next().unwrap();
    let start = sequence.clips[&ClipId::from_u64(1)].start;
    assert_eq!(start, Time::parse_seconds("0.01").unwrap().0);
    assert_ne!(
        start.snap_to_frame(sequence.settings.frame_rate).unwrap(),
        start
    );
}

/// Too many decimals are rounded once, with a warning; the saved file is exact.
#[test]
fn hand_edit_with_too_many_decimals_warns_only_until_saved() {
    let (project, warnings) = collect_rounding_warnings(|| load("hand-off-grid.ctso.json"));
    assert_eq!(warnings.len(), 1, "{warnings:?}");

    let saved = project.to_json_string().unwrap();
    let (_, warnings) = collect_rounding_warnings(|| Project::from_json_str(&saved).unwrap());
    assert!(warnings.is_empty(), "{warnings:?}");
}
