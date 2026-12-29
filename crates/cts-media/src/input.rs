//! Opening a file with FFmpeg's demuxer. Shared by the probe, the frame index and the decoders.

use std::fs;
use std::path::Path;
use std::sync::Once;

use cts_core::time::Time;
use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::stream::Disposition;
use ffmpeg_next::media::Type as Medium;

use crate::MediaError;
use crate::time::{known_timestamp, pts_to_time, time_base_from_ffmpeg};

/// Initialises FFmpeg once per process. Safe to call from any thread, any number of times.
fn ensure_init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Only registers devices on current FFmpeg versions; it cannot fail in a way that matters to us.
        let _ = ffmpeg::init();
    });
}

/// Opens `path` for demuxing and returns the open file plus its size in bytes.
///
/// The file is first looked up with the normal file system calls, so a missing or unreadable file gives a
/// clear [`MediaError::Io`] instead of an FFmpeg message.
pub(crate) fn open_input(path: &Path) -> Result<(ffmpeg::format::context::Input, u64), MediaError> {
    ensure_init();
    let metadata = fs::metadata(path).map_err(|source| MediaError::Io {
        path: path.to_owned(),
        source,
    })?;
    let url = ffmpeg_url(path)?;
    let input = ffmpeg::format::input(&url).map_err(|err| MediaError::Open {
        path: path.to_owned(),
        message: err.to_string(),
    })?;
    Ok((input, metadata.len()))
}

/// Where the file starts, as a timestamp of its streams: this moment is **source time 0** everywhere in the
/// workspace. A stream timestamp becomes a source time by [`pts_to_time`] minus this value.
///
/// MPEG-TS files start at 1.4 s or, cut from a broadcast, hours in. There is one value for the whole file (the
/// earliest start of its picture and audio streams), never one per stream, so sound and picture keep their
/// offset. It is 0 when a stream starts at or before 0: the negative timestamps of encoder priming and MP4 edit
/// lists are not a place to start.
pub(crate) fn file_start(input: &ffmpeg::format::context::Input) -> Result<Time, MediaError> {
    let mut earliest: Option<Time> = None;
    for stream in input.streams() {
        let is_media = match stream.parameters().medium() {
            Medium::Audio => true,
            Medium::Video => !stream.disposition().contains(Disposition::ATTACHED_PIC),
            _ => false,
        };
        if !is_media {
            continue;
        }
        if let Some(pts) = known_timestamp(stream.start_time()) {
            let start = pts_to_time(pts, time_base_from_ffmpeg(stream.time_base())?)?;
            earliest = Some(earliest.map_or(start, |old| old.min(start)));
        }
    }
    Ok(earliest.unwrap_or(Time::ZERO).max(Time::ZERO))
}

/// The text FFmpeg gets for a file path: `file:` plus the absolute path.
///
/// Two reasons:
/// - FFmpeg reads text before a `:` as a protocol name, so a relative path like `clip:1.mp4` would not be
///   opened as a file. With the explicit `file:` prefix every path is a plain file.
/// - `ffmpeg-next` panics on paths that are not UTF-8. We check first and return an error instead.
fn ffmpeg_url(path: &Path) -> Result<String, MediaError> {
    let absolute = std::path::absolute(path).map_err(|source| MediaError::Io {
        path: path.to_owned(),
        source,
    })?;
    match absolute.to_str() {
        Some(text) => Ok(format!("file:{text}")),
        None => Err(MediaError::NonUtf8Path {
            path: path.to_owned(),
        }),
    }
}
