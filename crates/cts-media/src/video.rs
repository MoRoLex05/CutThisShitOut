//! The video decoder: frame-exact seeking and sequential decoding of one file's picture stream (ADR 0002
//! "Frame-accurate seeking with VFR", ADR 0003 "Frame display").
//!
//! - [`VideoDecoder::seek_to`] returns exactly the frame showing at a time: the frame index names it ([`FrameIndex::frame_at`]), the demuxer jumps to the keyframe before it, and the decoder
//!   decodes forward, dropping frames until that one arrives. Frames that are dropped are never copied off
//!   the GPU nor converted; only the target is.
//! - [`VideoDecoder::next_frame`] continues in presentation order from the last returned frame.
//! - Every [`DecodedFrame`] comes out **upright** (mirroring and rotation applied), scaled to fit
//!   [`VideoOptions::max_size`], as NV12 or RGBA in one tightly packed buffer.
//! - **Hardware decoding** (VAAPI) is used for H.264 and 8-bit HEVC (and whatever else the GPU offers) when
//!   [`VideoOptions::hardware`] is set, a device exists and the environment variable
//!   [`DISABLE_VAAPI_VARIABLE`] is not set. Everything else, and every hardware failure, falls back to
//!   software decoding with at most [`SOFTWARE_THREADS`] threads. [`VideoDecoder::decode_path`] says which
//!   one is in use and why; [`DecodedFrame::was_hw`] says it per frame.
//! - **Small animations and still pictures** (GIF, animated WebP, APNG, PNG, ...) are decoded completely on
//!   first use and kept in memory, as long as they need at most [`ANIMATION_MEMORY_LIMIT`] bytes (see
//!   [`VideoDecoder::set_animation_memory_limit`]). Seeking in
//!   them is then a lookup. Larger ones are decoded like video; the animated WebP demuxer can't seek, so the
//!   decoder reopens the file and decodes from the start instead.
//!
//! A decoder is meant to live on one worker thread at a time (it is `Send`, not `Sync`). Nothing here
//! blocks on other threads; every call does a bounded amount of decoding work.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use cts_core::time::Time;
use ffmpeg_next as ffmpeg;

use crate::MediaError;
use crate::index::FrameIndex;
use crate::input::open_input;
use crate::probe::{ColourInfo, MediaKind, VideoInfo, probe};
use crate::scale::{FrameConverter, Orientation};
use crate::vaapi::{self, VaapiDevice};

/// Set this environment variable (to anything but `0` or an empty value) to turn hardware decoding off for
/// the whole process, for example to check a suspected GPU driver problem: `CTS_DISABLE_VAAPI=1`.
pub const DISABLE_VAAPI_VARIABLE: &str = "CTS_DISABLE_VAAPI";

/// The most threads a software decoder uses (ADR 0003: the laptop has two cores, shared with the UI, audio
/// and a possible export).
pub const SOFTWARE_THREADS: usize = 2;

/// Animations and stills whose converted frames together need at most this many bytes are kept in memory
/// completely (64 MiB: for example 290 frames of 320×180 RGBA). The default of
/// [`VideoDecoder::set_animation_memory_limit`].
pub const ANIMATION_MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// How many keyframes earlier a seek tries before it decodes from the start of the file instead. Open GOPs
/// need one; more only happens with damaged or unusual files.
const MAX_KEYFRAME_RETRIES: u32 = 3;

/// The decoder is opened again after this many GPU frames that were dropped without being copied to RAM.
/// Intel's iHD driver loses track after roughly 540 of them: the next copy then fails ("Failed to sync
/// surface"), which would end hardware decoding for good. Seeking reaches that within a minute of scrubbing.
const MAX_DROPPED_GPU_FRAMES: u32 = 400;

/// How many damaged packets in a row are skipped before reading fails (FFmpeg can resync after one).
const MAX_INVALID_PACKETS_IN_A_ROW: u32 = 100;

/// Options for [`VideoDecoder::open`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoOptions {
    /// Try VAAPI hardware decoding. Falls back to software automatically when that isn't possible.
    pub hardware: bool,
    /// Largest size `(width, height)` of the frames handed out, measured upright (after rotation). Frames are
    /// scaled down to fit, keeping their aspect ratio, and never scaled up. [`VideoOptions::FULL_SIZE`]
    /// means no limit.
    pub max_size: (u32, u32),
}

impl VideoOptions {
    /// A `max_size` that never scales.
    pub const FULL_SIZE: (u32, u32) = (u32::MAX, u32::MAX);
}

impl Default for VideoOptions {
    /// Hardware decoding on, full size.
    fn default() -> VideoOptions {
        VideoOptions {
            hardware: true,
            max_size: VideoOptions::FULL_SIZE,
        }
    }
}

/// How the pixels of a [`DecodedFrame`] are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameFormat {
    /// Two planes: Y (one byte per pixel), then interleaved U and V (one byte pair per 2×2 pixels). Width and
    /// height are even. GTK: `MemoryFormat::G8B8r8420` with the frame's colour description.
    Nv12,
    /// One plane, 4 bytes per pixel: red, green, blue, alpha. Alpha is **not** premultiplied.
    /// GTK: `MemoryFormat::R8g8b8a8`.
    Rgba,
}

/// Where one plane of a [`DecodedFrame`] lies in [`DecodedFrame::data`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plane {
    /// Byte position of the plane's first row.
    pub offset: usize,
    /// Bytes from the start of one row to the next. Rows are tightly packed (no padding).
    pub stride: usize,
    /// Number of rows.
    pub rows: usize,
}

/// One decoded frame, in RAM, upright and scaled. See [`VideoDecoder`].
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedFrame {
    /// When the frame starts showing, in source time (0 = start of the file).
    pub time: Time,
    /// The frame's presentation timestamp in the stream's time base (a key for frame caches).
    pub pts: i64,
    /// Width in pixels as shown (after rotation and scaling).
    pub width: u32,
    /// Height in pixels as shown (after rotation and scaling).
    pub height: u32,
    pub format: FrameFormat,
    /// Where each plane lies in `data`: two planes for NV12, one for RGBA.
    pub planes: Vec<Plane>,
    /// All planes, one after the other.
    pub data: Vec<u8>,
    /// Colour description of the pixels, with unspecified values replaced by the usual defaults (BT.709 for
    /// HD video, BT.601 for SD, sRGB transfer for RGBA pictures). For preview textures, ADR 0003 replaces
    /// the transfer of SDR video by sRGB; that is the presenter's job.
    pub colour: ColourInfo,
    /// The frame was decoded by the GPU (VAAPI).
    pub was_hw: bool,
}

impl DecodedFrame {
    /// The bytes of plane `number` (0 = Y or RGBA, 1 = UV). Panics if the plane doesn't exist.
    pub fn plane(&self, number: usize) -> &[u8] {
        let plane = self.planes[number];
        &self.data[plane.offset..plane.offset + plane.stride * plane.rows]
    }
}

/// Why a decoder runs in software.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoftwareReason {
    /// [`VideoOptions::hardware`] was false.
    NotRequested,
    /// The environment variable [`DISABLE_VAAPI_VARIABLE`] is set.
    DisabledByEnvironment,
    /// No VAAPI device could be opened (no GPU driver, no render node, no permission).
    NoDevice,
    /// FFmpeg's decoder for this codec can't use VAAPI at all (GIF, PNG, WebP, ...).
    CodecNotSupported,
    /// The GPU doesn't support this stream's profile (for example 10-bit HEVC or 4:4:4 H.264 on older
    /// chips); FFmpeg switched to software by itself.
    GpuRefusedStream,
    /// Hardware decoding failed while running; the decoder reopened the file in software. The text is
    /// FFmpeg's error.
    HardwareFailed(String),
}

impl fmt::Display for SoftwareReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SoftwareReason::NotRequested => write!(f, "hardware decoding was not requested"),
            SoftwareReason::DisabledByEnvironment => {
                write!(
                    f,
                    "hardware decoding is disabled by {DISABLE_VAAPI_VARIABLE}"
                )
            }
            SoftwareReason::NoDevice => write!(f, "no VAAPI device is available"),
            SoftwareReason::CodecNotSupported => write!(f, "this codec has no VAAPI support"),
            SoftwareReason::GpuRefusedStream => {
                write!(f, "the GPU cannot decode this stream's profile")
            }
            SoftwareReason::HardwareFailed(message) => {
                write!(f, "hardware decoding failed: {message}")
            }
        }
    }
}

/// Whether frames come from the GPU or the CPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodePath {
    /// VAAPI is attached. Until the first frame is decoded this is what we asked for; once a frame arrives
    /// in software instead, it changes to [`SoftwareReason::GpuRefusedStream`].
    Hardware,
    Software(SoftwareReason),
}

/// Counters for logs, tests and performance work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecoderStats {
    /// Calls of [`VideoDecoder::seek_to`].
    pub seeks: u64,
    /// Frames that came out of FFmpeg's decoder, including dropped ones.
    pub frames_decoded: u64,
    /// Seeks that had to start one keyframe earlier because the target didn't come out (open GOPs).
    pub keyframe_retries: u64,
    /// Times the file was opened again (demuxers that can't seek, switching to software).
    pub reopens: u64,
}

/// True if a VAAPI device can be opened on this machine. Checked once per process.
pub fn vaapi_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| VaapiDevice::open().is_some())
}

/// True if [`DISABLE_VAAPI_VARIABLE`] turns hardware decoding off.
pub fn vaapi_disabled_by_environment() -> bool {
    match std::env::var_os(DISABLE_VAAPI_VARIABLE) {
        Some(value) => !value.is_empty() && value != "0",
        None => false,
    }
}

/// The open file and its decoder. Replaced as a whole when the file is reopened.
struct Stream {
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Video,
    /// The decoder was given the VAAPI device.
    hw_attached: bool,
    /// The end of the file was passed to the decoder; it only gives out what it still holds.
    eof_sent: bool,
    /// After a seek: skip packets of our stream until the one with this decode timestamp (the keyframe we
    /// aimed for). Demuxers may land a little before the keyframe (MP4 compares with slightly shifted
    /// timestamps); skipping packets is much cheaper than decoding a whole extra group of pictures.
    skip_until_dts: Option<i64>,
    /// See [`MAX_DROPPED_GPU_FRAMES`].
    dropped_gpu_frames: u32,
}

/// Where frames come from for [`VideoDecoder::seek_to`] and [`VideoDecoder::next_frame`].
enum FrameSource {
    /// A picture file that may fit into memory; decided on first use.
    Undecided,
    /// Every frame, converted, in index order.
    InMemory(Vec<DecodedFrame>),
    /// Decode on demand (video, and animations that are too big).
    Decoding,
}

/// Decodes the main picture stream of one file. See the [module documentation](self).
pub struct VideoDecoder {
    path: PathBuf,
    info: VideoInfo,
    index: Arc<FrameIndex>,
    /// Kept for reopening the file with the same hardware set-up.
    device: Option<VaapiDevice>,
    decode_path: DecodePath,
    /// The GPU refused the stream; rebuild the decoder in software (with more threads) at the next seek.
    software_rebuild_pending: bool,
    stream: Stream,
    converter: FrameConverter,
    source: FrameSource,
    animation_memory_limit: usize,
    /// Position in `index.frames()` of the frame returned last. `None` before the first frame and after a
    /// reopen; the decoder then stands at the start of the file or at an unknown place.
    position: Option<usize>,
    /// The last seek failed, so the decoder stands at an unknown place: `next_frame` returns an error until
    /// a seek succeeds.
    seek_failed: bool,
    cancel: Option<Arc<AtomicBool>>,
    stats: DecoderStats,
}

impl VideoDecoder {
    /// Opens the main picture stream of the file at `path`: probes it and builds its frame index (a packet
    /// scan, about 1.2 s for a 500 MB phone clip; use [`VideoDecoder::open_with_index`] with a cached index).
    pub fn open(path: &Path, options: VideoOptions) -> Result<VideoDecoder, MediaError> {
        let info = probe(path)?;
        let Some(video) = info.video else {
            return Err(MediaError::NoVideoStream {
                path: path.to_owned(),
            });
        };
        let index = FrameIndex::build(path, video.stream_index)?;
        VideoDecoder::open_parts(path, info.kind, video, Arc::new(index), options)
    }

    /// Like [`VideoDecoder::open`], with a frame index that was built (or loaded from the cache) before. The
    /// index must belong to this file (same picture stream number and file size, which is all an index can
    /// check); it may be shared with other decoders of the same file.
    pub fn open_with_index(
        path: &Path,
        index: Arc<FrameIndex>,
        options: VideoOptions,
    ) -> Result<VideoDecoder, MediaError> {
        let info = probe(path)?;
        let Some(video) = info.video else {
            return Err(MediaError::NoVideoStream {
                path: path.to_owned(),
            });
        };
        let message = if index.stream_index() != video.stream_index {
            Some(format!(
                "the frame index is for stream {}, but the picture stream is {}",
                index.stream_index(),
                video.stream_index
            ))
        } else if index.source_size() != info.file_size {
            Some(format!(
                "the frame index was built for a file of {} bytes, but this one has {} bytes",
                index.source_size(),
                info.file_size
            ))
        } else if index.file_start() != info.file_start {
            Some("the frame index counts from another start of the file".to_owned())
        } else {
            None
        };
        if let Some(message) = message {
            return Err(MediaError::VideoDecode {
                path: path.to_owned(),
                message,
            });
        }
        VideoDecoder::open_parts(path, info.kind, video, index, options)
    }

    fn open_parts(
        path: &Path,
        kind: MediaKind,
        video: VideoInfo,
        index: Arc<FrameIndex>,
        options: VideoOptions,
    ) -> Result<VideoDecoder, MediaError> {
        let (input, context, codec) = open_stream_parts(path, video.stream_index)?;

        // Decide on hardware before opening the decoder: VAAPI must be attached to an unopened context.
        let mut device = None;
        let mut decode_path = if !options.hardware {
            DecodePath::Software(SoftwareReason::NotRequested)
        } else if vaapi_disabled_by_environment() {
            DecodePath::Software(SoftwareReason::DisabledByEnvironment)
        } else if !vaapi::codec_supports_vaapi(&codec) {
            DecodePath::Software(SoftwareReason::CodecNotSupported)
        } else {
            device = VaapiDevice::open();
            match device {
                Some(_) => DecodePath::Hardware,
                None => DecodePath::Software(SoftwareReason::NoDevice),
            }
        };
        let (stream, hardware_error) = open_decoder_with_fallback(
            path,
            video.stream_index,
            (input, context, codec),
            device.as_ref(),
        )?;
        if let Some(message) = hardware_error {
            device = None;
            decode_path = DecodePath::Software(SoftwareReason::HardwareFailed(message));
        }

        let orientation = Orientation {
            rotation: video.rotation,
            mirrored: video.mirrored,
        };
        let source = match kind {
            MediaKind::Image | MediaKind::AnimatedImage => FrameSource::Undecided,
            MediaKind::Video | MediaKind::Audio => FrameSource::Decoding,
        };
        Ok(VideoDecoder {
            path: path.to_owned(),
            info: video,
            index,
            device,
            decode_path,
            software_rebuild_pending: false,
            stream,
            converter: FrameConverter::new(options.max_size, orientation),
            source,
            animation_memory_limit: ANIMATION_MEMORY_LIMIT,
            position: None,
            seek_failed: false,
            cancel: None,
            stats: DecoderStats::default(),
        })
    }

    /// The frame showing at source time `t`: what [`FrameIndex::frame_at`] says (ADR 0002). Before
    /// the first frame that is the first frame; after the last frame, the last one.
    ///
    /// Cheap when moving forward a little (the decoder continues instead of seeking when the target lies
    /// after the current frame and no keyframe comes between), which makes catching up with a clock and
    /// stepping forward fast.
    ///
    /// If the seek fails, [`VideoDecoder::next_frame`] returns an error until a later seek succeeds, because
    /// the decoder then stands at an unknown place in the file.
    pub fn seek_to(&mut self, t: Time) -> Result<DecodedFrame, MediaError> {
        self.stats.seeks += 1;
        let result = self.seek_to_inner(t);
        self.seek_failed = result.is_err();
        result
    }

    fn seek_to_inner(&mut self, t: Time) -> Result<DecodedFrame, MediaError> {
        let want = self.position_at(t)?;
        if let Some(frames) = self.frames_in_memory()? {
            let frame = frames[want].clone();
            self.position = Some(want);
            return Ok(frame);
        }
        match self.decode_position(want) {
            Ok(frame) => Ok(frame),
            // Not a failure of the GPU.
            Err(MediaError::Cancelled) => Err(MediaError::Cancelled),
            Err(err) if self.stream.hw_attached => {
                self.switch_to_software(SoftwareReason::HardwareFailed(err.to_string()))?;
                self.decode_position(want)
            }
            Err(err) => Err(err),
        }
    }

    /// The next frame in presentation order: after the frame returned last, or the first frame of the file.
    /// `None` at the end of the stream. An error after a failed [`VideoDecoder::seek_to`], until a seek
    /// succeeds.
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame>, MediaError> {
        if self.seek_failed {
            return Err(
                self.error("the last seek failed, so there is no next frame; seek to a time first")
            );
        }
        let next = self.position.map_or(0, |position| position + 1);
        if let Some(frames) = self.frames_in_memory()? {
            let frame = frames.get(next).cloned();
            if frame.is_some() {
                self.position = Some(next);
            }
            return Ok(frame);
        }
        match self.decode_next() {
            Ok(frame) => Ok(frame),
            // Not a failure of the GPU.
            Err(MediaError::Cancelled) => Err(MediaError::Cancelled),
            Err(err) if self.stream.hw_attached => {
                self.switch_to_software(SoftwareReason::HardwareFailed(err.to_string()))?;
                if next >= self.index.len() {
                    return Ok(None);
                }
                let result = self.decode_position(next);
                self.seek_failed = result.is_err();
                result.map(Some)
            }
            Err(err) => Err(err),
        }
    }

    /// Catches up with a clock when decoding is too slow: a frame at or shortly after `t`, reached faster than
    /// with [`VideoDecoder::seek_to`] because frames that no other frame needs are skipped undecoded. The
    /// result can be a few frames later than the one showing at `t`, so never use it to seek. Only skips when
    /// moving forward; otherwise it is `seek_to`.
    pub fn skip_to(&mut self, t: Time) -> Result<DecodedFrame, MediaError> {
        let want = self.position_at(t)?;
        let current = match (self.position, &self.source) {
            (Some(current), FrameSource::Decoding)
                if current < want
                    && !self.seek_failed
                    && self.stream.dropped_gpu_frames < MAX_DROPPED_GPU_FRAMES =>
            {
                current
            }
            _ => return self.seek_to(t),
        };
        match self.skip_forward(current, want) {
            Ok(Some(frame)) => Ok(frame),
            // The exact way also handles hardware errors.
            Ok(None) | Err(_) => self.seek_to(t),
        }
    }

    fn skip_forward(
        &mut self,
        current: usize,
        want: usize,
    ) -> Result<Option<DecodedFrame>, MediaError> {
        let index = Arc::clone(&self.index);
        let target_pts = index.frames()[want].pts;
        let keyframes = index.keyframes();
        let key = keyframes[..keyframes.partition_point(|key| key.pts <= target_pts)].last();
        if let Some(key) = key.filter(|key| key.pts > index.frames()[current].pts) {
            self.seek_keyframe(key.dts)
                .map_err(|err| self.ffmpeg_error("seeking", err))?;
        }
        // Until a frame is returned, the decoder stands at an unknown place.
        self.position = None;
        self.stream
            .decoder
            .skip_frame(ffmpeg::Discard::NonReference);
        let result = self.first_frame_from(target_pts);
        self.stream.decoder.skip_frame(ffmpeg::Discard::Default);
        result
    }

    /// Decodes forward to the first frame with timestamp `pts` or later.
    fn first_frame_from(&mut self, pts: i64) -> Result<Option<DecodedFrame>, MediaError> {
        while let Some(frame) = self.receive()? {
            if let Some(frame_pts) = frame_timestamp(&frame)
                && frame_pts >= pts
                && let Some(position) = self.position_of_next(frame_pts)
            {
                return self.finish(frame, position).map(Some);
            }
        }
        Ok(None)
    }

    /// From now on, frames come out scaled to exactly `size` (upright, up or down, without keeping the aspect
    /// ratio; NV12 rounds down to even numbers). `None` goes back to [`VideoOptions::max_size`].
    pub fn set_output_size(&mut self, size: Option<(u32, u32)>) {
        self.converter.set_exact_size(size);
        if matches!(self.source, FrameSource::InMemory(_)) {
            self.source = FrameSource::Undecided;
        }
    }

    /// While `cancel` is true, everything that decodes fails quickly, so a worker thread can be stopped in the
    /// middle of a long seek.
    pub fn set_cancel(&mut self, cancel: Arc<AtomicBool>) {
        self.cancel = Some(cancel);
    }

    /// Whether frames come from the GPU, and if not, why.
    pub fn decode_path(&self) -> &DecodePath {
        &self.decode_path
    }

    /// True while VAAPI decodes this stream.
    pub fn uses_hardware(&self) -> bool {
        self.decode_path == DecodePath::Hardware
    }

    /// The probe's facts about the picture stream (size before rotation, rotation, colour, ...).
    pub fn video_info(&self) -> &VideoInfo {
        &self.info
    }

    /// The frame index used for seeking.
    pub fn index(&self) -> &Arc<FrameIndex> {
        &self.index
    }

    /// Changes how many bytes of converted frames a picture file (GIF, WebP, APNG, PNG, ...) may take to be
    /// kept in memory completely; 0 means never. Only has an effect before the first frame is requested.
    pub fn set_animation_memory_limit(&mut self, bytes: usize) {
        self.animation_memory_limit = bytes;
    }

    pub fn stats(&self) -> DecoderStats {
        self.stats
    }

    // -----------------------------------------------------------------------------------------------------
    // Seeking and decoding
    // -----------------------------------------------------------------------------------------------------

    /// Position in the index of the frame showing at `t`.
    fn position_at(&self, t: Time) -> Result<usize, MediaError> {
        if self.index.is_empty() {
            return Err(self.error("the file has no video frames"));
        }
        Ok(self.index.frame_at(t).unwrap_or(0))
    }

    /// Decodes the frame at position `want` of the index (see `seek_to`).
    fn decode_position(&mut self, want: usize) -> Result<DecodedFrame, MediaError> {
        if self.software_rebuild_pending {
            self.switch_to_software(SoftwareReason::GpuRefusedStream)?;
        }
        if self.stream.dropped_gpu_frames >= MAX_DROPPED_GPU_FRAMES {
            self.reopen()?;
        }
        // A second handle to the index, so `self` can be borrowed mutably while we read it.
        let index = Arc::clone(&self.index);
        let frames = index.frames();
        let target = frames[want];
        // Frames with the same timestamp keep their decode order; the decoder gives them out in that order
        // too. `copies_before` is how many of them come before the one we want.
        let first_with_same_pts = frames.partition_point(|frame| frame.pts < target.pts);
        let copies_before = want - first_with_same_pts;
        let keyframes = index.keyframes();
        let key_count = keyframes.partition_point(|key| key.pts <= target.pts);

        // 1. Continue forward without a seek, if no keyframe lies between the current frame and the target.
        if let Some(current) = self.position
            && current < want
            && let Some(key) = key_count.checked_sub(1)
            && keyframes[key].pts <= frames[current].pts
        {
            let already_returned = if frames[current].pts == target.pts {
                current - first_with_same_pts + 1
            } else {
                0
            };
            if let Some(frame) = self.decode_until(target.pts, copies_before - already_returned)? {
                return self.finish(frame, want);
            }
            // The frame didn't come (should not happen); fall back to a real seek.
        }

        // 2. Seek to the keyframe before the target and decode forward. If the target doesn't come out
        //    (open GOP: it needs frames from before that keyframe), start one keyframe earlier. If even the
        //    first keyframe doesn't work, the demuxer can't really seek (animated WebP): reopen the file
        //    and decode from its start. The same after a few retries, so a broken file can't make us walk
        //    back through every keyframe.
        let mut key = key_count.checked_sub(1);
        let mut retries = 0;
        loop {
            match key {
                Some(position) => {
                    if self.seek_keyframe(keyframes[position].dts).is_err() {
                        key = None;
                        continue;
                    }
                }
                None => self.reopen()?,
            }
            self.position = None;
            if let Some(frame) = self.decode_until(target.pts, copies_before)? {
                return self.finish(frame, want);
            }
            key = match key {
                Some(position) if position > 0 && retries < MAX_KEYFRAME_RETRIES => {
                    retries += 1;
                    self.stats.keyframe_retries += 1;
                    Some(position - 1)
                }
                Some(_) => None,
                None => {
                    return Err(self.error(&format!(
                        "the frame with timestamp {} did not come out of the decoder",
                        target.pts
                    )));
                }
            };
        }
    }

    /// Decodes forward until the frame with timestamp `pts` arrives, skipping `skip_copies` earlier frames
    /// with that same timestamp. Frames before it are dropped without being downloaded or converted.
    /// `None` if a later frame or the end of the stream comes first.
    fn decode_until(
        &mut self,
        pts: i64,
        skip_copies: usize,
    ) -> Result<Option<ffmpeg::frame::Video>, MediaError> {
        let mut copies_seen = 0;
        loop {
            let Some(frame) = self.receive()? else {
                return Ok(None);
            };
            let Some(frame_pts) = frame_timestamp(&frame) else {
                continue;
            };
            if frame_pts < pts {
                continue;
            }
            if frame_pts > pts {
                return Ok(None);
            }
            if copies_seen == skip_copies {
                return Ok(Some(frame));
            }
            copies_seen += 1;
        }
    }

    /// The next frame from the decoder, mapped to its place in the index.
    fn decode_next(&mut self) -> Result<Option<DecodedFrame>, MediaError> {
        loop {
            let Some(frame) = self.receive()? else {
                return Ok(None);
            };
            let Some(pts) = frame_timestamp(&frame) else {
                continue;
            };
            // Frames the index doesn't list (none are expected) are skipped.
            if let Some(position) = self.position_of_next(pts) {
                return self.finish(frame, position).map(Some);
            }
        }
    }

    /// The first index position after the current one whose frame has timestamp `pts`.
    fn position_of_next(&self, pts: i64) -> Option<usize> {
        let frames = self.index.frames();
        let start = self.position.map_or(0, |position| position + 1);
        let candidate = start + frames[start..].partition_point(|frame| frame.pts < pts);
        if candidate < frames.len() && frames[candidate].pts == pts {
            Some(candidate)
        } else {
            None
        }
    }

    /// Downloads (if needed) and converts the frame at index position `position`, and remembers that
    /// position as the current one.
    fn finish(
        &mut self,
        frame: ffmpeg::frame::Video,
        position: usize,
    ) -> Result<DecodedFrame, MediaError> {
        let was_hw = vaapi::is_hw_frame(&frame);
        let frame = if was_hw {
            // `receive` counted it as dropped.
            self.stream.dropped_gpu_frames = self.stream.dropped_gpu_frames.saturating_sub(1);
            vaapi::download(&frame)
                .map_err(|err| self.ffmpeg_error("copying a frame from the GPU", err))?
        } else {
            frame
        };
        let converted = self
            .converter
            .convert(&frame)
            .map_err(|err| self.ffmpeg_error("scaling a frame", err))?;
        let entry = self.index.frames()[position];
        self.position = Some(position);
        Ok(DecodedFrame {
            time: entry.time,
            pts: entry.pts,
            width: converted.width,
            height: converted.height,
            format: converted.format,
            planes: converted.planes,
            data: converted.data,
            colour: converted.colour,
            was_hw,
        })
    }

    /// The next frame out of FFmpeg's decoder, still on the GPU if VAAPI decoded it. Feeds it packets as
    /// needed. `None` at the end of the stream.
    fn receive(&mut self) -> Result<Option<ffmpeg::frame::Video>, MediaError> {
        loop {
            if let Some(cancel) = &self.cancel
                && cancel.load(Ordering::Relaxed)
            {
                return Err(MediaError::Cancelled);
            }
            let mut frame = ffmpeg::frame::Video::empty();
            match self.stream.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    self.stats.frames_decoded += 1;
                    self.note_where_frame_came_from(&frame);
                    if vaapi::is_hw_frame(&frame) {
                        self.stream.dropped_gpu_frames += 1;
                    }
                    return Ok(Some(frame));
                }
                Err(ffmpeg::Error::Eof) => return Ok(None),
                Err(ffmpeg::Error::Other {
                    errno: ffmpeg::error::EAGAIN,
                }) => {}
                Err(err) => return Err(self.ffmpeg_error("decoding", err)),
            }
            if self.stream.eof_sent {
                return Ok(None);
            }
            self.send_next_packet()?;
        }
    }

    /// Reads packets until one of our stream comes and gives it to the decoder; at the end of the file,
    /// tells the decoder so.
    fn send_next_packet(&mut self) -> Result<(), MediaError> {
        let stream_index = self.info.stream_index;
        let mut invalid_in_a_row = 0;
        loop {
            // A fresh packet each time: `read` doesn't free what the packet held before.
            let mut packet = ffmpeg::Packet::empty();
            match packet.read(&mut self.stream.input) {
                Ok(()) => invalid_in_a_row = 0,
                Err(ffmpeg::Error::Eof) => {
                    self.stream.eof_sent = true;
                    return self
                        .stream
                        .decoder
                        .send_eof()
                        .map_err(|err| self.ffmpeg_error("ending the stream", err));
                }
                Err(ffmpeg::Error::InvalidData)
                    if invalid_in_a_row < MAX_INVALID_PACKETS_IN_A_ROW =>
                {
                    invalid_in_a_row += 1;
                    continue;
                }
                Err(err) => {
                    return Err(MediaError::Read {
                        path: self.path.clone(),
                        message: err.to_string(),
                    });
                }
            }
            if packet.stream() != stream_index {
                continue;
            }
            if let Some(key_dts) = self.stream.skip_until_dts {
                let dts = packet.dts().or(packet.pts());
                if dts.is_some_and(|dts| dts < key_dts) {
                    continue;
                }
                // The keyframe (or, if the demuxer jumped past it, a later packet; the seek then fails to
                // find its frame and starts one keyframe earlier).
                self.stream.skip_until_dts = None;
            }
            return match self.stream.decoder.send_packet(&packet) {
                // A damaged packet: the decoder resyncs at a later one.
                Ok(()) | Err(ffmpeg::Error::InvalidData) => Ok(()),
                Err(err) => Err(self.ffmpeg_error("decoding", err)),
            };
        }
    }

    /// Notices when the GPU refused the stream: VAAPI is attached, but the frame was decoded in software.
    fn note_where_frame_came_from(&mut self, frame: &ffmpeg::frame::Video) {
        if self.stream.hw_attached
            && self.decode_path == DecodePath::Hardware
            && !vaapi::is_hw_frame(frame)
        {
            self.decode_path = DecodePath::Software(SoftwareReason::GpuRefusedStream);
            self.software_rebuild_pending = true;
        }
    }

    /// Moves the demuxer to the keyframe with decode timestamp `dts` and empties the decoder.
    fn seek_keyframe(&mut self, dts: i64) -> Result<(), ffmpeg::Error> {
        vaapi::seek_stream(&mut self.stream.input, self.info.stream_index, dts)?;
        self.stream.decoder.flush();
        self.stream.eof_sent = false;
        self.stream.skip_until_dts = Some(dts);
        Ok(())
    }

    /// Opens the file and the decoder again; decoding then starts at the first frame.
    fn reopen(&mut self) -> Result<(), MediaError> {
        let parts = open_stream_parts(&self.path, self.info.stream_index)?;
        let (stream, hardware_error) = open_decoder_with_fallback(
            &self.path,
            self.info.stream_index,
            parts,
            self.device.as_ref(),
        )?;
        self.stream = stream;
        if let Some(message) = hardware_error {
            self.device = None;
            self.decode_path = DecodePath::Software(SoftwareReason::HardwareFailed(message));
        }
        self.position = None;
        self.stats.reopens += 1;
        Ok(())
    }

    /// Gives up hardware decoding for good and reopens the file in software.
    fn switch_to_software(&mut self, reason: SoftwareReason) -> Result<(), MediaError> {
        self.device = None;
        self.decode_path = DecodePath::Software(reason);
        self.software_rebuild_pending = false;
        self.reopen()
    }

    // -----------------------------------------------------------------------------------------------------
    // Small animations and stills kept in memory
    // -----------------------------------------------------------------------------------------------------

    /// All frames, if this is a picture file small enough to keep in memory. Decodes them on first use.
    fn frames_in_memory(&mut self) -> Result<Option<&[DecodedFrame]>, MediaError> {
        if matches!(self.source, FrameSource::Undecided) {
            self.source = self.decode_everything()?;
        }
        match &self.source {
            FrameSource::InMemory(frames) => Ok(Some(frames)),
            FrameSource::Undecided | FrameSource::Decoding => Ok(None),
        }
    }

    /// Decodes the whole file from the start. Gives up (and decodes on demand later) if the frames need more
    /// than the animation memory limit or don't match the index one to one.
    fn decode_everything(&mut self) -> Result<FrameSource, MediaError> {
        if self.animation_memory_limit == 0 {
            return Ok(FrameSource::Decoding);
        }
        self.reopen()?;
        let mut frames: Vec<DecodedFrame> = Vec::with_capacity(self.index.len());
        let mut bytes = 0;
        let mut fits = true;
        while let Some(frame) = self.decode_next()? {
            bytes += frame.data.len();
            if bytes > self.animation_memory_limit {
                fits = false;
                break;
            }
            frames.push(frame);
        }
        self.reopen()?;
        let matches_index = frames.len() == self.index.len()
            && frames
                .iter()
                .zip(self.index.frames())
                .all(|(frame, entry)| frame.pts == entry.pts);
        if fits && matches_index {
            Ok(FrameSource::InMemory(frames))
        } else {
            Ok(FrameSource::Decoding)
        }
    }

    // -----------------------------------------------------------------------------------------------------
    // Errors
    // -----------------------------------------------------------------------------------------------------

    fn error(&self, message: &str) -> MediaError {
        MediaError::VideoDecode {
            path: self.path.clone(),
            message: message.to_owned(),
        }
    }

    fn ffmpeg_error(&self, doing: &str, err: ffmpeg::Error) -> MediaError {
        self.error(&format!("{doing}: {err}"))
    }
}

/// Opens the file and prepares (but does not open) a decoder context for stream `stream_index`.
fn open_stream_parts(path: &Path, stream_index: usize) -> Result<StreamParts, MediaError> {
    let (input, _size) = open_input(path)?;
    let Some(stream) = input.stream(stream_index) else {
        return Err(MediaError::NoSuchStream {
            path: path.to_owned(),
            stream: stream_index,
        });
    };
    let decode_error = |message: String| MediaError::VideoDecode {
        path: path.to_owned(),
        message,
    };
    let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .map_err(|err| decode_error(format!("reading the stream parameters: {err}")))?;
    let Some(codec) = ffmpeg::decoder::find(context.id()) else {
        return Err(decode_error(format!(
            "FFmpeg has no decoder for {}",
            context.id().name()
        )));
    };
    Ok((input, context, codec))
}

/// The open file, its unopened decoder context and the codec, as [`open_stream_parts`] returns them.
type StreamParts = (
    ffmpeg::format::context::Input,
    ffmpeg::codec::context::Context,
    ffmpeg::Codec,
);

/// Opens the decoder like [`open_decoder`]. If that fails while a VAAPI device is given, opens the file and
/// the decoder again without it (the context can't be reused after a failed open). The second value is then
/// the hardware error, for [`SoftwareReason::HardwareFailed`].
fn open_decoder_with_fallback(
    path: &Path,
    stream_index: usize,
    (input, context, codec): StreamParts,
    device: Option<&VaapiDevice>,
) -> Result<(Stream, Option<String>), MediaError> {
    match open_decoder(path, input, context, codec, device) {
        Ok(stream) => Ok((stream, None)),
        Err(err) if device.is_some() => {
            let (input, context, codec) = open_stream_parts(path, stream_index)?;
            let stream = open_decoder(path, input, context, codec, None)?;
            Ok((stream, Some(err.to_string())))
        }
        Err(err) => Err(err),
    }
}

/// Opens the decoder, with VAAPI if `device` is given and the codec supports it.
fn open_decoder(
    path: &Path,
    input: ffmpeg::format::context::Input,
    mut context: ffmpeg::codec::context::Context,
    codec: ffmpeg::Codec,
    device: Option<&VaapiDevice>,
) -> Result<Stream, MediaError> {
    let mut hw_attached = false;
    if let Some(device) = device
        && vaapi::codec_supports_vaapi(&codec)
    {
        vaapi::attach(&mut context, device);
        hw_attached = true;
    }
    // With VAAPI the GPU does the work, and one CPU thread is enough. In software, frame threads.
    context.set_threading(ffmpeg::threading::Config {
        kind: ffmpeg::threading::Type::Frame,
        count: if hw_attached { 1 } else { SOFTWARE_THREADS },
    });
    let decoder = context
        .decoder()
        .open_as(codec)
        .and_then(|opened| opened.video())
        .map_err(|err| MediaError::VideoDecode {
            path: path.to_owned(),
            message: format!("opening the decoder: {err}"),
        })?;
    Ok(Stream {
        input,
        decoder,
        hw_attached,
        eof_sent: false,
        skip_until_dts: None,
        dropped_gpu_frames: 0,
    })
}

/// A decoded frame's presentation timestamp, or FFmpeg's best guess if it has none.
fn frame_timestamp(frame: &ffmpeg::frame::Video) -> Option<i64> {
    frame.pts().or(frame.timestamp())
}
