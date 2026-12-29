//! Test projects built in code.

use cts_core::id::{ClipId, LinkId, MediaId, SequenceId, TrackId};
use cts_core::model::{
    Clip, ClipContent, Color, Fades, Fingerprint, MediaKind, MediaSource, Mix, Probe, Project,
    QuickHash, RelPath, Sequence, SequenceSettings, Timing, Track,
};
use cts_core::time::{FrameRate, Time};

/// `pairs` linked video + audio clips (so `2 * pairs` clips) on V1 and A1. Each is 2 to 4 s long, with a
/// 1 s gap after every third pair. Every fifth audio clip is muted; the third media item's file is absent.
pub fn sample_project(pairs: u64) -> Project {
    let mut project = Project::new("Sample");
    let names = ["beach-walk.mp4", "cat-on-keyboard.mp4", "gone.mp4"];
    for (i, name) in names.iter().enumerate() {
        let id = MediaId::from_u64(i as u64 + 1);
        project.media.insert(
            id,
            MediaSource {
                id,
                name: (*name).into(),
                path: RelPath::new(format!("media/{name}")),
                imported_from: None,
                fingerprint: Fingerprint {
                    size: 1,
                    quick_hash: QuickHash::from_bytes([0; 32]),
                },
                kind: MediaKind::Video,
                probe: Probe::default(),
            },
        );
    }

    let video = TrackId::from_u64(1);
    let audio = TrackId::from_u64(2);
    let mut clips = std::collections::BTreeMap::new();
    let mut start = 0;
    for i in 0..pairs {
        let media = MediaId::from_u64(i % 3 + 1);
        let length = 2 + i as i64 % 3;
        for (n, track) in [video, audio].into_iter().enumerate() {
            let id = ClipId::from_u64(i * 2 + n as u64 + 1);
            let content = if track == video {
                ClipContent::Visual {
                    media,
                    look: Default::default(),
                }
            } else {
                ClipContent::Audio {
                    media,
                    stream: 0,
                    mix: Mix {
                        muted: i % 5 == 1,
                        ..Mix::default()
                    },
                }
            };
            clips.insert(
                id,
                Clip {
                    id,
                    track,
                    start: Time::from_seconds(start).unwrap(),
                    duration: Time::from_seconds(length).unwrap(),
                    link: Some(LinkId::from_u64(i + 1)),
                    content,
                    timing: Timing::Play {
                        source_in: Time::ZERO,
                        speed: Default::default(),
                        repeat: None,
                    },
                    fades: Fades::default(),
                    effects: Vec::new(),
                },
            );
        }
        start += length + i64::from(i % 3 == 2);
    }

    let id = SequenceId::from_u64(1);
    project.sequences.insert(
        id,
        Sequence {
            id,
            name: "Main".into(),
            settings: SequenceSettings {
                width: 1920,
                height: 1080,
                frame_rate: FrameRate::from_integer(30).unwrap(),
                sample_rate: 48_000,
                background: Color::default(),
            },
            video_tracks: vec![Track::new(video)],
            audio_tracks: vec![Track::new(audio)],
            clips,
            transitions: Default::default(),
        },
    );
    project
}
