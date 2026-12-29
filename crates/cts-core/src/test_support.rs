//! Plain model values for tests and examples. Only built for this crate's own unit tests and with the
//! `test-support` feature, which other targets switch on through dev-dependencies.
//!
//! Each function fills every field with a neutral value. Set the fields a test cares about with struct update
//! syntax, so a new model field only needs a default here:
//!
//! ```
//! # use cts_core::id::{ClipId, LinkId, MediaId, TrackId};
//! # use cts_core::model::Clip;
//! # use cts_core::test_support::{clip, visual};
//! # use cts_core::time::Time;
//! let linked = Clip {
//!     link: Some(LinkId::from_u64(1)),
//!     ..clip(
//!         ClipId::from_u64(1),
//!         TrackId::from_u64(1),
//!         Time::ZERO,
//!         Time::from_ticks(10),
//!         visual(MediaId::from_u64(1)),
//!     )
//! };
//! ```

use crate::id::{ClipId, MediaId, TrackId};
use crate::model::{
    Clip, ClipContent, Color, Fades, Fingerprint, Look, MediaKind, MediaSource, Mix, Probe,
    QuickHash, RelPath, SequenceSettings, Speed, TextSpec, Timing,
};
use crate::time::{FrameRate, Time};

/// An unlinked clip that plays its content from the start at normal speed, without fades or effects.
pub fn clip(id: ClipId, track: TrackId, start: Time, duration: Time, content: ClipContent) -> Clip {
    Clip {
        id,
        track,
        start,
        duration,
        link: None,
        content,
        timing: play(Time::ZERO),
        fades: Fades::default(),
        effects: Vec::new(),
    }
}

/// Normal speed, forwards, no repeat, starting at `source_in`.
pub fn play(source_in: Time) -> Timing {
    Timing::Play {
        source_in,
        speed: Speed::default(),
        repeat: None,
    }
}

/// The untouched picture of `media`.
pub fn visual(media: MediaId) -> ClipContent {
    ClipContent::Visual {
        media,
        look: Look::default(),
    }
}

/// The first audio stream of `media`, unchanged.
pub fn audio(media: MediaId) -> ClipContent {
    ClipContent::Audio {
        media,
        stream: 0,
        mix: Mix::default(),
    }
}

/// A text clip's content.
pub fn text(words: &str) -> ClipContent {
    ClipContent::Text {
        text: TextSpec {
            content: words.to_owned(),
        },
        look: Look::default(),
    }
}

/// A media source with nothing probed. Name, path (`media/<n>`) and fingerprint size follow the id's number
/// `n`, so two ids give two different sources.
pub fn media(id: MediaId, kind: MediaKind) -> MediaSource {
    let n = id.as_u64();
    MediaSource {
        id,
        name: n.to_string(),
        path: RelPath::new(format!("media/{n}")),
        imported_from: None,
        fingerprint: Fingerprint {
            size: n,
            quick_hash: QuickHash::from_bytes([1; 32]),
        },
        kind,
        probe: Probe::default(),
    }
}

/// A canvas of `width` x `height` at 30 fps, 48 kHz, black background.
pub fn settings(width: u32, height: u32) -> SequenceSettings {
    SequenceSettings {
        width,
        height,
        frame_rate: FrameRate::from_integer(30).expect("30 fps is a valid frame rate"),
        sample_rate: 48_000,
        background: Color::default(),
    }
}
