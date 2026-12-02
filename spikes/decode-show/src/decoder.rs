//! A video decoder for one file: sequential decoding plus keyframe seeking.
//! Hardware (VAAPI) when asked for and possible, software otherwise.

use crate::vaapi::{self, VaapiDevice};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi as ff;

pub struct VideoDecoder {
    input: ffmpeg::format::context::Input,
    stream_index: usize,
    decoder: ffmpeg::decoder::Video,
    /// Keeps the GPU device alive for as long as the decoder exists.
    _device: Option<VaapiDevice>,
    /// True when the decoder was set up for VAAPI (frames may still come in software if the GPU
    /// refused this stream; see `Decoded::was_hw`).
    pub hw_attached: bool,
    eof_sent: bool,
    pub time_base: (i32, i32),
    /// Kept so the decoder can be reopened when a demuxer cannot seek (animated WebP).
    reopen_args: (String, bool, usize),
    /// How often a seek had to fall back to reopening the file.
    pub reopens: usize,
}

/// One decoded frame, always in RAM (downloaded from the GPU if needed).
pub struct Decoded {
    pub pts: i64,
    pub frame: ffmpeg::frame::Video,
    pub was_hw: bool,
}

impl VideoDecoder {
    /// `hw`: try VAAPI. `threads`: software decoder threads (ADR 0003 caps playback at 2).
    pub fn open(path: &str, hw: bool, threads: usize) -> Result<Self, ffmpeg::Error> {
        let input = ffmpeg::format::input(&path)?;
        let st = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or(ffmpeg::Error::StreamNotFound)?;
        let stream_index = st.index();
        let tb = st.time_base();
        let mut ctx = ffmpeg::codec::context::Context::from_parameters(st.parameters())?;
        let codec = ffmpeg::decoder::find(ctx.id()).ok_or(ffmpeg::Error::DecoderNotFound)?;

        let mut device = None;
        if hw && vaapi::codec_supports_vaapi(&codec) {
            device = VaapiDevice::open();
            if let Some(dev) = &device {
                // SAFETY: the context is not opened yet.
                unsafe { vaapi::attach(ctx.as_mut_ptr(), dev) };
            }
        }
        let hw_attached = device.is_some();
        // With VAAPI the GPU does the work; one CPU thread is enough. In software, use frame threads.
        ctx.set_threading(ffmpeg::codec::threading::Config {
            kind: ffmpeg::codec::threading::Type::Frame,
            count: if hw_attached { 1 } else { threads },
        });
        let decoder = ctx.decoder().open_as(codec)?.video()?;
        Ok(VideoDecoder {
            input,
            stream_index,
            decoder,
            _device: device,
            hw_attached,
            eof_sent: false,
            time_base: (tb.numerator(), tb.denominator()),
            reopen_args: (path.to_string(), hw, threads),
            reopens: 0,
        })
    }

    /// Next frame in presentation order, downloaded to RAM. `None` at the end of the stream.
    pub fn next_frame(&mut self) -> Result<Option<Decoded>, ffmpeg::Error> {
        self.next_frame_inner(true)
    }

    /// Like `next_frame`, but leaves VAAPI frames on the GPU (benchmark of pure decode speed).
    pub fn next_frame_no_download(&mut self) -> Result<Option<Decoded>, ffmpeg::Error> {
        self.next_frame_inner(false)
    }

    fn next_frame_inner(&mut self, download: bool) -> Result<Option<Decoded>, ffmpeg::Error> {
        loop {
            // 1. Ask the decoder for a finished frame.
            let mut frame = ffmpeg::frame::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    let pts = frame.pts().or(frame.timestamp()).unwrap_or(i64::MIN);
                    let was_hw = vaapi::is_hw_frame(&frame);
                    let frame = if was_hw && download { vaapi::download(&frame)? } else { frame };
                    return Ok(Some(Decoded { pts, frame, was_hw }));
                }
                Err(ffmpeg::Error::Eof) => return Ok(None),
                Err(ffmpeg::Error::Other { errno }) if errno == libc::EAGAIN => {}
                Err(e) => return Err(e),
            }
            // 2. It needs more input: feed it the next packet of our stream (or end-of-stream).
            if self.eof_sent {
                return Ok(None);
            }
            let mut packet = ffmpeg::Packet::empty();
            loop {
                match packet.read(&mut self.input) {
                    Ok(()) if packet.stream() == self.stream_index => {
                        self.decoder.send_packet(&packet)?;
                        break;
                    }
                    Ok(()) => continue, // audio or other stream
                    Err(ffmpeg::Error::Eof) => {
                        self.decoder.send_eof()?;
                        self.eof_sent = true;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }

    /// Starts over from the first frame by reopening the file. Needed because some demuxers
    /// (animated WebP in FFmpeg 9.1) report success for `av_seek_frame` but then deliver no
    /// frames. Cheap for the small files where this happens.
    pub fn rewind(&mut self) -> Result<(), ffmpeg::Error> {
        let (path, hw, threads) = self.reopen_args.clone();
        let reopens = self.reopens + 1;
        *self = VideoDecoder::open(&path, hw, threads)?;
        self.reopens = reopens;
        Ok(())
    }

    /// Jumps to the keyframe whose decode timestamp is `key_dts` (taken from the frame index) and
    /// resets the decoder. The next `next_frame` starts decoding at that keyframe.
    pub fn seek_to_keyframe(&mut self, key_dts: i64) -> Result<(), ffmpeg::Error> {
        // SAFETY: av_seek_frame on our own open input; the timestamp is in the stream's time base.
        // BACKWARD = "the last keyframe at or before this time", which is the keyframe itself.
        let ret = unsafe {
            ff::av_seek_frame(
                self.input.as_mut_ptr(),
                self.stream_index as i32,
                key_dts,
                ff::AVSEEK_FLAG_BACKWARD as i32,
            )
        };
        if ret < 0 {
            return Err(ffmpeg::Error::from(ret));
        }
        // Throw away frames the decoder still holds from before the jump.
        self.decoder.flush();
        self.eof_sent = false;
        Ok(())
    }
}
