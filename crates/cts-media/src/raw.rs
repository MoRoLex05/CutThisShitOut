//! The only `unsafe` code of the probe and the frame index.
//!
//! `ffmpeg-next` has no safe accessor for these two FFmpeg fields, so they are read through raw pointers here.
//! Both are plain reads of memory that FFmpeg owns and keeps alive for the duration of the call.

use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi;
use ffmpeg_next::packet::Ref as _; // brings `Packet::as_ptr` into scope

/// True if the container marks this packet "discard": the decoder decodes it (other frames may refer to it)
/// but never outputs it. MP4 edit lists do this, for example after a stream-copy cut that started between
/// keyframes. `ffprobe -show_frames` does not list such frames, so the frame index doesn't either.
///
/// `Packet::flags()` cannot be used: it keeps only the KEY and CORRUPT bits and drops DISCARD.
pub(crate) fn packet_is_discarded(packet: &ffmpeg::Packet) -> bool {
    // SAFETY: `as_ptr` returns the address of the `AVPacket` stored inside `packet`, which is valid for as
    // long as `packet` is borrowed. We only read the integer field `flags`.
    let flags = unsafe { (*packet.as_ptr()).flags };
    flags & ffi::AV_PKT_FLAG_DISCARD != 0
}

/// Bits per colour sample of a pixel format (8 for `yuv420p`, 10 for `yuv420p10le`), or `None` if FFmpeg
/// has no description of the format.
pub(crate) fn pixel_format_bit_depth(format: ffmpeg::format::Pixel) -> Option<u8> {
    let descriptor = format.descriptor()?;
    // SAFETY: `descriptor` wraps a non-null pointer returned by `av_pix_fmt_desc_get`. It points into a
    // static table inside libavutil that is never freed or changed. `comp` is a fixed array of 4 entries,
    // so index 0 always exists; we only read the integer field `depth`.
    let depth = unsafe { (*descriptor.as_ptr()).comp[0].depth };
    u8::try_from(depth).ok().filter(|&bits| bits > 0)
}
