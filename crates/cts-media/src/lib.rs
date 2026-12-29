//! Media access via FFmpeg (ADR 0002): probing files, the shared timestamp conversion and the frame index.
//!
//! This is the only crate that uses `ffmpeg-next`. Everything it hands out uses our own types
//! ([`MediaInfo`], [`FrameIndex`], `cts_core::time::Time`), so the rest of the workspace never sees FFmpeg.
//!
//! - [`time`]: [`pts_to_time`], the one conversion from FFmpeg timestamps to [`Time`](cts_core::time::Time).
//! - [`probe`]: [`probe()`](probe::probe) reads the facts of a file (streams, duration, rotation, ...).
//! - [`index`]: [`FrameIndex`], the timestamp of every frame, for frame-exact lookups and seeking.
//! - [`jpeg`]: small pictures in memory to JPEG and back, for the thumbnail cache.

pub mod audio;
pub mod index;
pub mod jpeg;
pub mod probe;
pub mod time;
pub mod video;

mod error;
mod input;
mod raw;
mod scale;
mod vaapi;

pub use audio::AudioDecoder;
pub use error::MediaError;
pub use index::{FrameEntry, FrameIndex, Keyframe};
pub use probe::{AudioInfo, MediaInfo, MediaKind, VideoInfo, probe};
pub use time::pts_to_time;
pub use video::{DecodedFrame, FrameFormat, VideoDecoder, VideoOptions};
