//! "What does the timeline look like at time t": the one function that preview and export share, so that what
//! you see is what you export (ADR 0003, "Compositing").
//!
//! [`render_frame`] is deterministic: the same timeline, time and size give the same pixels, whatever was
//! rendered before. It never drops frames and never fails: media that is missing or can't be read shows a
//! placeholder card, and [`Decoders::take_problems`] says why.
//!
//! The clip under the playhead is scaled to fit the canvas and centred on the background colour. Video (NV12)
//! stays NV12, with letterbox bars drawn in the video's own colour space, so its pixels are never converted.
//! Pictures (RGBA) are drawn over the background and come out opaque.
//!
//! Not drawn yet, because the MVP can't produce them: lower video layers, text, [`Look`] and fades.
//!
//! [`Look`]: cts_core::model::Look

use std::sync::Arc;

use cts_core::model::{ClipContent, Color};
use cts_core::time::Time;
use cts_media::probe::{CicpValue, ColourInfo, ColourRange};
use cts_media::video::Plane;
use cts_media::{DecodedFrame, FrameFormat};

pub use crate::playback::decoders::{Decoders, MediaProblem};

use crate::playback::cache::{CacheKey, FrameCache};
use crate::playback::decoders::Reach;
use crate::timeline::Timeline;

/// A finished picture in RAM. Cloning is cheap: the pixels are shared.
#[derive(Clone, Debug)]
pub struct Frame(Arc<FrameData>);

#[derive(Debug)]
struct FrameData {
    width: u32,
    height: u32,
    format: FrameFormat,
    planes: Vec<Plane>,
    data: Vec<u8>,
    colour: ColourInfo,
}

impl Frame {
    pub fn width(&self) -> u32 {
        self.0.width
    }

    pub fn height(&self) -> u32 {
        self.0.height
    }

    pub fn format(&self) -> FrameFormat {
        self.0.format
    }

    /// Two planes for NV12, one for RGBA; tightly packed.
    pub fn planes(&self) -> &[Plane] {
        &self.0.planes
    }

    /// The bytes of plane `number`. Panics if the plane doesn't exist.
    pub fn plane(&self, number: usize) -> &[u8] {
        let plane = self.0.planes[number];
        &self.0.data[plane.offset..plane.offset + plane.stride * plane.rows]
    }

    /// All planes, one after the other.
    pub fn data(&self) -> &[u8] {
        &self.0.data
    }

    /// How to read the colours. It is the file's own description for video, sRGB for RGBA. ADR 0003 has the
    /// preview replace the transfer of SDR video by sRGB.
    pub fn colour(&self) -> ColourInfo {
        self.0.colour
    }

    /// `true` if both are the same picture in memory, so a texture made from one can be reused.
    pub fn ptr_eq(&self, other: &Frame) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    fn size(&self) -> (u32, u32) {
        (self.0.width, self.0.height)
    }

    #[cfg(test)]
    pub(crate) fn test_rgba(size: (u32, u32)) -> Frame {
        Frame::rgba(size, vec![0; size.0 as usize * size.1 as usize * 4])
    }

    pub(crate) fn rgba((width, height): (u32, u32), data: Vec<u8>) -> Frame {
        Frame(Arc::new(FrameData {
            width,
            height,
            format: FrameFormat::Rgba,
            planes: vec![Plane {
                offset: 0,
                stride: width as usize * 4,
                rows: height as usize,
            }],
            data,
            colour: SRGB,
        }))
    }

    pub(crate) fn nv12((width, height): (u32, u32), data: Vec<u8>, colour: ColourInfo) -> Frame {
        let (stride, rows) = (width as usize, height as usize);
        Frame(Arc::new(FrameData {
            width,
            height,
            format: FrameFormat::Nv12,
            planes: vec![
                Plane {
                    offset: 0,
                    stride,
                    rows,
                },
                Plane {
                    offset: stride * rows,
                    stride,
                    rows: rows / 2,
                },
            ],
            data,
            colour,
        }))
    }
}

/// For `glib::Bytes::from_owned`.
impl AsRef<[u8]> for Frame {
    fn as_ref(&self) -> &[u8] {
        self.data()
    }
}

impl From<DecodedFrame> for Frame {
    fn from(frame: DecodedFrame) -> Frame {
        Frame(Arc::new(FrameData {
            width: frame.width,
            height: frame.height,
            format: frame.format,
            planes: frame.planes,
            data: frame.data,
            colour: frame.colour,
        }))
    }
}

/// sRGB, full range, no YUV matrix.
const SRGB: ColourInfo = ColourInfo {
    primaries: CicpValue {
        code: 1,
        name: Some("bt709"),
    },
    transfer: CicpValue {
        code: 13,
        name: Some("iec61966-2-1"),
    },
    matrix: CicpValue {
        code: 0,
        name: Some("gbr"),
    },
    range: ColourRange::Full,
};

/// The picture at timeline time `t`, exactly `size` pixels (rounded down to even numbers, at least 2×2).
///
/// `size` should have the aspect ratio of the sequence's canvas; the clip is fitted into `size` itself.
/// Rendering forward in time is much faster than jumping around.
pub fn render_frame(
    timeline: &Timeline,
    t: Time,
    size: (u32, u32),
    decoders: &mut Decoders,
) -> Frame {
    render(timeline, t, size, decoders, None, Reach::Exact)
}

/// [`render_frame`] with the preview's extras: a cache of decoded pictures, and permission to show a slightly
/// later picture while catching up.
pub(crate) fn render(
    timeline: &Timeline,
    t: Time,
    size: (u32, u32),
    decoders: &mut Decoders,
    cache: Option<&mut FrameCache>,
    reach: Reach,
) -> Frame {
    let size = even_size(size);
    let Some(sequence) = timeline.project.sequence() else {
        return decoders.canvas.solid(Color::default(), size);
    };
    let background = sequence.settings.background;
    // Bottom layer first, so the last one is on top.
    let top = sequence
        .active_at(t)
        .into_iter()
        .filter_map(|item| match item.content {
            ClipContent::Visual { media, .. } => Some((media, item.source_time)),
            _ => None,
        })
        .next_back();
    let Some((media, source_time)) = top else {
        return decoders.canvas.solid(background, size);
    };
    let Some(spot) = decoders.locate(timeline, media, source_time) else {
        return decoders.canvas.placeholder(size);
    };
    let area = fit(spot.size, size);
    // Decoders scale down while converting. Enlarging happens here, after blending, so that small animations
    // stay small in memory.
    let shrinks = area.0 <= spot.size.0 && area.1 <= spot.size.1;
    let output = shrinks.then_some(area);
    let key = |number| CacheKey {
        media,
        number,
        output,
    };
    let cached = cache
        .as_ref()
        .is_some_and(|c| c.contains(&key(spot.number)));
    let picture = match cache {
        Some(cache) if cached => cache.get(&key(spot.number)),
        cache => {
            let decoded = decoders.picture(media, spot, output, reach);
            if let (Some(cache), Some((number, picture))) = (cache, &decoded) {
                cache.insert(key(*number), picture.clone());
            }
            decoded.map(|(_, picture)| picture)
        }
    };
    match picture {
        Some(picture) => decoders.canvas.place(&picture, area, size, background),
        None => decoders.canvas.placeholder(size),
    }
}

/// Rounds down to even numbers, at least 2 (NV12 and H.264 need even sizes).
fn even_size((width, height): (u32, u32)) -> (u32, u32) {
    ((width & !1).max(2), (height & !1).max(2))
}

/// The largest even size with the aspect ratio of `picture` that fits into the even size `canvas`. A gap of
/// only two pixels is a rounding leftover, so the picture then fills the canvas.
pub(crate) fn fit(picture: (u32, u32), canvas: (u32, u32)) -> (u32, u32) {
    let (pw, ph) = (u64::from(picture.0.max(1)), u64::from(picture.1.max(1)));
    let (cw, ch) = (u64::from(canvas.0), u64::from(canvas.1));
    // `length × num / den`, rounded to the nearest even number.
    let side = |length: u64, num: u64, den: u64, limit: u64| {
        let even = (length * num + den) / (2 * den) * 2;
        if even + 2 >= limit {
            limit
        } else {
            even.max(2)
        }
    };
    let (width, height) = if cw * ph <= ch * pw {
        (cw, side(cw, ph, pw, ch))
    } else {
        (side(ch, pw, ph, cw), ch)
    };
    // Both are at most the canvas sides.
    (width as u32, height as u32)
}

/// Puts pictures on the background. Remembers its last results, because stills, gaps and slow animations ask
/// for the same picture again and again.
#[derive(Default)]
pub(crate) struct Canvas {
    solid: Option<(Color, Frame)>,
    placeholder: Option<Frame>,
    placed: Option<Placed>,
}

struct Placed {
    picture: Frame,
    size: (u32, u32),
    background: Color,
    result: Frame,
}

impl Canvas {
    fn solid(&mut self, color: Color, size: (u32, u32)) -> Frame {
        if let Some((old, frame)) = &self.solid
            && *old == color
            && frame.size() == size
        {
            return frame.clone();
        }
        let pixels = size.0 as usize * size.1 as usize;
        let frame = Frame::rgba(size, [color.r, color.g, color.b, 255].repeat(pixels));
        self.solid = Some((color, frame.clone()));
        frame
    }

    fn placeholder(&mut self, size: (u32, u32)) -> Frame {
        if let Some(frame) = &self.placeholder
            && frame.size() == size
        {
            return frame.clone();
        }
        let frame = draw_placeholder(size);
        self.placeholder = Some(frame.clone());
        frame
    }

    /// Scales `picture` to `area` and centres it on a canvas of `size`.
    fn place(
        &mut self,
        picture: &Frame,
        area: (u32, u32),
        size: (u32, u32),
        background: Color,
    ) -> Frame {
        if let Some(last) = &self.placed
            && last.picture.ptr_eq(picture)
            && last.size == size
            && last.background == background
        {
            return last.result.clone();
        }
        let result = match picture.format() {
            FrameFormat::Nv12 if picture.size() == size => return picture.clone(),
            FrameFormat::Nv12 => place_nv12(picture, area, size, background),
            FrameFormat::Rgba => place_rgba(picture, area, size, background),
        };
        self.placed = Some(Placed {
            picture: picture.clone(),
            size,
            background,
            result: result.clone(),
        });
        result
    }
}

fn place_nv12(picture: &Frame, area: (u32, u32), size: (u32, u32), background: Color) -> Frame {
    let (pw, ph) = (picture.width() as usize, picture.height() as usize);
    let (aw, ah) = (area.0 as usize, area.1 as usize);
    let (width, height) = (size.0 as usize, size.1 as usize);
    let (luma, _) = picture.plane(0).as_chunks::<1>();
    let (chroma, _) = picture.plane(1).as_chunks::<2>();
    let enlarged = (picture.size() != area).then(|| {
        (
            enlarge(luma, (pw, ph), (aw, ah)),
            enlarge(chroma, (pw / 2, ph / 2), (aw / 2, ah / 2)),
        )
    });
    let (luma, chroma) = match &enlarged {
        Some((luma, chroma)) => (&luma[..], &chroma[..]),
        None => (luma, chroma),
    };
    let [y, u, v] = yuv(background, &picture.colour());
    let mut data = vec![y; width * height];
    data.extend([u, v].repeat(width * height / 4));
    let (luma_out, chroma_out) = data.split_at_mut(width * height);
    paste(luma, (aw, ah), luma_out.as_chunks_mut().0, (width, height));
    paste(
        chroma,
        (aw / 2, ah / 2),
        chroma_out.as_chunks_mut().0,
        (width / 2, height / 2),
    );
    Frame::nv12(size, data, picture.colour())
}

fn place_rgba(picture: &Frame, area: (u32, u32), size: (u32, u32), background: Color) -> Frame {
    let back = [background.r, background.g, background.b];
    // Blend before enlarging: the colour of transparent pixels must not bleed into their neighbours.
    let mut pixels: Vec<[u8; 4]> = picture.plane(0).as_chunks::<4>().0.to_vec();
    blend_over(&mut pixels, back);
    let from = (picture.width() as usize, picture.height() as usize);
    let area = (area.0 as usize, area.1 as usize);
    if from != area {
        pixels = enlarge(&pixels, from, area);
    }
    let canvas = (size.0 as usize, size.1 as usize);
    let mut data = [back[0], back[1], back[2], 255].repeat(canvas.0 * canvas.1);
    paste(&pixels, area, data.as_chunks_mut().0, canvas);
    Frame::rgba(size, data)
}

/// Puts RGBA pixels on a colour, which makes them opaque.
pub(crate) fn blend_over(pixels: &mut [[u8; 4]], back: [u8; 3]) {
    for pixel in pixels {
        let alpha = u32::from(pixel[3]);
        if alpha < 255 {
            for (value, back) in pixel.iter_mut().zip(back) {
                let sum = u32::from(*value) * alpha + u32::from(back) * (255 - alpha);
                *value = ((sum + 127) / 255) as u8;
            }
            pixel[3] = 255;
        }
    }
}

/// Copies a packed plane into the middle of a larger one. NV12 offsets are the same in both planes because the
/// luma offset is rounded down to twice the chroma offset.
fn paste<const N: usize>(
    from: &[[u8; N]],
    (width, height): (usize, usize),
    to: &mut [[u8; N]],
    (to_width, to_height): (usize, usize),
) {
    let even = |space: usize| if N == 2 { space / 2 } else { space / 4 * 2 };
    let (left, top) = (even(to_width - width), even(to_height - height));
    let rows = to.chunks_exact_mut(to_width).skip(top);
    for (row_out, row) in rows.zip(from.chunks_exact(width)) {
        row_out[left..left + width].copy_from_slice(row);
    }
}

/// Bilinear scaling of a packed plane with `N` bytes per sample. Meant for enlarging: when shrinking a lot it
/// would skip source pixels.
fn enlarge<const N: usize>(
    from: &[[u8; N]],
    (width, height): (usize, usize),
    (to_width, to_height): (usize, usize),
) -> Vec<[u8; N]> {
    // For each output position: the two source positions around it and the weight (0..=255) of the second.
    let map = |length: usize, to_length: usize| -> Vec<(usize, usize, u32)> {
        (0..to_length)
            .map(|i| {
                let centre = (2 * i + 1) * length * 128 / to_length;
                let position = centre.saturating_sub(128).min((length - 1) * 256);
                let first = position / 256;
                (first, (first + 1).min(length - 1), (position % 256) as u32)
            })
            .collect()
    };
    let columns = map(width, to_width);
    let mut out = Vec::with_capacity(to_width * to_height);
    for (first, second, down) in map(height, to_height) {
        let upper = &from[first * width..(first + 1) * width];
        let lower = &from[second * width..(second + 1) * width];
        out.extend(columns.iter().map(|&(left, right, across)| {
            let (a, b, c, d) = (&upper[left], &upper[right], &lower[left], &lower[right]);
            std::array::from_fn(|i| {
                let top = u32::from(a[i]) * (256 - across) + u32::from(b[i]) * across;
                let bottom = u32::from(c[i]) * (256 - across) + u32::from(d[i]) * across;
                ((top * (256 - down) + bottom * down + 32768) >> 16) as u8
            })
        }));
    }
    out
}

/// The weights of red and blue in the brightness, for a code of ITU-T H.273 (matrix coefficients).
pub(crate) fn luma_weights(matrix_code: u32) -> (f64, f64) {
    match matrix_code {
        4 => (0.30, 0.11),
        5 | 6 => (0.299, 0.114),
        7 => (0.212, 0.087),
        9 | 10 => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    }
}

/// `color` as Y, U, V in the matrix and range of `colour`.
fn yuv(color: Color, colour: &ColourInfo) -> [u8; 3] {
    let (red, blue) = luma_weights(colour.matrix.code);
    let [r, g, b] = [color.r, color.g, color.b].map(|v| f64::from(v) / 255.0);
    let y = red * r + (1.0 - red - blue) * g + blue * b;
    let u = (b - y) / (2.0 * (1.0 - blue));
    let v = (r - y) / (2.0 * (1.0 - red));
    let (offset, luma, chroma) = match colour.range {
        ColourRange::Full => (0.0, 255.0, 255.0),
        _ => (16.0, 219.0, 224.0),
    };
    // `as` clamps to 0..=255.
    [
        (offset + luma * y).round() as u8,
        (128.0 + chroma * u).round() as u8,
        (128.0 + chroma * v).round() as u8,
    ]
}

/// The card for media that is missing or unreadable: dark grey with a lighter border and a cross.
fn draw_placeholder(size: (u32, u32)) -> Frame {
    let (width, height) = (i64::from(size.0), i64::from(size.1));
    let line = (width.min(height) / 100).max(1);
    let mut data = Vec::with_capacity(size.0 as usize * size.1 as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let to_edge = x.min(y).min(width - 1 - x).min(height - 1 - y);
            let falling = (x * height - y * width).abs();
            let rising = ((width - 1 - x) * height - y * width).abs();
            let on_line = to_edge < line || falling.min(rising) < line * width.max(height);
            let grey = if on_line { 0x70 } else { 0x2a };
            data.extend([grey, grey, grey, 255]);
        }
    }
    Frame::rgba(size, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect_and_snaps_rounding_leftovers() {
        assert_eq!(fit((1920, 1080), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((1920, 1080), (1080, 1920)), (1080, 608));
        assert_eq!(fit((1080, 1920), (1920, 1080)), (608, 1080));
        assert_eq!(fit((96, 64), (1920, 1080)), (1620, 1080));
        assert_eq!(fit((1080, 1920), (304, 540)), (304, 540));
        assert_eq!(fit((10_000, 1), (100, 100)), (100, 2));
        assert_eq!(fit((0, 0), (100, 50)), (50, 50));
    }

    #[test]
    fn background_in_yuv() {
        let limited = |code| ColourInfo {
            matrix: CicpValue { code, name: None },
            range: ColourRange::Limited,
            ..SRGB
        };
        let rgb = |r, g, b| Color { r, g, b };
        assert_eq!(yuv(rgb(0, 0, 0), &limited(1)), [16, 128, 128]);
        assert_eq!(yuv(rgb(255, 255, 255), &limited(1)), [235, 128, 128]);
        // Pure red: the textbook values for BT.709 and BT.601.
        assert_eq!(yuv(rgb(255, 0, 0), &limited(1)), [63, 102, 240]);
        assert_eq!(yuv(rgb(255, 0, 0), &limited(6)), [81, 90, 240]);
        let full = ColourInfo {
            range: ColourRange::Full,
            ..limited(1)
        };
        assert_eq!(yuv(rgb(255, 255, 255), &full), [255, 128, 128]);
    }

    #[test]
    fn enlarging_interpolates_and_keeps_flat_areas() {
        let out = enlarge(&[[0], [100]], (2, 1), (4, 2));
        assert_eq!(out, [[0], [25], [75], [100], [0], [25], [75], [100]]);
        assert!(
            enlarge(&[[7, 9]; 6], (3, 2), (11, 7))
                .iter()
                .all(|p| *p == [7, 9])
        );
    }

    #[test]
    fn alpha_is_blended_over_the_background_and_letterboxed() {
        let picture = Frame::rgba((2, 2), [[200, 0, 0, 255], [9, 9, 9, 0]].concat().repeat(2));
        let blue = Color { r: 0, g: 0, b: 80 };
        let mut canvas = Canvas::default();
        let frame = canvas.place(&picture, (2, 2), (6, 2), blue);
        let row = frame.plane(0)[..24].as_chunks::<4>().0;
        let back = [0, 0, 80, 255];
        assert_eq!(row, [back, back, [200, 0, 0, 255], back, back, back]);
        assert!(canvas.place(&picture, (2, 2), (6, 2), blue).ptr_eq(&frame));
    }
}
