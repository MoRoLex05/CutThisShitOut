//! Test projects built in code.

use std::sync::Arc;

use cts_core::file::fingerprint;
use cts_core::id::{ClipId, LinkId, MediaId, SequenceId, TrackId};
use cts_core::model::{
    Clip, ClipContent, MediaKind, MediaSource, Mix, Project, RelPath, Sequence, Track,
};
use cts_core::test_support;
use cts_core::time::Time;
use cts_engine::pictures::{Made, Peaks, Pictures, Source, Wanted};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

use crate::app::testing::{TestDir, write_wav};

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
                name: (*name).into(),
                path: RelPath::new(format!("media/{name}")),
                ..test_support::media(id, MediaKind::Video)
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
                test_support::visual(media)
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
                    link: Some(LinkId::from_u64(i + 1)),
                    ..test_support::clip(
                        id,
                        track,
                        Time::from_seconds(start).unwrap(),
                        Time::from_seconds(length).unwrap(),
                        content,
                    )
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
            settings: test_support::settings(1920, 1080),
            video_tracks: vec![Track::new(video)],
            audio_tracks: vec![Track::new(audio)],
            clips,
            transitions: Default::default(),
        },
    );
    project
}

/// Stands in for what the picture service makes: the first 40 s of pictures for each of the three files, and the
/// peaks of a generated sound.
pub fn fill_with_pictures(timeline: &super::Timeline) {
    let (dir, peaks) = generated_peaks();
    let imp = timeline.imp();
    let mut store = imp.store.borrow_mut();
    for media in 1..=3 {
        let id = MediaId::from_u64(media);
        for second in 0..40 {
            let shade = |i: u32| {
                let stripe = (i % 320 + second * 40) / 40 % 2 * 90;
                [
                    (60 * media) as u8,
                    (stripe + 40) as u8,
                    (i / 320) as u8,
                    255,
                ]
            };
            let pixels: Vec<u8> = (0..320 * 180).flat_map(shade).collect();
            let bytes = glib::Bytes::from_owned(pixels);
            let format = gdk::MemoryFormat::R8g8b8a8;
            let texture = gdk::MemoryTexture::new(320, 180, format, &bytes, 320 * 4);
            store.insert(id, second, texture.upcast());
        }
        store.set_peaks(id, Arc::clone(&peaks), true);
    }
    drop(store);
    imp.invalidate();
    drop(dir);
}

/// A sound that swells and fades once a second, through the real service.
fn generated_peaks() -> (TestDir, Arc<Peaks>) {
    let dir = TestDir::new();
    let path = dir.path().join("sound.wav");
    write_wav(&path, 30, 0);
    let (pictures, events) = Pictures::new(dir.path().join("cards")).unwrap();
    let source = Source {
        media: MediaId::from_u64(1),
        fingerprint: fingerprint(&path).unwrap(),
        path,
        cache_dir: dir.path().join("cache"),
    };
    pictures.want(vec![Wanted::Waveform(Arc::new(source))]);
    loop {
        let event = events.recv_blocking().unwrap();
        match event.made {
            Made::Waveform {
                peaks,
                complete: true,
            } => return (dir, peaks),
            Made::Waveform { .. } => {}
            other => panic!("{other:?}"),
        }
    }
}
