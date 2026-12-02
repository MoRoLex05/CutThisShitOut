//! VAAPI hardware decoding: the only `unsafe`-heavy part of the spike.
//!
//! The pattern follows FFmpeg's `doc/examples/hw_decode.c`:
//! 1. create a VAAPI device (`av_hwdevice_ctx_create`),
//! 2. give the decoder a reference to it (`hw_device_ctx`) plus a `get_format` callback that picks
//!    the VAAPI pixel format when the decoder offers it,
//! 3. after decoding, copy each frame from GPU memory to RAM (`av_hwframe_transfer_data`);
//!    VAAPI gives NV12 for 8-bit 4:2:0 video.
//! If the GPU cannot decode the stream (wrong codec/profile, 10-bit on the HD 520), FFmpeg does not
//! offer VAAPI or its hwaccel init fails; it then retries `get_format` without it and the decoder
//! silently runs in software. Frames then arrive in RAM already, so the caller just checks the format.

use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi as ff;
use std::ptr;

/// A reference to an open VAAPI device (`/dev/dri/renderD128` by default).
pub struct VaapiDevice(*mut ff::AVBufferRef);

// SAFETY: an AVBufferRef to a hw device context is reference-counted and thread-safe to move;
// we never use it from two threads at once.
unsafe impl Send for VaapiDevice {}

impl VaapiDevice {
    /// Opens the default VAAPI device, or `None` if there is no usable GPU driver.
    pub fn open() -> Option<Self> {
        let mut device: *mut ff::AVBufferRef = ptr::null_mut();
        // SAFETY: FFmpeg writes a new reference into `device` on success.
        let ret = unsafe {
            ff::av_hwdevice_ctx_create(
                &mut device,
                ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                ptr::null(),     // default device
                ptr::null_mut(), // no options
                0,
            )
        };
        (ret >= 0 && !device.is_null()).then_some(VaapiDevice(device))
    }
}

impl Drop for VaapiDevice {
    fn drop(&mut self) {
        // SAFETY: we own exactly one reference; unref sets the pointer to null.
        unsafe { ff::av_buffer_unref(&mut self.0) };
    }
}

/// Does this decoder support VAAPI through a device context?
pub fn codec_supports_vaapi(codec: &ffmpeg::Codec) -> bool {
    let mut i = 0;
    loop {
        // SAFETY: avcodec_get_hw_config returns null after the last entry.
        let cfg = unsafe { ff::avcodec_get_hw_config(codec.as_ptr(), i) };
        if cfg.is_null() {
            return false;
        }
        // SAFETY: non-null config pointers point to static data inside libavcodec.
        let (methods, device_type) = unsafe { ((*cfg).methods, (*cfg).device_type) };
        if methods & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0
            && device_type == ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI
        {
            return true;
        }
        i += 1;
    }
}

/// Connects a decoder context (before it is opened) to the VAAPI device.
///
/// SAFETY: `ctx` must be a valid, not yet opened AVCodecContext.
pub unsafe fn attach(ctx: *mut ff::AVCodecContext, device: &VaapiDevice) {
    unsafe {
        // The decoder keeps its own reference, so `device` may be dropped independently.
        (*ctx).hw_device_ctx = ff::av_buffer_ref(device.0);
        (*ctx).get_format = Some(pick_vaapi_format);
    }
}

/// Called by the decoder with the list of pixel formats it can produce (ending with NONE).
unsafe extern "C" fn pick_vaapi_format(
    ctx: *mut ff::AVCodecContext,
    formats: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    unsafe {
        let mut p = formats;
        while *p != ff::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == ff::AVPixelFormat::AV_PIX_FMT_VAAPI {
                return *p;
            }
            p = p.add(1);
        }
        // VAAPI not offered: let FFmpeg choose its usual software format (= software fallback).
        ff::avcodec_default_get_format(ctx, formats)
    }
}

/// True if the frame lives in GPU memory (a VAAPI surface).
pub fn is_hw_frame(frame: &ffmpeg::frame::Video) -> bool {
    // SAFETY: plain field read.
    unsafe { (*frame.as_ptr()).format == ff::AVPixelFormat::AV_PIX_FMT_VAAPI as i32 }
}

/// Copies a VAAPI frame to RAM (NV12 for 8-bit video), keeping timestamps and colour info.
pub fn download(hw: &ffmpeg::frame::Video) -> Result<ffmpeg::frame::Video, ffmpeg::Error> {
    // SAFETY: `sw` is a fresh empty frame; transfer_data allocates its buffers. copy_props copies
    // pts, colour fields and side data from the GPU frame.
    unsafe {
        let mut sw = ffmpeg::frame::Video::empty();
        let ret = ff::av_hwframe_transfer_data(sw.as_mut_ptr(), hw.as_ptr(), 0);
        if ret < 0 {
            return Err(ffmpeg::Error::from(ret));
        }
        let ret = ff::av_frame_copy_props(sw.as_mut_ptr(), hw.as_ptr());
        if ret < 0 {
            return Err(ffmpeg::Error::from(ret));
        }
        Ok(sw)
    }
}

/// Like `download`, but copies into `sw`, reusing its buffers when size and format already match
/// (`av_hwframe_transfer_data` only allocates when `sw` has no buffers). Avoids a fresh 3 MB
/// allocation (and its page faults) for every 1080p frame.
pub fn download_into(hw: &ffmpeg::frame::Video, sw: &mut ffmpeg::frame::Video) -> Result<(), ffmpeg::Error> {
    // SAFETY: both frames are valid; transfer_data writes only into `sw`'s buffers.
    unsafe {
        let ret = ff::av_hwframe_transfer_data(sw.as_mut_ptr(), hw.as_ptr(), 0);
        if ret < 0 {
            return Err(ffmpeg::Error::from(ret));
        }
        let ret = ff::av_frame_copy_props(sw.as_mut_ptr(), hw.as_ptr());
        if ret < 0 {
            return Err(ffmpeg::Error::from(ret));
        }
    }
    Ok(())
}
