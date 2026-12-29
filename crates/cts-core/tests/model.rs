//! Tests for the project model's file layout (plan task C3). The serde attributes are the file format, so
//! these tests pin it: byte-stable output, round trips, the ADR 0004 example, strict reading and ordering.

use std::collections::BTreeMap;

use cts_core::id::{ClipId, LinkId, MediaId, SequenceId, TrackId, TransitionId};
use cts_core::model::{
    AnimationPreset, AudioInfo, Clip, ClipContent, Color, Crop, Fades, Fingerprint, Look,
    MediaKind, MediaSource, Mix, Probe, Project, ProjectJsonError, QuickHash, RelPath, Repeat,
    RepeatMode, SAVED_BY, Sequence, SequenceSettings, Speed, TextSpec, Timing, Track, Transform,
    Transition, TransitionKind, VideoInfo,
};
use cts_core::time::{FrameRate, Rational, Time, collect_rounding_warnings};

const ADR0004_EXAMPLE: &str = include_str!("fixtures/adr0004-example.ctso.json");

// ---------------------------------------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------------------------------------

fn secs(text: &str) -> Time {
    let (time, warning) = Time::parse_seconds(text).unwrap();
    assert!(warning.is_none());
    time
}

fn media_id(n: u64) -> MediaId {
    MediaId::from_u64(n)
}

fn clip_id(n: u64) -> ClipId {
    ClipId::from_u64(n)
}

fn track_id(n: u64) -> TrackId {
    TrackId::from_u64(n)
}

fn link_id(n: u64) -> LinkId {
    LinkId::from_u64(n)
}

fn video_media(id: u64, path: &str) -> MediaSource {
    MediaSource {
        id: media_id(id),
        name: path.rsplit('/').next().unwrap().to_owned(),
        path: RelPath::new(path),
        imported_from: None,
        fingerprint: Fingerprint {
            size: 1000 + id,
            quick_hash: QuickHash::from_bytes([id as u8; 32]),
        },
        kind: MediaKind::Video,
        probe: Probe {
            duration: Some(secs("20")),
            video: Some(VideoInfo {
                width: 1920,
                height: 1080,
                rotation: 90,
                mirrored: false,
                time_base: Rational::new(1, 90000),
                nominal_rate: Some(FrameRate::from_integer(30).unwrap()),
                variable_rate: true,
                pixel_format: Some("yuv420p".to_owned()),
                bit_depth: Some(8),
                hdr: false,
            }),
            audio: vec![AudioInfo {
                sample_rate: 48000,
                channels: 2,
            }],
        },
    }
}

/// A clip with every optional property at its default.
fn plain_clip(id: u64, track: u64, start: &str, duration: &str, content: ClipContent) -> Clip {
    Clip {
        id: clip_id(id),
        track: track_id(track),
        start: secs(start),
        duration: secs(duration),
        link: None,
        content,
        timing: Timing::Play {
            source_in: Time::ZERO,
            speed: Speed::default(),
            repeat: None,
        },
        fades: Fades::default(),
        effects: Vec::new(),
    }
}

fn visual(media: u64) -> ClipContent {
    ClipContent::Visual {
        media: media_id(media),
        look: Look::default(),
    }
}

fn audio(media: u64) -> ClipContent {
    ClipContent::Audio {
        media: media_id(media),
        stream: 0,
        mix: Mix::default(),
    }
}

fn empty_sequence(id: u64, video_tracks: &[u64], audio_tracks: &[u64]) -> Sequence {
    Sequence {
        id: SequenceId::from_u64(id),
        name: "Main".to_owned(),
        settings: SequenceSettings {
            width: 1080,
            height: 1920,
            frame_rate: FrameRate::from_fraction(30000, 1001).unwrap(),
            sample_rate: 48000,
            background: Color::default(),
        },
        video_tracks: video_tracks
            .iter()
            .map(|&t| Track::new(track_id(t)))
            .collect(),
        audio_tracks: audio_tracks
            .iter()
            .map(|&t| Track::new(track_id(t)))
            .collect(),
        clips: BTreeMap::new(),
        transitions: BTreeMap::new(),
    }
}

/// A project that uses every type and sets every optional property to something other than its default, so
/// a round trip exercises all serde attributes.
fn rich_project() -> Project {
    let mut project = Project::new("everything");

    let mut gif = video_media(2, "media/cat.gif");
    gif.kind = MediaKind::AnimatedImage;
    gif.imported_from = Some("/tmp/cat.gif".to_owned());
    let mut photos = video_media(3, "media/timelapse");
    photos.kind = MediaKind::ImageSequence {
        frame_rate: FrameRate::from_integer(24).unwrap(),
        count: 120,
    };
    let mut still = video_media(4, "media/still.png");
    still.kind = MediaKind::Image;
    still.probe = Probe {
        duration: None,
        video: Some(VideoInfo {
            width: 640,
            height: 480,
            rotation: 0,
            mirrored: true,
            time_base: Rational::new(1, 25),
            nominal_rate: None,
            variable_rate: false,
            pixel_format: None,
            bit_depth: Some(10),
            hdr: true,
        }),
        audio: Vec::new(),
    };
    let mut song = video_media(5, "media/song.flac");
    song.kind = MediaKind::Audio;
    song.probe = Probe {
        duration: Some(secs("1001/30000")),
        video: None,
        audio: vec![
            AudioInfo {
                sample_rate: 44100,
                channels: 2,
            },
            AudioInfo {
                sample_rate: 48000,
                channels: 6,
            },
        ],
    };
    for media in [video_media(1, "media/phone.mp4"), gif, photos, still, song] {
        project.media.insert(media.id, media);
    }

    let mut sequence = empty_sequence(10, &[100, 101], &[200]);
    sequence.settings.background = Color {
        r: 255,
        g: 0,
        b: 128,
    };
    sequence.video_tracks[1].name = Some("Stickers".to_owned());
    sequence.video_tracks[1].enabled = false;
    sequence.audio_tracks[0].locked = true;

    let mut a = plain_clip(1, 100, "0", "2", visual(1));
    a.link = Some(link_id(7));
    a.timing = Timing::Play {
        source_in: secs("1.5"),
        speed: Speed {
            rate: Rational::new(1, 2),
            reverse: true,
        },
        repeat: Some(Repeat {
            length: secs("1/3"),
            mode: RepeatMode::Boomerang,
            offset: Time::ZERO,
        }),
    };
    a.fades = Fades {
        fade_in: secs("0.5"),
        fade_out: Time::ZERO,
    };
    let mut b = plain_clip(2, 200, "0", "2", audio(1));
    b.link = Some(link_id(7));
    b.content = ClipContent::Audio {
        media: media_id(1),
        stream: 1,
        mix: Mix {
            volume: 0.25,
            muted: true,
        },
    };
    b.timing = a.timing.clone();
    let mut c = plain_clip(3, 100, "2", "1", visual(2));
    c.timing = Timing::Freeze { at: secs("0.1") };
    c.content = ClipContent::Visual {
        media: media_id(2),
        look: Look {
            transform: Transform {
                x: 0.25,
                y: -0.1,
                scale: 1.5,
                rotation: 45.0,
            },
            crop: Crop {
                left: 0.1,
                right: 0.0,
                top: 0.05,
                bottom: 1.0 / 3.0,
            },
            flip_h: true,
            flip_v: true,
            opacity: 0.75,
            animation: Some(AnimationPreset::Shake),
        },
    };
    let mut d = plain_clip(4, 101, "0", "3", visual(3));
    d.content = ClipContent::Text {
        text: TextSpec {
            content: "when the cat\n\"sees\" the cucumber".to_owned(),
        },
        look: Look {
            animation: Some(AnimationPreset::ZoomIn),
            ..Look::default()
        },
    };
    d.timing = Timing::Play {
        source_in: Time::ZERO,
        speed: Speed {
            rate: Rational::from_integer(1),
            reverse: true,
        },
        repeat: Some(Repeat {
            length: secs("1"),
            mode: RepeatMode::Loop,
            offset: Time::ZERO,
        }),
    };
    for clip in [a, b, c, d] {
        sequence.clips.insert(clip.id, clip);
    }
    let transition = Transition {
        id: TransitionId::from_u64(1),
        track: track_id(100),
        left: clip_id(1),
        right: clip_id(3),
        kind: TransitionKind::DipToBlack,
        duration: secs("0.5"),
    };
    sequence.transitions.insert(transition.id, transition);
    project.sequences.insert(sequence.id, sequence);
    project
}

/// The 1-based line in `text` that contains `needle`. Panics if there is none.
fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .unwrap_or_else(|| panic!("{needle:?} not found"))
}

/// Reads `text`, expects a read error, and returns it.
fn read_error(text: &str) -> ProjectJsonError {
    match Project::from_json_str(text) {
        Ok(project) => panic!("expected an error, got {project:?}"),
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------------------------------------
// Byte-stable output and round trips
// ---------------------------------------------------------------------------------------------------------

#[test]
fn the_same_project_serializes_to_identical_bytes_twice() {
    let project = rich_project();
    let first = project.to_json_string().unwrap();
    let second = project.to_json_string().unwrap();
    assert_eq!(first, second);
    // A clone, and a project read back from the text, also give the same bytes.
    assert_eq!(project.clone().to_json_string().unwrap(), first);
    let reread = Project::from_json_str(&first).unwrap();
    assert_eq!(reread.to_json_string().unwrap(), first);
}

#[test]
fn a_project_reads_back_equal() {
    let project = rich_project();
    let text = project.to_json_string().unwrap();
    let back = Project::from_json_str(&text).unwrap();
    assert_eq!(back, project);
}

#[test]
fn output_is_pretty_printed_with_two_spaces_and_ends_with_a_newline() {
    let text = Project::new("empty").to_json_string().unwrap();
    let expected = format!(
        "{{\n  \"format\": \"cutthisshitout-project\",\n  \"version\": 1,\n  \"saved_by\": \"{SAVED_BY}\",\n  \
         \"name\": \"empty\",\n  \"media\": [],\n  \"sequences\": []\n}}\n"
    );
    assert_eq!(text, expected);
}

/// Pins the exact layout of a small project: field order, defaults left out, enum tags, time strings.
#[test]
fn a_small_project_has_exactly_this_layout() {
    let mut project = Project::new("cat meme");
    let mut media = video_media(0x8c1f_2a9e_04b7_d3a1, "media/PXL.mp4");
    media.fingerprint = Fingerprint {
        size: 48_213_377,
        quick_hash: QuickHash::from_bytes([0xab; 32]),
    };
    project.media.insert(media.id, media);
    let mut sequence = empty_sequence(0x02b7_c9d1_e4f6_0a33, &[0xa1], &[0xb2]);
    let mut video = plain_clip(0xc3, 0xa1, "0", "3", visual(0x8c1f_2a9e_04b7_d3a1));
    video.link = Some(link_id(0xd4));
    video.timing = Timing::Play {
        source_in: secs("2.5"),
        speed: Speed::default(),
        repeat: None,
    };
    let mut sound = video.clone();
    sound.id = clip_id(0xe5);
    sound.track = track_id(0xb2);
    sound.content = audio(0x8c1f_2a9e_04b7_d3a1);
    sound.timing = Timing::Play {
        source_in: secs("2.5"),
        speed: Speed {
            rate: Rational::new(1, 2),
            reverse: false,
        },
        repeat: None,
    };
    sequence.clips.insert(video.id, video);
    sequence.clips.insert(sound.id, sound);
    project.sequences.insert(sequence.id, sequence);

    let expected = format!(
        r#"{{
  "format": "cutthisshitout-project",
  "version": 1,
  "saved_by": "{SAVED_BY}",
  "name": "cat meme",
  "media": [
    {{
      "id": "8c1f2a9e04b7d3a1",
      "name": "PXL.mp4",
      "path": "media/PXL.mp4",
      "fingerprint": {{
        "size": 48213377,
        "quick_hash": "abababababababababababababababababababababababababababababababab"
      }},
      "kind": "video",
      "probe": {{
        "duration": "20",
        "video": {{
          "width": 1920,
          "height": 1080,
          "rotation": 90,
          "time_base": "1/90000",
          "nominal_rate": "30",
          "variable_rate": true,
          "pixel_format": "yuv420p",
          "bit_depth": 8
        }},
        "audio": [
          {{
            "sample_rate": 48000,
            "channels": 2
          }}
        ]
      }}
    }}
  ],
  "sequences": [
    {{
      "id": "02b7c9d1e4f60a33",
      "name": "Main",
      "settings": {{
        "width": 1080,
        "height": 1920,
        "frame_rate": "30000/1001",
        "sample_rate": 48000
      }},
      "video_tracks": [
        {{
          "id": "00000000000000a1"
        }}
      ],
      "audio_tracks": [
        {{
          "id": "00000000000000b2"
        }}
      ],
      "clips": [
        {{
          "id": "00000000000000c3",
          "track": "00000000000000a1",
          "start": "0",
          "duration": "3",
          "link": "00000000000000d4",
          "content": {{
            "type": "visual",
            "media": "8c1f2a9e04b7d3a1"
          }},
          "timing": {{
            "type": "play",
            "source_in": "2.5"
          }}
        }},
        {{
          "id": "00000000000000e5",
          "track": "00000000000000b2",
          "start": "0",
          "duration": "3",
          "link": "00000000000000d4",
          "content": {{
            "type": "audio",
            "media": "8c1f2a9e04b7d3a1"
          }},
          "timing": {{
            "type": "play",
            "source_in": "2.5",
            "speed": {{
              "rate": "1/2"
            }}
          }}
        }}
      ]
    }}
  ]
}}
"#
    );
    assert_eq!(project.to_json_string().unwrap(), expected);
}

#[test]
fn defaults_are_left_out_of_the_file() {
    let mut project = Project::new("defaults");
    let mut sequence = empty_sequence(1, &[1], &[2]);
    let clip = plain_clip(1, 1, "0", "1", visual(1));
    sequence.clips.insert(clip.id, clip);
    let sound = plain_clip(2, 2, "0", "1", audio(1));
    sequence.clips.insert(sound.id, sound);
    project.sequences.insert(sequence.id, sequence);
    let text = project.to_json_string().unwrap();
    for absent in [
        "\"link\"",
        "\"look\"",
        "\"mix\"",
        "\"stream\"",
        "\"speed\"",
        "\"repeat\"",
        "\"fades\"",
        "\"effects\"",
        "\"transitions\"",
        "\"background\"",
        "\"enabled\"",
        "\"locked\"",
        "\"name\": null",
    ] {
        assert!(
            !text.contains(absent),
            "{absent} should be left out:\n{text}"
        );
    }
    // Positions on the timeline are written even when they are 0.
    assert!(text.contains("\"start\": \"0\""));
    assert!(text.contains("\"source_in\": \"0\""));
}

#[test]
fn awkward_numbers_round_trip_exactly() {
    let values = [
        0.1_f32,
        1.0 / 3.0,
        -0.0,
        f32::MIN_POSITIVE,
        f32::MIN_POSITIVE / 8.0, // subnormal
        1e-30,
        f32::MAX,
        16_777_217.0,
    ];
    for value in values {
        let mut project = rich_project();
        let sequence = project.sequences.values_mut().next().unwrap();
        let clip = sequence.clips.get_mut(&clip_id(2)).unwrap();
        clip.content = ClipContent::Audio {
            media: media_id(1),
            stream: 0,
            mix: Mix {
                volume: value,
                muted: false,
            },
        };
        let text = project.to_json_string().unwrap();
        let back = Project::from_json_str(&text).unwrap();
        let back_clip = &back.sequences.values().next().unwrap().clips[&clip_id(2)];
        let ClipContent::Audio { mix, .. } = &back_clip.content else {
            panic!("not an audio clip");
        };
        assert_eq!(mix.volume.to_bits(), value.to_bits(), "{value}");
        assert_eq!(back.to_json_string().unwrap(), text);
    }
}

#[test]
fn a_nan_or_infinite_number_is_refused_when_writing() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut project = rich_project();
        let sequence = project.sequences.values_mut().next().unwrap();
        let clip = sequence.clips.get_mut(&clip_id(1)).unwrap();
        clip.content = ClipContent::Visual {
            media: media_id(1),
            look: Look {
                opacity: bad,
                ..Look::default()
            },
        };
        let error = project.to_json_string().unwrap_err();
        assert!(matches!(error, ProjectJsonError::Write(_)), "{error}");
        assert!(error.to_string().contains("cannot be stored"), "{error}");
    }
}

// ---------------------------------------------------------------------------------------------------------
// The ADR 0004 example
// ---------------------------------------------------------------------------------------------------------

#[test]
fn the_adr0004_example_loads() {
    let project = Project::from_json_str(ADR0004_EXAMPLE).unwrap();
    assert_eq!(project.name, "cat meme");

    let media = &project.media[&"8c1f2a9e04b7d3a1".parse().unwrap()];
    assert_eq!(media.path.as_str(), "media/PXL_20261130_101500.mp4");
    assert_eq!(media.kind, MediaKind::Video);
    assert_eq!(media.fingerprint.size, 48_213_377);
    assert_eq!(media.probe.duration, Some(secs("14.957")));
    let video = media.probe.video.as_ref().unwrap();
    assert_eq!((video.width, video.height, video.rotation), (1080, 1920, 0));
    assert_eq!(video.time_base, Rational::new(1, 90000));
    assert!(video.variable_rate);
    assert_eq!(media.probe.audio.len(), 1);

    let sequence = project.sequences.values().next().unwrap();
    assert_eq!(
        sequence.settings.frame_rate,
        FrameRate::from_integer(30).unwrap()
    );
    assert_eq!(sequence.clips.len(), 4);
    let first = &sequence.clips[&"c3f2e5d4071a2839".parse().unwrap()];
    assert_eq!(first.start, Time::ZERO);
    assert_eq!(first.duration, secs("3"));
    assert_eq!(first.link, Some("d4a3f6e5182b3940".parse().unwrap()));
    assert_eq!(
        first.timing,
        Timing::Play {
            source_in: secs("2.5"),
            speed: Speed::default(),
            repeat: None
        }
    );
    assert_eq!(first.content, visual(0x8c1f_2a9e_04b7_d3a1));
}

#[test]
fn the_adr0004_example_saves_stably() {
    let project = Project::from_json_str(ADR0004_EXAMPLE).unwrap();
    let saved = project.to_json_string().unwrap();
    let reloaded = Project::from_json_str(&saved).unwrap();
    assert_eq!(reloaded, project);
    assert_eq!(reloaded.to_json_string().unwrap(), saved);
    // "rotation": 0 is a default, so it is left out when written back.
    assert!(!saved.contains("rotation"));
}

// ---------------------------------------------------------------------------------------------------------
// Strict reading
// ---------------------------------------------------------------------------------------------------------

/// Replaces the first `from` in the ADR 0004 example with `to`, checks that it was there.
fn edited_example(from: &str, to: &str) -> String {
    assert!(
        ADR0004_EXAMPLE.contains(from),
        "{from:?} not in the example"
    );
    ADR0004_EXAMPLE.replacen(from, to, 1)
}

#[test]
fn a_typo_in_a_field_name_fails_with_the_line_number() {
    // ADR 0004's own example of a typo: "fadein" instead of "fade_in".
    let text = edited_example(
        "\"duration\": \"3\",",
        "\"duration\": \"3\",\n          \"fades\": { \"fadein\": \"1\" },",
    );
    let error = read_error(&text);
    let expected_line = line_of(&text, "fadein");
    assert_eq!(error.line(), Some(expected_line), "{error}");
    let message = error.to_string();
    assert!(message.contains("fadein"), "{message}");
    assert!(
        message.contains(&format!("line {expected_line}")),
        "{message}"
    );
}

#[test]
fn typos_are_refused_at_every_level() {
    let cases = [
        // (text to replace, replacement, a word the error must mention)
        ("\"name\": \"cat meme\"", "\"nmae\": \"cat meme\"", "nmae"),
        ("\"kind\": \"video\"", "\"kind\": \"vidoe\"", "vidoe"),
        ("\"rotation\": 0", "\"rotaton\": 0", "rotaton"),
        (
            "\"sample_rate\": 48000 }",
            "\"samplerate\": 48000 }",
            "samplerate",
        ),
        (
            "{ \"id\": \"a1d0c3b2e5f40617\" }",
            "{ \"id\": \"a1d0c3b2e5f40617\", \"muted\": true }",
            "muted",
        ),
        ("\"start\": \"5\"", "\"strat\": \"5\"", "strat"),
        ("\"type\": \"visual\"", "\"type\": \"visaul\"", "visaul"),
        ("\"type\": \"play\"", "\"type\": \"pause\"", "pause"),
        (
            "\"source_in\": \"2.5\" }",
            "\"source_in\": \"2.5\", \"sped\": {} }",
            "sped",
        ),
        (
            "\"media\": \"8c1f2a9e04b7d3a1\" }",
            "\"media\": \"8c1f2a9e04b7d3a1\", \"look\": { \"opactiy\": 0.5 } }",
            "opactiy",
        ),
    ];
    for (from, to, word) in cases {
        let text = edited_example(from, to);
        let error = read_error(&text);
        let message = error.to_string();
        assert!(message.contains(word), "{from} -> {to}: {message}");
        assert!(
            error.line().is_some(),
            "{from} -> {to}: no line in {message}"
        );
    }
}

/// Serde reads a `"type"` object as a whole before looking at its fields, so an error inside one is reported
/// just after it. `timing` is the clip's last field, so here that is the clip's closing brace, one line
/// further down.
#[test]
fn errors_inside_tagged_objects_point_to_the_end_of_the_enclosing_object() {
    let text = edited_example(
        "\"source_in\": \"2.5\" }",
        "\"source_in\": \"2.5\", \"speed\": { \"rate\": \"0\" } }",
    );
    let error = read_error(&text);
    assert!(error.to_string().contains("greater than 0"), "{error}");
    assert_eq!(
        error.line(),
        Some(line_of(&text, "\"rate\": \"0\"") + 1),
        "{error}"
    );
}

#[test]
fn a_negative_or_zero_speed_is_refused() {
    for rate in ["0", "-1", "-1/2", "0/5"] {
        let text = edited_example(
            "\"source_in\": \"8\" }",
            &format!("\"source_in\": \"8\", \"speed\": {{ \"rate\": \"{rate}\" }} }}"),
        );
        let error = read_error(&text);
        assert!(error.line().is_some(), "{rate}: {error}");
    }
}

#[test]
fn another_format_or_version_is_refused() {
    let error = read_error(&edited_example("cutthisshitout-project", "some-other-app"));
    assert!(error.to_string().contains("some-other-app"), "{error}");
    assert_eq!(error.line(), Some(2));

    let error = read_error(&edited_example("\"version\": 1", "\"version\": 2"));
    assert!(error.to_string().contains("format version 2"), "{error}");
    assert_eq!(error.line(), Some(3));

    let error = read_error(&edited_example(
        "  \"format\": \"cutthisshitout-project\",\n",
        "",
    ));
    assert!(error.to_string().contains("format"), "{error}");
}

#[test]
fn a_missing_required_field_is_refused() {
    let error = read_error(&edited_example("\"time_base\": \"1/90000\", ", ""));
    assert!(error.to_string().contains("time_base"), "{error}");
    assert!(error.line().is_some());
}

#[test]
fn two_items_with_the_same_id_are_refused() {
    // The second video clip gets the id of the first one.
    let text = edited_example(
        "\"id\": \"f6c5b8a73a4d5b62\"",
        "\"id\": \"c3f2e5d4071a2839\"",
    );
    let error = read_error(&text);
    let message = error.to_string();
    assert!(
        message.contains("clip") && message.contains("c3f2e5d4071a2839"),
        "{message}"
    );
    assert!(error.line().is_some(), "{message}");

    let doubled_media = {
        let start = ADR0004_EXAMPLE.find("    {\n      \"id\": \"8c1f").unwrap();
        let end = ADR0004_EXAMPLE[start..].find("\n    }\n").unwrap() + start + 6;
        let item = &ADR0004_EXAMPLE[start..end];
        ADR0004_EXAMPLE.replacen(item, &format!("{item},\n{item}"), 1)
    };
    let error = read_error(&doubled_media);
    assert!(error.to_string().contains("media"), "{error}");
    assert!(error.line().is_some());
}

#[test]
fn an_effect_is_refused_because_none_exist_yet() {
    let text = edited_example(
        "\"source_in\": \"8\" }",
        "\"source_in\": \"8\" },\n          \"effects\": [ { \"type\": \"blur\" } ]",
    );
    let error = read_error(&text);
    assert!(error.to_string().contains("blur"), "{error}");
}

#[test]
fn a_badly_written_quick_hash_is_refused() {
    let good = "5e0c41d2a7b39f186e2d04c7a95b13f8e06d2c4a7f91b35e8d0c6a2f4b97e13d";
    for bad in [
        "5e0c41d2a7…",
        "5E0C41D2A7B39F186E2D04C7A95B13F8E06D2C4A7F91B35E8D0C6A2F4B97E13D",
        "5e0c41d2a7b39f186e2d04c7a95b13f8e06d2c4a7f91b35e8d0c6a2f4b97e13",
        "5e0c41d2a7b39f186e2d04c7a95b13f8e06d2c4a7f91b35e8d0c6a2f4b97e13dd",
        "xe0c41d2a7b39f186e2d04c7a95b13f8e06d2c4a7f91b35e8d0c6a2f4b97e13d",
    ] {
        let error = read_error(&edited_example(good, bad));
        assert!(error.to_string().contains("quick hash"), "{bad}: {error}");
        assert!(bad.parse::<QuickHash>().is_err());
    }
    let hash: QuickHash = good.parse().unwrap();
    assert_eq!(hash.to_string(), good);
}

#[test]
fn inexact_times_are_rounded_with_a_warning() {
    let text = edited_example("\"source_in\": \"8\"", "\"source_in\": \"1/11\"");
    let (result, warnings) = collect_rounding_warnings(|| Project::from_json_str(&text));
    assert!(result.is_ok());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

// ---------------------------------------------------------------------------------------------------------
// Ordering
// ---------------------------------------------------------------------------------------------------------

/// Builds the same project, inserting media and clips in the given order.
fn project_inserted_in_order(media_order: &[usize], clip_order: &[usize]) -> Project {
    // Paths sort the other way round from ids.
    let media = [
        video_media(1, "media/c.mp4"),
        video_media(2, "media/b.mp4"),
        video_media(3, "media/a (2).mp4"),
        video_media(4, "media/a.mp4"),
    ];
    // Ids sort the other way round from the expected file order (V1, V2, then A1; each by start, then id).
    let clips = [
        plain_clip(90, 11, "0", "1", visual(1)),  // V1 at 0
        plain_clip(80, 11, "1", "1", visual(1)),  // V1 at 1
        plain_clip(75, 11, "1", "1", visual(1)), // V1 at 1 (same start; only for ordering, not valid)
        plain_clip(70, 12, "0", "5", visual(2)), // V2 at 0
        plain_clip(60, 13, "0", "1", audio(1)),  // A1 at 0
        plain_clip(50, 13, "2.5", "1", audio(1)), // A1 at 2.5
        plain_clip(40, 99, "0", "1", audio(1)),  // on a track that doesn't exist: last
    ];
    let mut project = Project::new("order");
    for &i in media_order {
        project.media.insert(media[i].id, media[i].clone());
    }
    // V1 = track 11, V2 = track 12, A1 = track 13.
    let mut sequence = empty_sequence(1, &[11, 12], &[13]);
    for &i in clip_order {
        sequence.clips.insert(clips[i].id, clips[i].clone());
    }
    project.sequences.insert(sequence.id, sequence);
    project
}

#[test]
fn ordering_does_not_depend_on_insertion_order() {
    let forward = project_inserted_in_order(&[0, 1, 2, 3], &[0, 1, 2, 3, 4, 5, 6]);
    let backward = project_inserted_in_order(&[3, 2, 1, 0], &[6, 5, 4, 3, 2, 1, 0]);
    let shuffled = project_inserted_in_order(&[2, 0, 3, 1], &[3, 6, 0, 5, 2, 4, 1]);
    let text = forward.to_json_string().unwrap();
    assert_eq!(backward.to_json_string().unwrap(), text);
    assert_eq!(shuffled.to_json_string().unwrap(), text);
}

#[test]
fn media_is_written_sorted_by_path() {
    let text = project_inserted_in_order(&[0, 1, 2, 3], &[])
        .to_json_string()
        .unwrap();
    let positions: Vec<usize> = [
        "media/a (2).mp4",
        "media/a.mp4",
        "media/b.mp4",
        "media/c.mp4",
    ]
    .iter()
    .map(|path| text.find(&format!("\"path\": \"{path}\"")).unwrap())
    .collect();
    assert!(positions.is_sorted(), "{positions:?}");
}

#[test]
fn clips_are_written_by_track_kind_then_track_index_then_start_then_id() {
    let mut project = project_inserted_in_order(&[0], &[0, 1, 2, 3, 4, 5, 6]);
    // Make V2 the track with the smaller id, so track order and id order differ.
    let sequence = project.sequences.values_mut().next().unwrap();
    sequence.video_tracks.reverse(); // now V1 = track 12, V2 = track 11
    let text = project.to_json_string().unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let order: Vec<&str> = json["sequences"][0]["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|clip| clip["id"].as_str().unwrap())
        .collect();
    // V1 (track 12): 70. V2 (track 11): 90 at 0, then 75 and 80 at 1 (same start: by id). A1: 60, 50.
    // Then the clip on the missing track.
    let expected: Vec<String> = [70, 90, 75, 80, 60, 50, 40]
        .iter()
        .map(|&n| clip_id(n).to_string())
        .collect();
    assert_eq!(order, expected);
}

#[test]
fn transitions_are_written_only_when_there_are_some() {
    let project = rich_project();
    let text = project.to_json_string().unwrap();
    assert!(text.contains("\"transitions\": ["));
    assert!(text.contains("\"type\": \"dip_to_black\""));
}

#[test]
fn enums_use_the_documented_shapes() {
    let text = rich_project().to_json_string().unwrap();
    for shape in [
        "\"kind\": \"animated_image\"",
        "\"kind\": \"image\"",
        "\"kind\": \"audio\"",
        "\"image_sequence\": {",
        "\"type\": \"freeze\"",
        "\"type\": \"text\"",
        "\"mode\": \"boomerang\"",
        "\"type\": \"shake\"",
        "\"type\": \"zoom_in\"",
        "\"rate\": \"1/2\"",
        "\"duration\": \"1001/30000\"",
    ] {
        assert!(text.contains(shape), "{shape} not in:\n{text}");
    }
}

// ---------------------------------------------------------------------------------------------------------
// Nothing is written that cannot be read back
// ---------------------------------------------------------------------------------------------------------

/// Sets the speed of clip 1 in the rich project and tries to write it.
fn write_with_speed(rate: Rational) -> Result<String, ProjectJsonError> {
    let mut project = rich_project();
    let sequence = project.sequences.values_mut().next().unwrap();
    let clip = sequence.clips.get_mut(&clip_id(1)).unwrap();
    clip.timing = Timing::Play {
        source_in: Time::ZERO,
        speed: Speed {
            rate,
            reverse: false,
        },
        repeat: None,
    };
    project.to_json_string()
}

#[test]
fn writing_a_speed_of_zero_or_less_fails() {
    for rate in [
        Rational::from_integer(0),
        Rational::new(-1, 2),
        Rational::new_raw(1, 0),
        Rational::new_raw(2, 0), // must not panic in the "is it the default speed?" check
        Rational::new_raw(1, -2),
    ] {
        let error = write_with_speed(rate).unwrap_err();
        assert!(
            matches!(error, ProjectJsonError::Write(_)),
            "{rate:?}: {error}"
        );
        assert!(error.to_string().contains("greater than 0"), "{error}");
    }
    // Unreduced but positive values are fine and written reduced.
    let text = write_with_speed(Rational::new_raw(2, 4)).unwrap();
    assert!(text.contains("\"rate\": \"1/2\""));
    let text = write_with_speed(Rational::new_raw(-2, -4)).unwrap();
    assert!(text.contains("\"rate\": \"1/2\""));
}

#[test]
fn writing_a_bad_time_base_fails() {
    for time_base in [
        Rational::from_integer(0),
        Rational::new(-1, 90000),
        Rational::new_raw(1, 0),
    ] {
        let mut project = rich_project();
        let media = project.media.get_mut(&media_id(1)).unwrap();
        media.probe.video.as_mut().unwrap().time_base = time_base;
        let error = project.to_json_string().unwrap_err();
        assert!(
            matches!(error, ProjectJsonError::Write(_)),
            "{time_base:?}: {error}"
        );
        assert!(error.to_string().contains("greater than 0"), "{error}");
    }
}

#[test]
fn a_bad_time_base_is_refused_when_reading() {
    for bad in ["0", "-1/90000", "1/0", "0/7"] {
        let text = edited_example(
            "\"time_base\": \"1/90000\"",
            &format!("\"time_base\": \"{bad}\""),
        );
        let error = read_error(&text);
        assert_eq!(
            error.line(),
            Some(line_of(&text, "time_base")),
            "{bad}: {error}"
        );
    }
}

#[test]
fn a_number_too_large_for_f32_is_refused_when_reading() {
    let cases = [
        ("\"look\": { \"opacity\": 1e39 }", "visual"),
        (
            "\"look\": { \"transform\": { \"scale\": -1e39 } }",
            "visual",
        ),
        ("\"look\": { \"crop\": { \"left\": 1e300 } }", "visual"),
        ("\"mix\": { \"volume\": 1e39 }", "audio"),
    ];
    for (field, kind) in cases {
        let from = format!("{{ \"type\": \"{kind}\", \"media\": \"8c1f2a9e04b7d3a1\" }}");
        let to = format!("{{ \"type\": \"{kind}\", \"media\": \"8c1f2a9e04b7d3a1\", {field} }}");
        let text = edited_example(&from, &to);
        let error = read_error(&text);
        assert!(error.to_string().contains("too large"), "{field}: {error}");
        // Inside the "type" object `content`, so the error points just after it: on the same line here.
        assert_eq!(
            error.line(),
            Some(line_of(&text, field)),
            "{field}: {error}"
        );
    }
    // The largest f32 itself is fine.
    let text = edited_example(
        "{ \"type\": \"visual\", \"media\": \"8c1f2a9e04b7d3a1\" }",
        "{ \"type\": \"visual\", \"media\": \"8c1f2a9e04b7d3a1\", \"look\": { \"opacity\": 3.4028235e38 } }",
    );
    let project = Project::from_json_str(&text).unwrap();
    assert!(project.to_json_string().is_ok());
}

// ---------------------------------------------------------------------------------------------------------
// The path migrations will use, and the ADR text itself
// ---------------------------------------------------------------------------------------------------------

#[test]
fn the_adr0004_example_loads_through_a_json_value() {
    let value: serde_json::Value = serde_json::from_str(ADR0004_EXAMPLE).unwrap();
    let project: Project = serde_json::from_value(value).unwrap();
    assert_eq!(project, Project::from_json_str(ADR0004_EXAMPLE).unwrap());

    // The same typo is refused on this path too, but without a line number (documented on from_json_str).
    let text = edited_example("\"start\": \"5\"", "\"strat\": \"5\"");
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    let error = serde_json::from_value::<Project>(value).unwrap_err();
    assert!(error.to_string().contains("strat"), "{error}");
    assert_eq!(error.line(), 0);
}

#[test]
fn the_example_in_the_adr_text_loads_as_written() {
    let adr = include_str!("../../../docs/adr/0004-project-folder-and-file-format.md");
    let start = adr.find("A shortened example").unwrap();
    let json_start = adr[start..].find("```json\n").unwrap() + start + "```json\n".len();
    let json_end = adr[json_start..].find("\n```").unwrap() + json_start;
    let project = Project::from_json_str(&adr[json_start..json_end]).unwrap();
    assert_eq!(project.name, "cat meme");
    assert_eq!(project.sequences.values().next().unwrap().clips.len(), 1);
}
