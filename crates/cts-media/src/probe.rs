//! Reading the facts of a media file without decoding it: streams, duration, rotation, frame rate, pixel
//! format, colour, audio streams (ADR 0002, "Per-media metadata"; ADR 0005, section 2).
//!
//! [`probe`] reads only the file header (and, for GIF/WebP/APNG/still images, the packets of the picture
//! stream, which are small), so it is fast enough to run on import for every file.
//!
//! [`MediaInfo`] is this crate's own type. [`MediaInfo::to_probe`] and [`MediaInfo::model_kind`] turn it into
//! the project model's `Probe` and `MediaKind`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use cts_core::model;
use cts_core::time::{FrameRate, Rational, Time};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::codec::packet::side_data::Type as SideDataType;
use ffmpeg_next::color::{Range, TransferCharacteristic};
use ffmpeg_next::ffi;
use ffmpeg_next::format::stream::Disposition;
use ffmpeg_next::media::Type as Medium;

use crate::MediaError;
use crate::index::{FrameIndex, scan_packets};
use crate::input::{file_start, open_input};
use crate::raw::pixel_format_bit_depth;
use crate::time::{
    MICROSECONDS, frame_rate_from_ffmpeg, known_timestamp, pts_to_time, time_base_from_ffmpeg,
};

/// What kind of media a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    /// A video file (it may have audio streams too).
    Video,
    /// Audio only.
    Audio,
    /// One still picture: PNG, JPEG, a still WebP, a GIF with one frame.
    Image,
    /// An animated picture: GIF, animated WebP, APNG with more than one frame.
    AnimatedImage,
}

/// Facts about one media file. Times are exact [`Time`] values; timestamps of a stream are in its
/// `time_base`.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    /// The file that was probed, as given to [`probe`].
    pub path: PathBuf,
    /// File size in bytes.
    pub file_size: u64,
    /// FFmpeg's name of the container format, e.g. `"mov,mp4,m4a,3gp,3g2,mj2"`, `"gif"`, `"webp_anim"`.
    pub container: String,
    /// The timestamp (of all streams) that is source time 0: the start of the file. 0 for most formats; MPEG-TS
    /// starts at 1.4 s or hours in. Already subtracted from every [`Time`] in here.
    pub file_start: Time,
    pub kind: MediaKind,
    /// Length of the media. `None` for still images and when the file doesn't say.
    pub duration: Option<Time>,
    /// The main picture stream (FFmpeg's "best" video stream; cover art is ignored).
    pub video: Option<VideoInfo>,
    /// Every audio stream, in file order.
    pub audio: Vec<AudioInfo>,
    /// Number of streams of any kind in the file (video, audio, subtitles, data, cover art).
    pub stream_count: usize,
}

/// Facts about the main picture stream.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    /// FFmpeg's number of the stream; use it for [`FrameIndex::build`] and the decoders.
    pub stream_index: usize,
    /// FFmpeg's codec name, e.g. `"h264"`, `"hevc"`, `"gif"`.
    pub codec: String,
    /// FFmpeg has a decoder for this codec.
    pub decodable: bool,
    /// Width in pixels as stored in the file, before `rotation` is applied.
    pub width: u32,
    /// Height in pixels as stored in the file, before `rotation` is applied.
    pub height: u32,
    /// Degrees to turn the stored picture **clockwise** to show it upright: 0, 90, 180 or 270. Same
    /// convention as the project model. Mirroring (if `mirrored`) comes first, then this turn.
    ///
    /// Note: the owner's phone clips show `rotation=90` in `ffprobe`, which counts counter-clockwise; here
    /// that is **270**. See [`orientation_from_display_matrix`].
    pub rotation: u32,
    /// The stored picture must be mirrored left to right before `rotation` is applied (front cameras).
    pub mirrored: bool,
    /// The raw display matrix (9 numbers, FFmpeg's layout), if the file has one. `rotation` and `mirrored`
    /// are derived from it.
    pub display_matrix: Option<[i32; 9]>,
    /// The unit of the stream's timestamps in seconds, e.g. 1/90000.
    pub time_base: Rational,
    /// Source time of the stream's start (0 = start of the file), if known.
    pub start_time: Option<Time>,
    /// Length of the stream, if the container says.
    pub duration: Option<Time>,
    /// Number of frames: exact for images (counted), the container's claim for video (may count hidden
    /// frames), `None` if unknown. The frame index has the exact count.
    pub frame_count: Option<u64>,
    /// Average frame rate (FFmpeg's `avg_frame_rate`). For display and suggesting a sequence frame rate
    /// only, **never for timing**.
    pub nominal_rate: Option<FrameRate>,
    /// FFmpeg's guess of the base rate all timestamps fit on (`r_frame_rate`). For display only.
    pub base_rate: Option<FrameRate>,
    /// The time between frames changes. Exact for images (from their packets). For video it is a guess
    /// from the header (`r_frame_rate` differs from `avg_frame_rate`); the frame index knows for sure
    /// ([`FrameIndex::is_variable_rate`]).
    pub variable_rate: bool,
    /// FFmpeg's name of the pixel format **as probed**, e.g. `"yuv420p"`. Not reliable (animated WebP is
    /// probed as `argb` but decodes as `yuva420p`): decoders take the format from the first decoded frame.
    pub pixel_format: Option<String>,
    /// Bits per colour component of the probed pixel format, e.g. 8 or 10.
    pub bit_depth: Option<u8>,
    /// Colour description of the stream.
    pub colour: ColourInfo,
    /// The stream is HDR: its transfer function is PQ (SMPTE 2084) or HLG. No tone mapping yet (ADR 0002).
    pub hdr: bool,
}

/// Facts about one audio stream.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioInfo {
    /// FFmpeg's number of the stream.
    pub stream_index: usize,
    /// FFmpeg's codec name, e.g. `"aac"`, `"opus"`.
    pub codec: String,
    /// FFmpeg has a decoder for this codec.
    pub decodable: bool,
    /// The unit of the stream's timestamps in seconds, e.g. 1/48000.
    pub time_base: Rational,
    /// Source time of the stream's start (0 = start of the file), if known.
    pub start_time: Option<Time>,
    /// Length of the stream, if the container says.
    pub duration: Option<Time>,
    /// Samples per second, e.g. 48000.
    pub sample_rate: u32,
    /// Number of channels, e.g. 2 for stereo.
    pub channels: u32,
    /// FFmpeg's name of the sample format, e.g. `"fltp"`.
    pub sample_format: Option<String>,
}

/// How the colours of a video stream are encoded (ITU-T H.273 "CICP" code points).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColourInfo {
    /// Colour primaries, e.g. 1 = BT.709, 9 = BT.2020.
    pub primaries: CicpValue,
    /// Transfer function, e.g. 1 = BT.709, 13 = sRGB, 16 = PQ, 18 = HLG.
    pub transfer: CicpValue,
    /// Matrix coefficients (YUV ↔ RGB), e.g. 1 = BT.709, 6 = BT.601.
    pub matrix: CicpValue,
    pub range: ColourRange,
}

/// One H.273 code point (FFmpeg uses the same numbers). 2 means "unspecified".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CicpValue {
    pub code: u32,
    /// FFmpeg's short name, e.g. `"bt709"`; `None` for "unspecified".
    pub name: Option<&'static str>,
}

/// Whether YUV values use the limited ("TV", 16–235) or the full (0–255) range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColourRange {
    Unspecified,
    Limited,
    Full,
}

/// Reads the facts of the media file at `path`. See the [module documentation](self).
pub fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
    let (mut input, file_size) = open_input(path)?;
    let container = input.format().name().to_owned();
    let stream_count = input.streams().count();
    let start = file_start(&input)?;

    let video_index = main_video_stream(&input);
    let mut video = match video_index {
        Some(index) => {
            // `main_video_stream` returned an existing index, so `stream` is `Some`.
            let stream = input
                .stream(index)
                .expect("stream index from main_video_stream");
            Some(video_info(&stream, start, path)?)
        }
        None => None,
    };

    let mut audio = Vec::new();
    for stream in input.streams() {
        if stream.parameters().medium() == Medium::Audio {
            audio.push(audio_info(&stream, start, path)?);
        }
    }

    let container_duration = match known_timestamp(input.duration()) {
        Some(micros) if micros > 0 => Some(pts_to_time(micros, MICROSECONDS)?),
        _ => None,
    };
    // Matroska's duration counts from timestamp 0; every other format's from the start of the file.
    let container_duration = match container_duration {
        Some(end) if container == "matroska,webm" && end > start => Some(end.checked_sub(start)?),
        other => other,
    };

    // Kind and duration. Images need their packets counted: one frame is a still, more is an animation.
    let (kind, duration) = match video.as_mut() {
        None if audio.is_empty() => {
            return Err(MediaError::NoMediaStreams {
                path: path.to_owned(),
            });
        }
        None => (MediaKind::Audio, container_duration),
        Some(info) if is_image_container(&container) => {
            let scan = scan_packets(
                &mut input,
                info.stream_index,
                path,
                None,
                &AtomicBool::new(false),
            )?;
            let scanned_end = scan.end_pts;
            let frames =
                FrameIndex::from_scan(info.stream_index, info.time_base, start, file_size, scan)?;
            info.frame_count = Some(frames.len() as u64);
            info.variable_rate = frames.is_variable_rate();
            if frames.len() <= 1 {
                (MediaKind::Image, None)
            } else {
                let duration = match container_duration {
                    Some(duration) => Some(duration),
                    None => animation_length(&frames, scanned_end)?,
                };
                (MediaKind::AnimatedImage, duration)
            }
        }
        Some(info) => (MediaKind::Video, container_duration.or(info.duration)),
    };

    Ok(MediaInfo {
        path: path.to_owned(),
        file_size,
        container,
        file_start: start,
        kind,
        duration,
        video,
        audio,
        stream_count,
    })
}

/// FFmpeg's choice of the main video stream, skipping cover art ("attached pictures").
fn main_video_stream(input: &ffmpeg::format::context::Input) -> Option<usize> {
    let is_picture_stream = |stream: &ffmpeg::Stream| {
        stream.parameters().medium() == Medium::Video
            && !stream.disposition().contains(Disposition::ATTACHED_PIC)
    };
    if let Some(best) = input.streams().best(Medium::Video)
        && is_picture_stream(&best)
    {
        return Some(best.index());
    }
    input
        .streams()
        .find(|stream| is_picture_stream(stream))
        .map(|stream| stream.index())
}

/// True for FFmpeg's picture formats: single images (`image2`, `png_pipe`, `webp_pipe`, ...) and
/// animations (`gif`, `apng`, `webp_anim`, ...).
fn is_image_container(name: &str) -> bool {
    name == "image2"
        || name == "gif"
        || name == "apng"
        || name.ends_with("_pipe")
        || name.ends_with("_anim")
}

/// Length of an animation from its packets: from the first frame's start to the end of the last frame.
fn animation_length(frames: &FrameIndex, end_pts: Option<i64>) -> Result<Option<Time>, MediaError> {
    let (Some(first), Some(end_pts)) = (frames.frames().first(), end_pts) else {
        return Ok(None);
    };
    // `first.time` counts from the start of the file, `end_pts` doesn't.
    let end = pts_to_time(end_pts, frames.time_base())?.checked_sub(frames.file_start())?;
    Ok(Some(end.checked_sub(first.time)?))
}

/// A stream's start time and duration, converted.
fn start_and_duration(
    stream: &ffmpeg::Stream,
    time_base: Rational,
    file_start: Time,
) -> Result<(Option<Time>, Option<Time>), MediaError> {
    let start = match known_timestamp(stream.start_time()) {
        Some(ts) => Some(pts_to_time(ts, time_base)?.checked_sub(file_start)?),
        None => None,
    };
    let duration = match known_timestamp(stream.duration()) {
        Some(ts) if ts > 0 => Some(pts_to_time(ts, time_base)?),
        _ => None,
    };
    Ok((start, duration))
}

fn video_info(
    stream: &ffmpeg::Stream,
    file_start: Time,
    path: &Path,
) -> Result<VideoInfo, MediaError> {
    let parameters = stream.parameters();
    let codec_id = parameters.id();
    let time_base = time_base_from_ffmpeg(stream.time_base())?;
    let (start_time, duration) = start_and_duration(stream, time_base, file_start)?;

    // Copy the stream's codec parameters into a codec context to read them with ffmpeg-next's safe getters.
    // The context is NOT opened (no decoder runs): `Opened` is only the wrapper type those getters live on,
    // and they just read fields. Dropping it frees the context.
    let context = ffmpeg::codec::context::Context::from_parameters(parameters).map_err(|err| {
        MediaError::Open {
            path: path.to_owned(),
            message: format!("cannot read the video stream's parameters: {err}"),
        }
    })?;
    let fields = ffmpeg::decoder::Video(ffmpeg::decoder::Opened(context.decoder()));

    let pixel = fields.format();
    let (pixel_format, bit_depth) = if pixel == ffmpeg::format::Pixel::None {
        (None, None)
    } else {
        let name = pixel.descriptor().map(|d| d.name().to_owned());
        (name, pixel_format_bit_depth(pixel))
    };

    let transfer = fields.color_transfer_characteristic();
    let hdr = matches!(
        transfer,
        TransferCharacteristic::SMPTE2084 | TransferCharacteristic::ARIB_STD_B67
    );
    let colour = colour_info(
        fields.color_primaries(),
        transfer,
        fields.color_space(),
        fields.color_range(),
    );

    let display_matrix = display_matrix(stream);
    let (rotation, mirrored) = match &display_matrix {
        Some(matrix) => orientation_from_display_matrix(matrix),
        None => (0, false),
    };

    let nominal_rate = frame_rate_from_ffmpeg(stream.avg_frame_rate());
    let base_rate = frame_rate_from_ffmpeg(stream.rate());
    // A guess (see the field's documentation). Both rates are exact fractions, so `!=` is exact too.
    let variable_rate = matches!((nominal_rate, base_rate), (Some(avg), Some(base)) if avg != base);

    Ok(VideoInfo {
        stream_index: stream.index(),
        codec: codec_id.name().to_owned(),
        decodable: ffmpeg::decoder::find(codec_id).is_some(),
        width: fields.width(),
        height: fields.height(),
        rotation,
        mirrored,
        display_matrix,
        time_base,
        start_time,
        duration,
        frame_count: u64::try_from(stream.frames()).ok().filter(|&n| n > 0),
        nominal_rate,
        base_rate,
        variable_rate,
        pixel_format,
        bit_depth,
        colour,
        hdr,
    })
}

/// Our [`ColourInfo`] from FFmpeg's colour fields. Shared by the probe and the video decoder.
pub(crate) fn colour_info(
    primaries: ffmpeg::color::Primaries,
    transfer: TransferCharacteristic,
    matrix: ffmpeg::color::Space,
    range: Range,
) -> ColourInfo {
    ColourInfo {
        primaries: CicpValue {
            code: ffi::AVColorPrimaries::from(primaries) as u32,
            name: primaries.name(),
        },
        transfer: CicpValue {
            code: ffi::AVColorTransferCharacteristic::from(transfer) as u32,
            name: transfer.name(),
        },
        matrix: CicpValue {
            code: ffi::AVColorSpace::from(matrix) as u32,
            name: matrix.name(),
        },
        range: match range {
            Range::MPEG => ColourRange::Limited,
            Range::JPEG => ColourRange::Full,
            Range::Unspecified => ColourRange::Unspecified,
        },
    }
}

fn audio_info(
    stream: &ffmpeg::Stream,
    file_start: Time,
    path: &Path,
) -> Result<AudioInfo, MediaError> {
    let parameters = stream.parameters();
    let codec_id = parameters.id();
    let time_base = time_base_from_ffmpeg(stream.time_base())?;
    let (start_time, duration) = start_and_duration(stream, time_base, file_start)?;

    // Same unopened-context trick as in `video_info`.
    let context = ffmpeg::codec::context::Context::from_parameters(parameters).map_err(|err| {
        MediaError::Open {
            path: path.to_owned(),
            message: format!("cannot read an audio stream's parameters: {err}"),
        }
    })?;
    let fields = ffmpeg::decoder::Audio(ffmpeg::decoder::Opened(context.decoder()));
    let sample_format = match fields.format() {
        ffmpeg::format::Sample::None => None,
        format => Some(format.name().to_owned()),
    };

    Ok(AudioInfo {
        stream_index: stream.index(),
        codec: codec_id.name().to_owned(),
        decodable: ffmpeg::decoder::find(codec_id).is_some(),
        time_base,
        start_time,
        duration,
        sample_rate: fields.rate(),
        channels: u32::from(fields.channels()),
        sample_format,
    })
}

/// The stream's display matrix side data ("rotate this picture to show it"), if there is one.
fn display_matrix(stream: &ffmpeg::Stream) -> Option<[i32; 9]> {
    let side_data = stream
        .side_data()
        .find(|data| data.kind() == SideDataType::DisplayMatrix)?;
    let bytes = side_data.data();
    if bytes.len() < 36 {
        return None;
    }
    // Nine 32-bit integers in the machine's byte order (FFmpeg's `int32_t matrix[9]`).
    let mut matrix = [0i32; 9];
    for (value, chunk) in matrix.iter_mut().zip(bytes.chunks_exact(4)) {
        *value = i32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    Some(matrix)
}

/// **The one conversion** from FFmpeg's display matrix to the model's orientation: `(rotation, mirrored)`,
/// where the stored picture is first mirrored left to right (if `mirrored`), then turned `rotation` degrees
/// clockwise (0, 90, 180 or 270) to show it upright.
///
/// FFmpeg's `av_display_rotation_get` (and `ffprobe`'s "rotation") give the angle **counter-clockwise**:
/// a phone clip with `rotation=90` in `ffprobe` needs a 270° clockwise turn, and `rotation=-90` a 90° one.
///
/// How: the 2×2 part `[a b; c d]` (`matrix[0]`, `[1]`, `[3]`, `[4]`) mirrors when its determinant is
/// negative; negating its first row removes the mirror. The clockwise turn of the remaining rotation is
/// `atan2(b, a)`. Angles that are not a multiple of 90° (never seen from cameras) are rounded to the nearest
/// quarter turn. The integration tests check all eight orientations against `ffmpeg`'s own autorotate.
pub fn orientation_from_display_matrix(matrix: &[i32; 9]) -> (u32, bool) {
    let (mut a, mut b) = (f64::from(matrix[0]), f64::from(matrix[1]));
    let (c, d) = (f64::from(matrix[3]), f64::from(matrix[4]));
    let mirrored = a * d - b * c < 0.0;
    if mirrored {
        a = -a;
        b = -b;
    }
    if a == 0.0 && b == 0.0 {
        // Not a valid rotation matrix; show the picture as stored.
        return (0, mirrored);
    }
    let clockwise_degrees = b.atan2(a).to_degrees();
    let quarter_turns = (clockwise_degrees / 90.0).round() as i64;
    let rotation = (quarter_turns.rem_euclid(4) * 90) as u32;
    (rotation, mirrored)
}

impl VideoInfo {
    /// Width and height as shown, after `rotation`.
    pub fn display_size(&self) -> (u32, u32) {
        if self.rotation == 90 || self.rotation == 270 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

impl MediaInfo {
    /// The project model's facts for this file (`cts_core::model::Probe`).
    pub fn to_probe(&self) -> model::Probe {
        model::Probe {
            duration: self.duration,
            video: self.video.as_ref().map(|video| model::VideoInfo {
                width: video.width,
                height: video.height,
                rotation: video.rotation,
                mirrored: video.mirrored,
                time_base: video.time_base,
                nominal_rate: video.nominal_rate,
                variable_rate: video.variable_rate,
                pixel_format: video.pixel_format.clone(),
                bit_depth: video.bit_depth,
                hdr: video.hdr,
            }),
            audio: self
                .audio
                .iter()
                .map(|audio| model::AudioInfo {
                    sample_rate: audio.sample_rate,
                    channels: audio.channels,
                })
                .collect(),
        }
    }

    /// The project model's kind for this file. Image sequences (photo folders) are not single files, so
    /// they never come from here.
    pub fn model_kind(&self) -> model::MediaKind {
        match self.kind {
            MediaKind::Video => model::MediaKind::Video,
            MediaKind::Audio => model::MediaKind::Audio,
            MediaKind::Image => model::MediaKind::Image,
            MediaKind::AnimatedImage => model::MediaKind::AnimatedImage,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FFmpeg's fixed-point 1.0 in a display matrix.
    const ONE: i32 = 1 << 16;

    fn matrix(a: i32, b: i32, c: i32, d: i32) -> [i32; 9] {
        [a * ONE, b * ONE, 0, c * ONE, d * ONE, 0, 0, 0, 1 << 30]
    }

    #[test]
    fn ffprobe_rotation_90_is_a_270_degree_clockwise_turn() {
        // `ffmpeg -display_rotation 90` writes this matrix; ffprobe shows "rotation=90" (counter-clockwise).
        // This is the owner's phone.
        assert_eq!(
            orientation_from_display_matrix(&matrix(0, -1, 1, 0)),
            (270, false)
        );
    }

    #[test]
    fn ffprobe_rotation_minus_90_is_a_90_degree_clockwise_turn() {
        assert_eq!(
            orientation_from_display_matrix(&matrix(0, 1, -1, 0)),
            (90, false)
        );
    }

    #[test]
    fn all_eight_orientations() {
        // Matrices as written by ffmpeg's -display_rotation / -display_hflip options, with the transform
        // ffmpeg's autorotate applies to them (checked by md5 of the output frames, see tests/probe.rs).
        let cases = [
            (matrix(1, 0, 0, 1), (0, false)),
            (matrix(-1, 0, 0, -1), (180, false)),
            (matrix(-1, 0, 0, 1), (0, true)),
            (matrix(0, -1, -1, 0), (90, true)),
            (matrix(1, 0, 0, -1), (180, true)),
            (matrix(0, 1, 1, 0), (270, true)),
        ];
        for (m, expected) in cases {
            assert_eq!(orientation_from_display_matrix(&m), expected, "{m:?}");
        }
    }

    #[test]
    fn degenerate_matrix_means_no_turn() {
        assert_eq!(orientation_from_display_matrix(&[0; 9]), (0, false));
    }

    #[test]
    fn image_containers() {
        for name in [
            "image2",
            "png_pipe",
            "jpeg_pipe",
            "webp_pipe",
            "gif",
            "apng",
            "webp_anim",
        ] {
            assert!(is_image_container(name), "{name}");
        }
        for name in ["mov,mp4,m4a,3gp,3g2,mj2", "matroska,webm", "avi", "mpegts"] {
            assert!(!is_image_container(name), "{name}");
        }
    }
}
