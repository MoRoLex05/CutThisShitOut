//! The error type of the media layer.

use std::io;
use std::path::PathBuf;

use cts_core::time::TimeError;

/// Everything that can go wrong while reading media files or frame index files.
///
/// FFmpeg's own error values are turned into text (`message`), so no FFmpeg type appears in the public API
/// (ADR 0002: nothing outside `cts-media` deals with `ffmpeg-next`).
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// The file system refused: the file is missing, unreadable, or could not be written.
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// FFmpeg needs file names as UTF-8 text.
    #[error("{path}: the file name is not valid UTF-8, which FFmpeg cannot open")]
    NonUtf8Path { path: PathBuf },

    /// FFmpeg could not open the file, for example because it is not a media file.
    #[error("FFmpeg cannot open {path}: {message}")]
    Open { path: PathBuf, message: String },

    /// FFmpeg failed while reading packets from an opened file.
    #[error("FFmpeg failed while reading {path}: {message}")]
    Read { path: PathBuf, message: String },

    /// The file opened, but it contains neither video nor audio.
    #[error("{path} contains no video or audio stream")]
    NoMediaStreams { path: PathBuf },

    /// The stream number does not exist in the file.
    #[error("{path} has no stream number {stream}")]
    NoSuchStream { path: PathBuf, stream: usize },

    /// A frame index was requested for a stream that is not video.
    #[error("stream {stream} of {path} is not a video stream")]
    NotVideo { path: PathBuf, stream: usize },

    /// An audio decoder was requested for a stream that is not audio.
    #[error("stream {stream} of {path} is not an audio stream")]
    NotAudio { path: PathBuf, stream: usize },

    /// FFmpeg failed to decode or resample an audio stream, or the stream has a channel layout we don't
    /// support.
    #[error("cannot decode the audio of {path}: {message}")]
    AudioDecode { path: PathBuf, message: String },

    /// A time base that is zero, negative or has a zero denominator.
    #[error("invalid time base {num}/{den}: it must be a positive fraction")]
    InvalidTimeBase { num: i64, den: i64 },

    /// FFmpeg's "no timestamp" marker was passed where a real timestamp was needed.
    #[error("missing timestamp (FFmpeg's AV_NOPTS_VALUE) where a real timestamp was needed")]
    MissingTimestamp,

    /// Most or many frames of a video have no timestamp, as in AVI with H.264 or with frames stored out of order.
    #[error(
        "{path} doesn't say when its frames are shown (common for AVI files); convert it to MP4 or MKV first"
    )]
    NoTimestamps { path: PathBuf },

    /// A timestamp lies outside the range a `Time` can hold (about ±420 days).
    #[error("timestamp {pts} in time base {time_base} s cannot be converted to a time: {source}")]
    Timestamp {
        pts: i64,
        time_base: String,
        #[source]
        source: TimeError,
    },

    /// Other time maths failed (for example a duration that overflows).
    #[error(transparent)]
    Time(#[from] TimeError),

    /// A frame index file is damaged, from another program or from a newer version. Rebuild the index.
    #[error("frame index file {path} cannot be used: {reason}")]
    BadIndexFile { path: PathBuf, reason: String },

    /// The caller asked to stop (see [`crate::index::FrameIndex::build_cancellable`]).
    #[error("cancelled")]
    Cancelled,

    /// The file has no picture stream to decode (for example an audio file).
    #[error("{path} contains no video stream")]
    NoVideoStream { path: PathBuf },

    /// Decoding or converting a video frame failed, or the decoder could not produce the frame the frame
    /// index promises.
    #[error("cannot decode video of {path}: {message}")]
    VideoDecode { path: PathBuf, message: String },

    /// Packing or unpacking a small picture failed (see [`crate::jpeg`]).
    #[error("JPEG: {message}")]
    Jpeg { message: String },
}
