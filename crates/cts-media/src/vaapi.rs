//! VAAPI hardware decoding, and every other raw FFmpeg call of the video decoder: the only `unsafe` code of
//! [`crate::video`] and [`crate::scale`] lives here, so it can be reviewed in one place.
//!
//! The VAAPI pattern follows FFmpeg's `doc/examples/hw_decode.c` (ported from spike S2):
//! 1. open a VAAPI device ([`VaapiDevice::open`], `av_hwdevice_ctx_create`),
//! 2. give the decoder a reference to it plus a `get_format` callback that picks the VAAPI pixel format when
//!    the decoder offers it ([`attach`]),
//! 3. copy only the frames we really need from GPU memory to RAM ([`download`]); 8-bit 4:2:0 video arrives
//!    as NV12.
//!
//! If the GPU cannot decode a stream (wrong profile, 10-bit on older chips, 4:4:4), FFmpeg either doesn't
//! offer VAAPI or its set-up fails; FFmpeg then asks `get_format` again without it and the decoder silently
//! runs in software. Frames then arrive in RAM already, which [`is_hw_frame`] tells apart.
//!
//! Besides VAAPI, three small things that `ffmpeg-next` has no safe API for: seeking to a timestamp of one
//! stream ([`seek_stream`]), reading a pixel format's flags ([`pixel_format_flags`]), and letting a swscale
//! context move to another thread ([`Scaler`]).

use std::ptr;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi;
use ffmpeg_next::software::scaling;

/// A reference to an open VAAPI device (the first render node, normally `/dev/dri/renderD128`).
///
/// Dropping it gives the reference back; decoders that were given the device keep their own reference.
pub(crate) struct VaapiDevice {
    buffer: *mut ffi::AVBufferRef,
}

// SAFETY: an `AVBufferRef` to a hardware device context is reference-counted with atomic counters, and the
// VAAPI device context may be used from any thread. We never use one `VaapiDevice` from two threads at once
// (it is not `Sync`), so moving it to another thread is fine.
unsafe impl Send for VaapiDevice {}

impl VaapiDevice {
    /// Opens the default VAAPI device, or `None` if there is no usable GPU driver.
    pub(crate) fn open() -> Option<VaapiDevice> {
        let mut buffer: *mut ffi::AVBufferRef = ptr::null_mut();
        // SAFETY: `buffer` is a valid place for FFmpeg to write a new reference to; null device name and
        // options mean "the default device". On failure FFmpeg leaves `buffer` null and returns < 0.
        let result = unsafe {
            ffi::av_hwdevice_ctx_create(
                &mut buffer,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                ptr::null(),
                ptr::null_mut(),
                0,
            )
        };
        if result >= 0 && !buffer.is_null() {
            Some(VaapiDevice { buffer })
        } else {
            None
        }
    }
}

impl Drop for VaapiDevice {
    fn drop(&mut self) {
        // SAFETY: we own exactly one reference, created in `open`. `av_buffer_unref` releases it and sets
        // the pointer to null, so it can't be released twice.
        unsafe { ffi::av_buffer_unref(&mut self.buffer) };
    }
}

/// True if this decoder can use a VAAPI device (FFmpeg's h264, hevc, vp9, av1, ... decoders can; gif, png,
/// webp can't). Whether the GPU supports the stream's profile is only known once decoding starts.
pub(crate) fn codec_supports_vaapi(codec: &ffmpeg::Codec) -> bool {
    let mut position = 0;
    loop {
        // SAFETY: `codec.as_ptr()` is a valid codec descriptor from libavcodec. The function returns null
        // after the last entry, so any `position` is allowed.
        let config = unsafe { ffi::avcodec_get_hw_config(codec.as_ptr(), position) };
        if config.is_null() {
            return false;
        }
        // SAFETY: a non-null config points to static, read-only data inside libavcodec.
        let (methods, device_type) = unsafe { ((*config).methods, (*config).device_type) };
        let uses_device = methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0;
        if uses_device && device_type == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI {
            return true;
        }
        position += 1;
    }
}

/// Connects a decoder context to the VAAPI device. Call it before the decoder is opened.
pub(crate) fn attach(context: &mut ffmpeg::codec::context::Context, device: &VaapiDevice) {
    // SAFETY: `context` wraps a valid `AVCodecContext` that we own; it is not opened yet (the caller opens
    // it afterwards), which is when FFmpeg allows setting `hw_device_ctx` and `get_format`. The decoder
    // keeps its own new reference (`av_buffer_ref`) and releases it when the context is freed, so `device`
    // may be dropped independently.
    unsafe {
        let raw = context.as_mut_ptr();
        (*raw).hw_device_ctx = ffi::av_buffer_ref(device.buffer);
        (*raw).get_format = Some(pick_vaapi_format);
    }
}

/// FFmpeg calls this with the pixel formats the decoder can produce for the stream, ending with `NONE`.
/// Picks VAAPI when offered; otherwise FFmpeg's normal software choice (= software fallback).
unsafe extern "C" fn pick_vaapi_format(
    context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a valid context and a list that ends with AV_PIX_FMT_NONE, so every read up to
    // and including the terminator is inside the list.
    unsafe {
        let mut current = formats;
        while *current != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *current == ffi::AVPixelFormat::AV_PIX_FMT_VAAPI {
                return *current;
            }
            current = current.add(1);
        }
        ffi::avcodec_default_get_format(context, formats)
    }
}

/// True if the frame lives in GPU memory (a VAAPI surface) and must be downloaded before use.
pub(crate) fn is_hw_frame(frame: &ffmpeg::frame::Video) -> bool {
    // SAFETY: `as_ptr` points to the `AVFrame` owned by `frame`, valid while `frame` is borrowed; we only
    // read the integer field `format`.
    let format = unsafe { (*frame.as_ptr()).format };
    format == ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as i32
}

/// Copies a VAAPI frame into RAM (NV12 for 8-bit video, P010 for 10-bit), keeping timestamps and colour
/// fields.
pub(crate) fn download(
    hw_frame: &ffmpeg::frame::Video,
) -> Result<ffmpeg::frame::Video, ffmpeg::Error> {
    let mut frame = ffmpeg::frame::Video::empty();
    // SAFETY: both pointers come from frames we own or borrow and are valid for the call. `frame` is empty,
    // so `av_hwframe_transfer_data` allocates its buffers in the GPU frame's download format; it never
    // writes to `hw_frame`. `av_frame_copy_props` copies pts, colour fields and side data.
    unsafe {
        let result = ffi::av_hwframe_transfer_data(frame.as_mut_ptr(), hw_frame.as_ptr(), 0);
        if result < 0 {
            return Err(ffmpeg::Error::from(result));
        }
        let result = ffi::av_frame_copy_props(frame.as_mut_ptr(), hw_frame.as_ptr());
        if result < 0 {
            return Err(ffmpeg::Error::from(result));
        }
    }
    Ok(frame)
}

/// Moves the demuxer to the keyframe whose decode timestamp is `dts` (in the stream's time base, taken from
/// the frame index). "Backward" means the last keyframe at or before `dts`, which is that keyframe itself.
///
/// `ffmpeg-next`'s own `seek` always works in microseconds on the whole file, which can miss the exact
/// keyframe by rounding; this one uses the stream's own timestamps.
pub(crate) fn seek_stream(
    input: &mut ffmpeg::format::context::Input,
    stream_index: usize,
    dts: i64,
) -> Result<(), ffmpeg::Error> {
    let stream = i32::try_from(stream_index).map_err(|_| ffmpeg::Error::StreamNotFound)?;
    // SAFETY: `input.as_mut_ptr()` is the open `AVFormatContext` owned by `input`, valid for the call; the
    // stream number exists (the caller took it from this file).
    let result =
        unsafe { ffi::av_seek_frame(input.as_mut_ptr(), stream, dts, ffi::AVSEEK_FLAG_BACKWARD) };
    if result < 0 {
        Err(ffmpeg::Error::from(result))
    } else {
        Ok(())
    }
}

/// What a pixel format is made of, from FFmpeg's description of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PixelFormatFlags {
    /// Red, green and blue samples (otherwise YUV or grey).
    pub(crate) rgb: bool,
    /// Has an alpha (transparency) channel.
    pub(crate) alpha: bool,
    /// Colours come from a palette (8-bit GIF-style images).
    pub(crate) palette: bool,
}

/// The flags of `format`, or `None` if FFmpeg has no description of it.
pub(crate) fn pixel_format_flags(format: ffmpeg::format::Pixel) -> Option<PixelFormatFlags> {
    let descriptor = format.descriptor()?;
    // SAFETY: `descriptor` wraps a non-null pointer into a static table inside libavutil that is never
    // freed or changed; we only read the integer field `flags`.
    let flags = unsafe { (*descriptor.as_ptr()).flags };
    let has = |bit: i32| flags & bit as u64 != 0;
    Some(PixelFormatFlags {
        rgb: has(ffi::AV_PIX_FMT_FLAG_RGB),
        alpha: has(ffi::AV_PIX_FMT_FLAG_ALPHA),
        palette: has(ffi::AV_PIX_FMT_FLAG_PAL),
    })
}

/// A swscale context (scaling and pixel-format conversion) that may move to another thread.
///
/// `ffmpeg-next`'s `scaling::Context` is not `Send`, which would make the whole decoder stuck on the thread
/// that created it.
pub(crate) struct Scaler(scaling::Context);

// SAFETY: a swscale context holds only its own tables and buffers, no thread-local state, so it can be used
// from any thread as long as only one thread uses it at a time. `Scaler` is not `Sync`, and `run` takes
// `&mut self`, so that is guaranteed.
unsafe impl Send for Scaler {}

impl Scaler {
    pub(crate) fn new(
        input: (ffmpeg::format::Pixel, u32, u32),
        output: (ffmpeg::format::Pixel, u32, u32),
    ) -> Result<Scaler, ffmpeg::Error> {
        let (in_format, in_width, in_height) = input;
        let (out_format, out_width, out_height) = output;
        let context = scaling::Context::get(
            in_format,
            in_width,
            in_height,
            out_format,
            out_width,
            out_height,
            scaling::Flags::BILINEAR,
        )?;
        Ok(Scaler(context))
    }

    /// Takes the input's brightness as limited range, like the output, so it stays as it is. Without this,
    /// swscale reads grey as full range whatever the file says.
    pub(crate) fn set_limited_input(&mut self) {
        // SAFETY: the context is valid for as long as `self`. `sws_getCoefficients` returns a pointer to a static
        // table of the four numbers that `sws_setColorspaceDetails` reads.
        unsafe {
            let table = ffi::sws_getCoefficients(ffi::SWS_CS_DEFAULT);
            ffi::sws_setColorspaceDetails(
                self.0.as_mut_ptr(),
                table,
                0,
                table,
                0,
                0,
                1 << 16,
                1 << 16,
            );
        }
    }

    pub(crate) fn run(
        &mut self,
        input: &ffmpeg::frame::Video,
        output: &mut ffmpeg::frame::Video,
    ) -> Result<(), ffmpeg::Error> {
        self.0.run(input, output)
    }
}
