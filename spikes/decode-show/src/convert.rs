//! Turning a decoded frame into a preview frame: scaled to at most `max_side` pixels on the long
//! side, turned upright, packed into one buffer that GTK can wrap as a memory texture.
//! NV12 for 4:2:0 video (the GPU converts YUV -> RGB), RGBA for everything else (GIF, WebP).

use crate::probe::Rotation;
use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::Pixel;
use ffmpeg_next::software::scaling;
use md5::{Digest, Md5};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Y plane (width x height bytes), then interleaved UV plane (width x height/2 bytes).
    Nv12,
    /// 4 bytes per pixel, R G B A, alpha NOT premultiplied.
    Rgba,
}

/// Colour description as ITU-T H.273 ("CICP") code points, which is what both FFmpeg's AVFrame
/// fields and GTK's `GdkCicpParams` use. BT.709 = 1 for primaries, transfer and matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Colour {
    pub primaries: u32,
    pub transfer: u32,
    pub matrix: u32,
    pub full_range: bool,
}

pub struct PreviewFrame {
    pub pts: i64,
    /// Presentation time in ADR 0005 ticks.
    pub ticks: i64,
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    pub colour: Colour,
    pub data: Vec<u8>,
}

/// Reads the colour fields of a decoded frame, filling in common defaults when the file doesn't say
/// (HD and larger -> BT.709, smaller -> BT.601; YUV without a range flag -> limited range).
pub fn colour_of(frame: &ffmpeg::frame::Video) -> Colour {
    // SAFETY: plain field reads.
    let (p, t, m, r) = unsafe {
        let f = frame.as_ptr();
        (
            (*f).color_primaries as u32,
            (*f).color_trc as u32,
            (*f).colorspace as u32,
            (*f).color_range as u32,
        )
    };
    const UNSPECIFIED: u32 = 2;
    let hd = frame.height() >= 720 || frame.width() >= 1280;
    Colour {
        primaries: if p == UNSPECIFIED || p == 0 { if hd { 1 } else { 6 } } else { p },
        transfer: if t == UNSPECIFIED || t == 0 { 1 } else { t },
        matrix: if m == UNSPECIFIED { if hd { 1 } else { 6 } } else { m },
        // AVCOL_RANGE_JPEG = 2 means full range; 0 (unknown) and 1 (MPEG) mean limited.
        full_range: r == 2,
    }
}

/// Output size for a stored size: fit the *displayed* (upright) picture into max_side, never
/// upscale, keep both sides even (NV12 needs that).
pub fn preview_size(w: u32, h: u32, rot: Rotation, max_side: u32) -> (u32, u32) {
    let (dw, dh) = if rot.swaps_axes() { (h, w) } else { (w, h) };
    let long = dw.max(dh);
    let (sw, sh) = if long > max_side {
        // Integer maths: w * max_side / long, rounded to nearest.
        ((w * max_side + long / 2) / long, (h * max_side + long / 2) / long)
    } else {
        (w, h)
    };
    (sw.max(2) & !1, sh.max(2) & !1)
}

pub struct PreviewConverter {
    max_side: u32,
    rotation: Rotation,
    /// swscale context, rebuilt only when the input size/format changes.
    scaler: Option<((Pixel, u32, u32), scaling::Context)>,
    scaled: ffmpeg::frame::Video,
}

impl PreviewConverter {
    pub fn new(max_side: u32, rotation: Rotation) -> Self {
        PreviewConverter {
            max_side,
            rotation,
            scaler: None,
            scaled: ffmpeg::frame::Video::empty(),
        }
    }

    pub fn convert(
        &mut self,
        frame: &ffmpeg::frame::Video,
        pts: i64,
        ticks: i64,
    ) -> Result<PreviewFrame, ffmpeg::Error> {
        let (w, h, fmt) = (frame.width(), frame.height(), frame.format());
        let layout = match fmt {
            Pixel::NV12 | Pixel::YUV420P | Pixel::YUVJ420P => Layout::Nv12,
            _ => Layout::Rgba,
        };
        let (tw, th) = preview_size(w, h, self.rotation, self.max_side);
        let out_fmt = if layout == Layout::Nv12 { Pixel::NV12 } else { Pixel::RGBA };

        // 1. Scale (and convert yuv420p -> NV12 or anything -> RGBA) with swscale.
        if self.scaler.as_ref().map(|(k, _)| *k) != Some((fmt, w, h)) {
            let ctx = scaling::Context::get(fmt, w, h, out_fmt, tw, th, scaling::Flags::BILINEAR)?;
            self.scaler = Some(((fmt, w, h), ctx));
            self.scaled = ffmpeg::frame::Video::empty();
        }
        let (_, scaler) = self.scaler.as_mut().unwrap();
        scaler.run(frame, &mut self.scaled)?;
        let s = &self.scaled;

        // 2. Turn upright while packing into one tightly packed buffer.
        let rot = self.rotation;
        let (ow, oh) = if rot.swaps_axes() { (th, tw) } else { (tw, th) };
        let (tw, th) = (tw as usize, th as usize);
        let data = match layout {
            Layout::Nv12 => {
                let y_len = ow as usize * oh as usize;
                let mut buf = vec![0u8; y_len * 3 / 2];
                let (y_out, uv_out) = buf.split_at_mut(y_len);
                rotate_plane::<u8>(s.data(0), s.stride(0), tw, th, y_out, rot);
                // UV plane: half width/height, each element is a (U, V) byte pair.
                let (uv_in, _) = s.data(1).as_chunks::<2>();
                let (uv_out, _) = uv_out.as_chunks_mut::<2>();
                rotate_plane::<[u8; 2]>(uv_in, s.stride(1) / 2, tw / 2, th / 2, uv_out, rot);
                buf
            }
            Layout::Rgba => {
                let mut buf = vec![0u8; ow as usize * oh as usize * 4];
                let (px_in, _) = s.data(0).as_chunks::<4>();
                let (px_out, _) = buf.as_chunks_mut::<4>();
                rotate_plane::<[u8; 4]>(px_in, s.stride(0) / 4, tw, th, px_out, rot);
                buf
            }
        };
        Ok(PreviewFrame {
            pts,
            ticks,
            width: ow,
            height: oh,
            layout,
            colour: colour_of(frame),
            data,
        })
    }
}

/// Copies a `w` x `h` plane (row stride `stride` elements) into the tightly packed `dst`,
/// turning it by `rot`. Works in 32x32 blocks so that reads and writes both stay in the CPU cache.
fn rotate_plane<T: Copy>(src: &[T], stride: usize, w: usize, h: usize, dst: &mut [T], rot: Rotation) {
    if rot == Rotation::None {
        for y in 0..h {
            dst[y * w..(y + 1) * w].copy_from_slice(&src[y * stride..y * stride + w]);
        }
        return;
    }
    const B: usize = 32;
    let out_w = if rot.swaps_axes() { h } else { w };
    for by in (0..h).step_by(B) {
        for bx in (0..w).step_by(B) {
            for y in by..(by + B).min(h) {
                let row = &src[y * stride..y * stride + w];
                for x in bx..(bx + B).min(w) {
                    // Where source pixel (x, y) lands in the output picture.
                    let (ox, oy) = match rot {
                        Rotation::Cw90 => (h - 1 - y, x),
                        Rotation::Ccw90 => (y, w - 1 - x),
                        Rotation::R180 => (w - 1 - x, h - 1 - y),
                        Rotation::None => unreachable!(),
                    };
                    dst[oy * out_w + ox] = row[x];
                }
            }
        }
    }
}

/// MD5 of a decoded frame in the same byte layout as `ffmpeg -f framemd5` (rows without padding,
/// planes one after the other). NV12 from VAAPI is hashed as yuv420p (U and V de-interleaved), so a
/// GPU-decoded frame matches the software decoder's checksum if the pixels are identical.
pub fn frame_md5(frame: &ffmpeg::frame::Video) -> String {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut md5 = Md5::new();
    let rows = |md5: &mut Md5, plane: usize, row_bytes: usize, rows: usize| {
        let (d, s) = (frame.data(plane), frame.stride(plane));
        for y in 0..rows {
            md5.update(&d[y * s..y * s + row_bytes]);
        }
    };
    match frame.format() {
        Pixel::YUV420P | Pixel::YUVJ420P => {
            rows(&mut md5, 0, w, h);
            rows(&mut md5, 1, cw, ch);
            rows(&mut md5, 2, cw, ch);
        }
        // Animated WebP decodes to this (Y, U, V, then a full-size alpha plane).
        Pixel::YUVA420P => {
            rows(&mut md5, 0, w, h);
            rows(&mut md5, 1, cw, ch);
            rows(&mut md5, 2, cw, ch);
            rows(&mut md5, 3, w, h);
        }
        Pixel::NV12 => {
            rows(&mut md5, 0, w, h);
            let (d, s) = (frame.data(1), frame.stride(1));
            for comp in 0..2 {
                let mut line = Vec::with_capacity(cw);
                for y in 0..ch {
                    line.clear();
                    line.extend((0..cw).map(|x| d[y * s + 2 * x + comp]));
                    md5.update(&line);
                }
            }
        }
        // Packed formats with 4 bytes per pixel (GIF: bgra, WebP: argb).
        _ => rows(&mut md5, 0, w * 4, h),
    }
    format!("{:x}", md5.finalize())
}
