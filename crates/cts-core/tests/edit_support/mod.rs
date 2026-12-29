//! Shared fixtures for the editing command tests. Everything goes through `Editor`, and every command is
//! checked for a valid result and an exact undo and redo.
//!
//! Times are written in frames of the 30 fps test sequence unless a test says otherwise.

// Each test binary uses only part of this.
#![allow(dead_code)]

use std::collections::BTreeMap;

use cts_core::edit::{Command, EditError, Outcome};
use cts_core::editor::Editor;
use cts_core::id::{ClipId, LinkId, MediaId, SequenceId, SequentialIds, TrackId};
use cts_core::model::{
    AudioInfo, Clip, ClipContent, Color, Fades, Fingerprint, Look, MediaKind, MediaSource, Mix,
    Probe, Project, QuickHash, RelPath, Sequence, SequenceSettings, Speed, Timing, Track,
    VideoInfo,
};
use cts_core::time::{FrameRate, Rational, Time};

pub const V1: TrackId = TrackId::from_u64(0x1001);
pub const A1: TrackId = TrackId::from_u64(0x1002);
pub const SEQ: SequenceId = SequenceId::from_u64(0x2001);

/// 10 s landscape video with sound.
pub const VIDEO: MediaId = MediaId::from_u64(0x3001);
/// 2 s video with sound.
pub const SHORT: MediaId = MediaId::from_u64(0x3002);
/// 1 s GIF, no sound.
pub const GIF: MediaId = MediaId::from_u64(0x3003);
/// 2 s audio file.
pub const SOUND: MediaId = MediaId::from_u64(0x3004);
/// Still image.
pub const IMAGE: MediaId = MediaId::from_u64(0x3005);
/// 2 s video without an audio stream, odd resolution.
pub const SILENT: MediaId = MediaId::from_u64(0x3006);
/// Portrait phone video (rotation tag), variable frame rate averaging 29.7 fps.
pub const PHONE: MediaId = MediaId::from_u64(0x3007);
/// 29.97 fps video.
pub const NTSC: MediaId = MediaId::from_u64(0x3008);
/// A broken file: length zero.
pub const ZERO: MediaId = MediaId::from_u64(0x3009);

pub fn rate() -> FrameRate {
    FrameRate::from_integer(30).unwrap()
}

/// The time of frame `frame` at 30 fps.
pub fn f(frame: i64) -> Time {
    Time::from_frame(frame, rate()).unwrap()
}

fn video_info(width: u32, height: u32, rotation: u32, nominal: FrameRate, vfr: bool) -> VideoInfo {
    VideoInfo {
        width,
        height,
        rotation,
        mirrored: false,
        time_base: Rational::new(1, 90000),
        nominal_rate: Some(nominal),
        variable_rate: vfr,
        pixel_format: None,
        bit_depth: None,
        hdr: false,
    }
}

pub fn source(
    id: MediaId,
    kind: MediaKind,
    duration: Option<Time>,
    video: Option<VideoInfo>,
    sound: bool,
) -> MediaSource {
    let n = id.as_u64();
    MediaSource {
        id,
        name: format!("{n}"),
        path: RelPath::new(format!("media/{n}")),
        imported_from: None,
        fingerprint: Fingerprint {
            size: n,
            quick_hash: QuickHash::from_bytes([1; 32]),
        },
        kind,
        probe: Probe {
            duration,
            video,
            audio: if sound {
                vec![AudioInfo {
                    sample_rate: 48000,
                    channels: 2,
                }]
            } else {
                Vec::new()
            },
        },
    }
}

fn library() -> BTreeMap<MediaId, MediaSource> {
    use MediaKind as K;
    let hd = || Some(video_info(1920, 1080, 0, rate(), false));
    let ntsc = FrameRate::from_fraction(30000, 1001).unwrap();
    let phone = FrameRate::from_fraction(297, 10).unwrap();
    [
        source(VIDEO, K::Video, Some(f(300)), hd(), true),
        source(SHORT, K::Video, Some(f(60)), hd(), true),
        source(GIF, K::AnimatedImage, Some(f(30)), hd(), false),
        source(SOUND, K::Audio, Some(f(60)), None, true),
        source(IMAGE, K::Image, None, hd(), false),
        source(
            SILENT,
            K::Video,
            Some(f(60)),
            Some(video_info(641, 359, 0, rate(), false)),
            false,
        ),
        source(
            PHONE,
            K::Video,
            Some(f(300)),
            Some(video_info(1920, 1080, 90, phone, true)),
            true,
        ),
        source(
            NTSC,
            K::Video,
            Some(f(300)),
            Some(video_info(1280, 720, 0, ntsc, false)),
            true,
        ),
        source(ZERO, K::Video, Some(Time::ZERO), hd(), true),
    ]
    .into_iter()
    .map(|m| (m.id, m))
    .collect()
}

pub fn project(clips: Vec<Clip>) -> Project {
    let mut project = Project::new("Test");
    project.media = library();
    project.sequences.insert(
        SEQ,
        Sequence {
            id: SEQ,
            name: "Main".to_owned(),
            settings: SequenceSettings {
                width: 640,
                height: 480,
                frame_rate: rate(),
                sample_rate: 48000,
                background: Color::default(),
            },
            video_tracks: vec![Track::new(V1)],
            audio_tracks: vec![Track::new(A1)],
            clips: clips.into_iter().map(|c| (c.id, c)).collect(),
            transitions: BTreeMap::new(),
        },
    );
    project
}

pub fn cid(n: u64) -> ClipId {
    ClipId::from_u64(n)
}

pub fn lid(n: u64) -> LinkId {
    LinkId::from_u64(n)
}

fn clip(
    id: u64,
    track: TrackId,
    start: i64,
    len: i64,
    source_in: i64,
    content: ClipContent,
) -> Clip {
    Clip {
        id: cid(id),
        track,
        start: f(start),
        duration: f(len),
        link: None,
        content,
        timing: Timing::Play {
            source_in: f(source_in),
            speed: Speed::default(),
            repeat: None,
        },
        fades: Fades::default(),
        effects: Vec::new(),
    }
}

/// A clip of [`VIDEO`] on V1: start, length and source in-point in frames.
pub fn vclip(id: u64, start: i64, len: i64, source_in: i64) -> Clip {
    let content = ClipContent::Visual {
        media: VIDEO,
        look: Look::default(),
    };
    clip(id, V1, start, len, source_in, content)
}

/// Like [`vclip`], on A1.
pub fn aclip(id: u64, start: i64, len: i64, source_in: i64) -> Clip {
    let content = ClipContent::Audio {
        media: VIDEO,
        stream: 0,
        mix: Mix::default(),
    };
    clip(id, A1, start, len, source_in, content)
}

/// A linked video + audio pair with ids `id` (video) and `id + 1` (audio), link id `id + 100`.
pub fn pair(id: u64, start: i64, len: i64, source_in: i64) -> [Clip; 2] {
    let mut pair = [
        vclip(id, start, len, source_in),
        aclip(id + 1, start, len, source_in),
    ];
    for clip in &mut pair {
        clip.link = Some(lid(id + 100));
    }
    pair
}

pub fn editor(clips: Vec<Clip>) -> Editor {
    let project = project(clips);
    project.validate().expect("the fixture must be valid");
    Editor::new(project, Box::new(SequentialIds::new()))
}

/// Runs a command that must succeed. Checks validity, and that undo and redo restore both states exactly.
pub fn run(editor: &mut Editor, command: Command) -> Outcome {
    let before = editor.project().clone();
    let revision = editor.revision();
    let outcome = editor
        .execute(command.clone())
        .unwrap_or_else(|e| panic!("{command:?} failed: {e}"));
    let after = editor.project().clone();
    after.validate().expect("the result must be valid");
    if editor.revision() == revision {
        assert_eq!(after, before, "no new revision, but the project changed");
    } else {
        assert!(editor.undo().unwrap());
        assert_eq!(*editor.project(), before, "undo must restore exactly");
        assert!(editor.redo().unwrap());
        assert_eq!(*editor.project(), after, "redo must restore exactly");
    }
    outcome
}

/// Runs a command that must be refused without a trace.
pub fn refused(editor: &mut Editor, command: Command) -> EditError {
    let before = editor.project().clone();
    let revision = editor.revision();
    let error = editor.execute(command).expect_err("must be refused");
    assert_eq!(*editor.project(), before);
    assert_eq!(editor.revision(), revision);
    error
}

/// Runs a command that may be refused or do nothing, but must not change the project.
pub fn unchanged(editor: &mut Editor, command: Command) {
    let before = editor.project().clone();
    let revision = editor.revision();
    let _ = editor.execute(command);
    assert_eq!(*editor.project(), before);
    assert_eq!(editor.revision(), revision);
}

pub fn sequence(editor: &Editor) -> &Sequence {
    &editor.project().sequences[&SEQ]
}

pub fn get(editor: &Editor, id: u64) -> &Clip {
    &sequence(editor).clips[&cid(id)]
}

pub fn source_in(clip: &Clip) -> Time {
    match clip.timing {
        Timing::Play { source_in, .. } => source_in,
        Timing::Freeze { at } => at,
    }
}

/// `(start, duration, source_in)` of every clip on a track, in time order.
pub fn spans(editor: &Editor, track: TrackId) -> Vec<(Time, Time, Time)> {
    sequence(editor)
        .clips_on(track)
        .into_iter()
        .map(|c| (c.start, c.duration, source_in(c)))
        .collect()
}

/// The same from frame numbers.
pub fn frames(spans: &[(i64, i64, i64)]) -> Vec<(Time, Time, Time)> {
    spans.iter().map(|&(s, d, i)| (f(s), f(d), f(i))).collect()
}

/// The links of the clips on a track, in time order.
pub fn links(editor: &Editor, track: TrackId) -> Vec<Option<LinkId>> {
    let clips = sequence(editor).clips_on(track);
    clips.into_iter().map(|c| c.link).collect()
}

pub fn muted(clip: &Clip) -> bool {
    match &clip.content {
        ClipContent::Audio { mix, .. } => mix.muted,
        _ => panic!("not an audio clip"),
    }
}
