//! Brings rendered frames into the one pixel layout and colour space that a single `ffmpeg` input needs.
//!
//! [`render_frame`](crate::render::render_frame) returns video in the file's own colour space and pictures as
//! RGBA. Conversion covers matrix and range. Primaries are taken as they are: between BT.601 and BT.709 the
//! difference is barely visible, and the preview leaves it to GTK.

use std::sync::Arc;

use cts_media::FrameFormat;
use cts_media::probe::{CicpValue, ColourInfo, ColourRange};

use crate::render::{Frame, luma_weights};

/// BT.709, limited range: the usual description of HD video.
pub(super) const BT709: ColourInfo = ColourInfo {
    primaries: BT709_VALUE,
    transfer: BT709_VALUE,
    matrix: BT709_VALUE,
    range: ColourRange::Limited,
};

const BT709_VALUE: CicpValue = CicpValue {
    code: 1,
    name: Some("bt709"),
};

/// What the pipe carries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PixelFormat {
    Nv12(ColourInfo),
    Rgba,
}

/// The bytes of one picture, ready for the pipe. Cheap to clone.
#[derive(Clone)]
pub(super) enum Pixels {
    Frame(Frame),
    Converted(Arc<Vec<u8>>),
}

impl AsRef<[u8]> for Pixels {
    fn as_ref(&self) -> &[u8] {
        match self {
            Pixels::Frame(frame) => frame.data(),
            Pixels::Converted(data) => data,
        }
    }
}

/// Frames that already have the right layout are passed on untouched.
pub(super) fn convert(frame: &Frame, to: PixelFormat) -> Pixels {
    let converted = match (frame.format(), to) {
        (FrameFormat::Rgba, PixelFormat::Rgba) => None,
        (FrameFormat::Nv12, PixelFormat::Nv12(target)) => {
            (!same_yuv(&frame.colour(), &target)).then(|| nv12_to_nv12(frame, &target))
        }
        (FrameFormat::Rgba, PixelFormat::Nv12(target)) => Some(rgba_to_nv12(frame, &target)),
        (FrameFormat::Nv12, PixelFormat::Rgba) => Some(nv12_to_rgba(frame)),
    };
    match converted {
        Some(data) => Pixels::Converted(Arc::new(data)),
        None => Pixels::Frame(frame.clone()),
    }
}

/// The same numbers mean the same colour, apart from the primaries.
fn same_yuv(a: &ColourInfo, b: &ColourInfo) -> bool {
    is_full(a) == is_full(b) && luma_weights(a.matrix.code) == luma_weights(b.matrix.code)
}

fn is_full(colour: &ColourInfo) -> bool {
    colour.range == ColourRange::Full
}

/// Offset of Y, and the lengths of the Y and the U/V range.
fn levels(colour: &ColourInfo) -> (f64, f64, f64) {
    if is_full(colour) {
        (0.0, 255.0, 255.0)
    } else {
        (16.0, 219.0, 224.0)
    }
}

/// 0..=255 in, 0..=255 out.
fn rgb_to_yuv([r, g, b]: [f64; 3], colour: &ColourInfo) -> [f64; 3] {
    let (red, blue) = luma_weights(colour.matrix.code);
    let (offset, luma, chroma) = levels(colour);
    let [r, g, b] = [r, g, b].map(|v| v / 255.0);
    let y = red * r + (1.0 - red - blue) * g + blue * b;
    [
        offset + luma * y,
        128.0 + chroma * (b - y) / (2.0 * (1.0 - blue)),
        128.0 + chroma * (r - y) / (2.0 * (1.0 - red)),
    ]
}

fn yuv_to_rgb([y, u, v]: [f64; 3], colour: &ColourInfo) -> [f64; 3] {
    let (red, blue) = luma_weights(colour.matrix.code);
    let (offset, luma, chroma) = levels(colour);
    let y = (y - offset) / luma;
    let r = y + 2.0 * (1.0 - red) * (v - 128.0) / chroma;
    let b = y + 2.0 * (1.0 - blue) * (u - 128.0) / chroma;
    let g = (y - red * r - blue * b) / (1.0 - red - blue);
    [r, g, b].map(|v| v * 255.0)
}

/// A linear colour conversion in 16.16 fixed point.
struct Linear([[i32; 4]; 3]);

impl Linear {
    /// `f` must be linear plus a constant.
    fn new(f: impl Fn([f64; 3]) -> [f64; 3]) -> Linear {
        let zero = f([0.0; 3]);
        let columns = [f([1.0, 0.0, 0.0]), f([0.0, 1.0, 0.0]), f([0.0, 0.0, 1.0])];
        let fixed = |value: f64| (value * 65536.0).round() as i32;
        Linear(std::array::from_fn(|row| {
            let factor = |column: usize| fixed(columns[column][row] - zero[row]);
            [factor(0), factor(1), factor(2), fixed(zero[row] + 0.5)]
        }))
    }

    #[inline(always)]
    fn row(&self, row: usize, [a, b, c]: [i32; 3]) -> u8 {
        let [x, y, z, add] = self.0[row];
        ((a * x + b * y + c * z + add) >> 16).clamp(0, 255) as u8
    }
}

fn nv12_to_nv12(frame: &Frame, target: &ColourInfo) -> Vec<u8> {
    let source = frame.colour();
    let map = Linear::new(|yuv| rgb_to_yuv(yuv_to_rgb(yuv, &source), target));
    let width = frame.width() as usize;
    let (luma, chroma) = (frame.plane(0), frame.plane(1).as_chunks::<2>().0);
    let mut out = Vec::with_capacity(frame.data().len());
    for (row, line) in luma.chunks_exact(width).enumerate() {
        let chroma = &chroma[row / 2 * (width / 2)..];
        for (pair, [u, v]) in line.as_chunks::<2>().0.iter().zip(chroma) {
            let (u, v) = (i32::from(*u), i32::from(*v));
            out.extend(pair.map(|y| map.row(0, [i32::from(y), u, v])));
        }
    }
    // Grey stays grey in every matrix, so the new U and V don't depend on Y.
    for uv in chroma {
        let yuv = [128, i32::from(uv[0]), i32::from(uv[1])];
        out.extend([map.row(1, yuv), map.row(2, yuv)]);
    }
    out
}

fn rgba_to_nv12(frame: &Frame, target: &ColourInfo) -> Vec<u8> {
    let map = Linear::new(|rgb| rgb_to_yuv(rgb, target));
    let width = frame.width() as usize;
    let pixels = frame.plane(0).as_chunks::<4>().0;
    let mut out = Vec::with_capacity(pixels.len() * 3 / 2);
    out.extend(
        pixels
            .iter()
            .map(|&[r, g, b, _]| map.row(0, [r, g, b].map(i32::from))),
    );
    for rows in pixels.chunks_exact(2 * width) {
        let (upper, lower) = rows.split_at(width);
        for (a, b) in upper
            .as_chunks::<2>()
            .0
            .iter()
            .zip(lower.as_chunks::<2>().0)
        {
            let mean = std::array::from_fn(|i| {
                let sum: i32 = [a[0][i], a[1][i], b[0][i], b[1][i]]
                    .map(i32::from)
                    .iter()
                    .sum();
                (sum + 2) / 4
            });
            out.extend([map.row(1, mean), map.row(2, mean)]);
        }
    }
    out
}

/// Colours are interpolated between the chroma samples, which sit on the even columns and halfway between
/// two rows.
pub(crate) fn nv12_to_rgba(frame: &Frame) -> Vec<u8> {
    let source = frame.colour();
    // In eighths of a level for U and V, because of the interpolation.
    let map = Linear::new(|[y, u, v]| yuv_to_rgb([y, u / 8.0, v / 8.0], &source));
    let width = frame.width() as usize;
    let (columns, rows) = (width / 2, frame.height() as usize / 2);
    let chroma = frame.plane(1).as_chunks::<2>().0;
    let mut out = Vec::with_capacity(width * frame.height() as usize * 4);
    for (y, line) in frame.plane(0).chunks_exact(width).enumerate() {
        let near = y / 2;
        let far = if y % 2 == 0 {
            near.saturating_sub(1)
        } else {
            (near + 1).min(rows - 1)
        };
        // Four times the value at this row.
        let at = |column: usize| -> [i32; 2] {
            let (near, far) = (
                chroma[near * columns + column],
                chroma[far * columns + column],
            );
            std::array::from_fn(|i| 3 * i32::from(near[i]) + i32::from(far[i]))
        };
        let mut here = at(0);
        for (column, pair) in line.as_chunks::<2>().0.iter().enumerate() {
            let next = if column + 1 < columns {
                at(column + 1)
            } else {
                here
            };
            let between = [here[0] + next[0], here[1] + next[1]];
            for (luma, [u, v]) in pair.iter().zip([here.map(|c| 2 * c), between]) {
                let yuv = [i32::from(*luma), u, v];
                out.extend([map.row(0, yuv), map.row(1, yuv), map.row(2, yuv), 255]);
            }
            here = next;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BT601_FULL: ColourInfo = ColourInfo {
        matrix: CicpValue {
            code: 6,
            name: None,
        },
        range: ColourRange::Full,
        ..BT709
    };

    fn rgba(pixel: [u8; 4]) -> Frame {
        Frame::rgba((4, 4), pixel.repeat(16))
    }

    #[test]
    fn known_values() {
        let nv12 = |pixel, colour| {
            let pixels = convert(&rgba(pixel), PixelFormat::Nv12(colour));
            let data = pixels.as_ref();
            assert_eq!(data.len(), 24);
            assert!(data[..16].iter().all(|y| *y == data[0]));
            [data[0], data[16], data[17]]
        };
        assert_eq!(nv12([0, 0, 0, 255], BT709), [16, 128, 128]);
        assert_eq!(nv12([255, 255, 255, 255], BT709), [235, 128, 128]);
        assert_eq!(nv12([255, 0, 0, 255], BT709), [63, 102, 240]);
        assert_eq!(nv12([255, 255, 255, 255], BT601_FULL), [255, 128, 128]);
        assert_eq!(nv12([0, 0, 255, 255], BT601_FULL)[1], 255);
    }

    #[test]
    fn colours_survive_every_conversion() {
        for pixel in [[200, 30, 90, 255], [12, 240, 7, 255], [128, 128, 128, 255]] {
            let first = convert(&rgba(pixel), PixelFormat::Nv12(BT601_FULL));
            let frame = Frame::nv12((4, 4), first.as_ref().to_vec(), BT601_FULL);
            let second = convert(&frame, PixelFormat::Nv12(BT709));
            let frame = Frame::nv12((4, 4), second.as_ref().to_vec(), BT709);
            let back = convert(&frame, PixelFormat::Rgba);
            for out in back.as_ref().as_chunks::<4>().0 {
                for (a, b) in out.iter().zip(pixel) {
                    assert!(a.abs_diff(b) <= 3, "{pixel:?} became {out:?}");
                }
            }
        }
    }

    #[test]
    fn matching_frames_are_not_touched() {
        let frame = Frame::nv12((4, 4), (0..24).collect(), BT709);
        assert!(matches!(
            convert(&frame, PixelFormat::Nv12(BT709)),
            Pixels::Frame(same) if same.ptr_eq(&frame)
        ));
    }
}
