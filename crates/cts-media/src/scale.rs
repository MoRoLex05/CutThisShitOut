//! Turning a decoded FFmpeg frame into a [`DecodedFrame`]'s pixels: scaled to fit the caller's maximum size,
//! converted to NV12 or RGBA, turned upright (mirror, then rotate) and packed into one tight buffer that GTK
//! can wrap as a memory texture without copying again (ADR 0003, "Frame display").
//!
//! Order of work: swscale first (scale + convert, in the stored orientation, so it works on the smaller
//! picture), then the turn while packing. Turning a 540×960 frame costs about 0.6 ms (spike S2).
//!
//! Formats:
//! - **NV12** for every YUV format without alpha (8-bit 4:2:0 video, but also 10-bit, 4:2:2 and 4:4:4, which
//!   are converted for the preview). The GPU then does YUV → RGB, keeping the file's colour description.
//! - **RGBA** (straight, not premultiplied alpha) for RGB, palette and alpha formats: GIF, PNG, WebP.

use ffmpeg_next as ffmpeg;
use ffmpeg_next::color::{Primaries, Range, Space, TransferCharacteristic};
use ffmpeg_next::format::Pixel;

use crate::probe::{ColourInfo, colour_info};
use crate::vaapi::{Scaler, pixel_format_flags};
use crate::video::{FrameFormat, Plane};

/// How the stored picture is turned to show it upright: mirrored left to right first (if `mirrored`), then
/// turned `rotation` degrees clockwise (0, 90, 180 or 270). Same convention as [`crate::VideoInfo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Orientation {
    pub(crate) rotation: u32,
    pub(crate) mirrored: bool,
}

impl Orientation {
    /// A quarter turn swaps width and height.
    pub(crate) fn swaps_sides(self) -> bool {
        self.rotation == 90 || self.rotation == 270
    }
}

/// The pixels of one frame after conversion, plus how to read them.
pub(crate) struct ConvertedFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: FrameFormat,
    pub(crate) data: Vec<u8>,
    pub(crate) planes: Vec<Plane>,
    pub(crate) colour: ColourInfo,
}

/// Size of the upright picture `(width, height)` scaled down to fit inside `max_size`, keeping the aspect
/// ratio. Never scales up. With `even`, both sides are rounded down to even numbers (NV12 stores one colour
/// sample per 2×2 pixels, so it needs even sizes). Never returns a side smaller than 1 (2 with `even`).
pub(crate) fn fit_size(size: (u32, u32), max_size: (u32, u32), even: bool) -> (u32, u32) {
    let (width, height) = (u64::from(size.0.max(1)), u64::from(size.1.max(1)));
    let (max_width, max_height) = (u64::from(max_size.0.max(1)), u64::from(max_size.1.max(1)));
    let (fitted_width, fitted_height) = if width <= max_width && height <= max_height {
        (width, height)
    } else if max_width * height <= max_height * width {
        // The width is the tighter limit. Height rounded to the nearest pixel.
        (max_width, (height * max_width + width / 2) / width)
    } else {
        ((width * max_height + height / 2) / height, max_height)
    };
    // Both values are at most the original u32 sides, so the conversion back can't fail.
    let mut fitted = (
        u32::try_from(fitted_width).unwrap_or(u32::MAX).max(1),
        u32::try_from(fitted_height).unwrap_or(u32::MAX).max(1),
    );
    if even {
        fitted = ((fitted.0 & !1).max(2), (fitted.1 & !1).max(2));
    }
    fitted
}

/// Converts decoded frames for one decoder. Keeps the swscale context and its output frame between calls,
/// and rebuilds them only when the input size or format changes.
pub(crate) struct FrameConverter {
    max_size: (u32, u32),
    /// The upright size to produce instead of fitting into `max_size`.
    exact_size: Option<(u32, u32)>,
    orientation: Orientation,
    /// The swscale context and the input it was made for (format, width, height).
    scaler: Option<((Pixel, u32, u32, bool), Scaler)>,
    /// swscale's output, reused between frames.
    scaled: ffmpeg::frame::Video,
}

impl FrameConverter {
    pub(crate) fn new(max_size: (u32, u32), orientation: Orientation) -> FrameConverter {
        FrameConverter {
            max_size,
            exact_size: None,
            orientation,
            scaler: None,
            scaled: ffmpeg::frame::Video::empty(),
        }
    }

    /// Produce exactly this upright size from now on, or go back to fitting into the maximum size.
    pub(crate) fn set_exact_size(&mut self, size: Option<(u32, u32)>) {
        self.exact_size = size;
        self.scaler = None;
    }

    /// Scales, converts and turns `frame`, which must be in RAM (not a VAAPI surface).
    pub(crate) fn convert(
        &mut self,
        frame: &ffmpeg::frame::Video,
    ) -> Result<ConvertedFrame, ffmpeg::Error> {
        let source_format = frame.format();
        let (source_width, source_height) = (frame.width(), frame.height());
        let format = output_format(source_format);
        let even = format == FrameFormat::Nv12;

        // The fitted size is computed for the upright picture, then turned back into the stored orientation,
        // because swscale works before the turn.
        let upright = if self.orientation.swaps_sides() {
            (source_height, source_width)
        } else {
            (source_width, source_height)
        };
        let (upright_width, upright_height) = match self.exact_size {
            // Fitting a size into itself only applies the rounding rules.
            Some(size) => fit_size(size, size, even),
            None => fit_size(upright, self.max_size, even),
        };
        let (scaled_width, scaled_height) = if self.orientation.swaps_sides() {
            (upright_height, upright_width)
        } else {
            (upright_width, upright_height)
        };

        // 1. Scale and convert with swscale.
        let limited_grey = is_grey(source_format) && frame.color_range() == Range::MPEG;
        let key = (source_format, source_width, source_height, limited_grey);
        let needs_new_scaler = match &self.scaler {
            Some((old_key, _)) => *old_key != key,
            None => true,
        };
        if needs_new_scaler {
            let target_format = match format {
                FrameFormat::Nv12 => Pixel::NV12,
                FrameFormat::Rgba => Pixel::RGBA,
            };
            let mut scaler = Scaler::new(
                (source_format, source_width, source_height),
                (target_format, scaled_width, scaled_height),
            )?;
            if limited_grey {
                scaler.set_limited_input();
            }
            self.scaler = Some((key, scaler));
            self.scaled = ffmpeg::frame::Video::empty();
        }
        if let Some((_, scaler)) = self.scaler.as_mut() {
            scaler.run(frame, &mut self.scaled)?;
        }
        let scaled = &self.scaled;
        let (width, height) = (scaled_width as usize, scaled_height as usize);

        // 2. Turn upright while copying into one tightly packed buffer.
        let orientation = self.orientation;
        let (data, planes) = match format {
            FrameFormat::Nv12 => {
                let luma_size = width * height;
                let mut data = vec![0u8; luma_size + luma_size / 2];
                let (luma_out, chroma_out) = data.split_at_mut(luma_size);
                transform_plane(
                    scaled.data(0),
                    scaled.stride(0),
                    (width, height),
                    luma_out,
                    orientation,
                );
                // The chroma plane has half the width and height; each element is a (U, V) byte pair.
                let (chroma_in, _) = scaled.data(1).as_chunks::<2>();
                let (chroma_out, _) = chroma_out.as_chunks_mut::<2>();
                transform_plane(
                    chroma_in,
                    scaled.stride(1) / 2,
                    (width / 2, height / 2),
                    chroma_out,
                    orientation,
                );
                let (row_bytes, rows) = (upright_width as usize, upright_height as usize);
                let planes = vec![
                    Plane {
                        offset: 0,
                        stride: row_bytes,
                        rows,
                    },
                    Plane {
                        offset: luma_size,
                        stride: row_bytes,
                        rows: rows / 2,
                    },
                ];
                (data, planes)
            }
            FrameFormat::Rgba => {
                let mut data = vec![0u8; width * height * 4];
                let (pixels_in, _) = scaled.data(0).as_chunks::<4>();
                let (pixels_out, _) = data.as_chunks_mut::<4>();
                transform_plane(
                    pixels_in,
                    scaled.stride(0) / 4,
                    (width, height),
                    pixels_out,
                    orientation,
                );
                let planes = vec![Plane {
                    offset: 0,
                    stride: upright_width as usize * 4,
                    rows: upright_height as usize,
                }];
                (data, planes)
            }
        };

        Ok(ConvertedFrame {
            width: upright_width,
            height: upright_height,
            format,
            data,
            planes,
            colour: output_colour(frame, format),
        })
    }
}

/// NV12 for YUV and grey formats without alpha, RGBA for everything else.
fn output_format(source: Pixel) -> FrameFormat {
    match pixel_format_flags(source) {
        Some(flags) if !flags.rgb && !flags.alpha && !flags.palette => FrameFormat::Nv12,
        _ => FrameFormat::Rgba,
    }
}

/// True for formats with brightness only and more than black and white: `gray`, `gray16be`, ...
fn is_grey(format: Pixel) -> bool {
    format
        .descriptor()
        .is_some_and(|descriptor| descriptor.nb_components() == 1)
        && !is_black_and_white(format)
        && pixel_format_flags(format).is_some_and(|flags| !flags.palette)
}

fn is_black_and_white(format: Pixel) -> bool {
    matches!(format, Pixel::MonoWhite | Pixel::MonoBlack)
}

/// The colour description of the converted pixels. Fields the file leaves unspecified get the usual
/// defaults, so the result can go straight into a texture's colour state:
/// - primaries and matrix: BT.709 for HD sizes (720 lines or 1280 columns and up), BT.601 below;
///   RGB pictures (GIF, PNG) use BT.709 primaries, which are the sRGB primaries;
/// - transfer: BT.709 for video, sRGB for RGBA output (pictures);
/// - range: limited for NV12; RGBA is always full range.
///
/// swscale converts YUV to RGBA with the BT.601 matrix (it is not told the file's matrix; only animated
/// WebP and other YUV formats with alpha take that path, and WebP is BT.601). It also squeezes the old
/// full-range `yuvj*` formats and grey (8 to 16 bits, unless the file says limited) into limited range when it
/// writes NV12, but writes black and white (1 bit) as 0 and 255.
fn output_colour(frame: &ffmpeg::frame::Video, format: FrameFormat) -> ColourInfo {
    let hd = frame.width() >= 1280 || frame.height() >= 720;
    let primaries = match frame.color_primaries() {
        Primaries::Unspecified | Primaries::Reserved0 | Primaries::Reserved => {
            if hd || format == FrameFormat::Rgba {
                Primaries::BT709
            } else {
                Primaries::SMPTE170M
            }
        }
        known => known,
    };
    let transfer = match frame.color_transfer_characteristic() {
        TransferCharacteristic::Unspecified
        | TransferCharacteristic::Reserved0
        | TransferCharacteristic::Reserved => match format {
            FrameFormat::Nv12 => TransferCharacteristic::BT709,
            FrameFormat::Rgba => TransferCharacteristic::IEC61966_2_1,
        },
        known => known,
    };
    let (matrix, range) = match format {
        FrameFormat::Rgba => (Space::RGB, Range::JPEG),
        FrameFormat::Nv12 => {
            let matrix = match frame.color_space() {
                Space::Unspecified | Space::Reserved | Space::RGB => {
                    if hd {
                        Space::BT709
                    } else {
                        Space::SMPTE170M
                    }
                }
                known => known,
            };
            let squeezed_by_swscale = matches!(
                frame.format(),
                Pixel::YUVJ420P | Pixel::YUVJ422P | Pixel::YUVJ444P | Pixel::YUVJ440P
            ) || is_grey(frame.format());
            let range = match frame.color_range() {
                _ if squeezed_by_swscale => Range::MPEG,
                _ if is_black_and_white(frame.format()) => Range::JPEG,
                Range::JPEG => Range::JPEG,
                _ => Range::MPEG,
            };
            (matrix, range)
        }
    };
    colour_info(primaries, transfer, matrix, range)
}

/// Where a source element lands in the packed output: `start + x * step_x + y * step_y` for the source
/// element in column `x`, row `y`. A mirror and a quarter turn are both just a different start and steps.
struct Placement {
    start: isize,
    step_x: isize,
    step_y: isize,
}

impl Placement {
    /// For a `width` × `height` source plane, turned by `orientation`.
    fn new(width: usize, height: usize, orientation: Orientation) -> Placement {
        let (w, h) = (width as isize, height as isize);
        // Mirroring first: column x becomes `mirror_start + mirror_step * x`.
        let (mirror_start, mirror_step) = if orientation.mirrored {
            (w - 1, -1)
        } else {
            (0, 1)
        };
        // Output column and row of source element (x, y), each as `start + per_x * x + per_y * y`.
        // (Clockwise 90°: the bottom-left source pixel becomes the top-left one.)
        let (column, row) = match orientation.rotation {
            90 => ((h - 1, 0, -1), (mirror_start, mirror_step, 0)),
            180 => ((w - 1 - mirror_start, -mirror_step, 0), (h - 1, 0, -1)),
            270 => ((0, 0, 1), (w - 1 - mirror_start, -mirror_step, 0)),
            _ => ((mirror_start, mirror_step, 0), (0, 0, 1)),
        };
        let output_width = if orientation.swaps_sides() { h } else { w };
        Placement {
            start: row.0 * output_width + column.0,
            step_x: row.1 * output_width + column.1,
            step_y: row.2 * output_width + column.2,
        }
    }
}

/// Copies a `width` × `height` plane (`stride` elements per source row) into the tightly packed `output`,
/// turned by `orientation`. Works in 32×32 blocks, so reads and writes both stay in the CPU cache.
fn transform_plane<T: Copy>(
    source: &[T],
    stride: usize,
    (width, height): (usize, usize),
    output: &mut [T],
    orientation: Orientation,
) {
    if orientation.rotation == 0 && !orientation.mirrored {
        for (y, output_row) in output.chunks_exact_mut(width).take(height).enumerate() {
            output_row.copy_from_slice(&source[y * stride..y * stride + width]);
        }
        return;
    }
    let placement = Placement::new(width, height, orientation);
    const BLOCK: usize = 32;
    for block_y in (0..height).step_by(BLOCK) {
        for block_x in (0..width).step_by(BLOCK) {
            let block_end_x = (block_x + BLOCK).min(width);
            for y in block_y..(block_y + BLOCK).min(height) {
                let row_part = &source[y * stride + block_x..y * stride + block_end_x];
                let row_start = placement.start + y as isize * placement.step_y;
                for (offset, &value) in row_part.iter().enumerate() {
                    let x = block_x + offset;
                    let target = row_start + x as isize * placement.step_x;
                    output[target as usize] = value;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3×2 plane with values 1..=6 in reading order:
    /// ```text
    /// 1 2 3
    /// 4 5 6
    /// ```
    fn turned(rotation: u32, mirrored: bool) -> Vec<u8> {
        let source = [1u8, 2, 3, 4, 5, 6];
        let mut output = vec![0u8; 6];
        let orientation = Orientation { rotation, mirrored };
        transform_plane(&source, 3, (3, 2), &mut output, orientation);
        output
    }

    #[test]
    fn turns_and_mirrors_like_the_model_says() {
        assert_eq!(turned(0, false), [1, 2, 3, 4, 5, 6]);
        // Clockwise 90°: 2 wide, 3 tall; the left column read bottom-up becomes the top row.
        assert_eq!(turned(90, false), [4, 1, 5, 2, 6, 3]);
        assert_eq!(turned(180, false), [6, 5, 4, 3, 2, 1]);
        assert_eq!(turned(270, false), [3, 6, 2, 5, 1, 4]);
        // Mirrored left to right first, then turned.
        assert_eq!(turned(0, true), [3, 2, 1, 6, 5, 4]);
        assert_eq!(turned(90, true), [6, 3, 5, 2, 4, 1]);
        assert_eq!(turned(180, true), [4, 5, 6, 1, 2, 3]);
        assert_eq!(turned(270, true), [1, 4, 2, 5, 3, 6]);
    }

    #[test]
    fn stride_padding_is_skipped() {
        // Rows of 3 values stored 4 apart (the 9s are padding).
        let source = [1u8, 2, 3, 9, 4, 5, 6, 9];
        let mut output = vec![0u8; 6];
        let orientation = Orientation {
            rotation: 90,
            mirrored: false,
        };
        transform_plane(&source, 4, (3, 2), &mut output, orientation);
        assert_eq!(output, [4, 1, 5, 2, 6, 3]);
    }

    #[test]
    fn fit_keeps_aspect_and_never_upscales() {
        let unlimited = (u32::MAX, u32::MAX);
        assert_eq!(fit_size((1080, 1920), unlimited, true), (1080, 1920));
        assert_eq!(fit_size((1080, 1920), (960, 960), true), (540, 960));
        assert_eq!(fit_size((1920, 1080), (960, 960), true), (960, 540));
        assert_eq!(fit_size((1920, 1080), (4000, 4000), true), (1920, 1080));
        // The tighter side decides.
        assert_eq!(fit_size((1920, 1080), (1000, 100), false), (178, 100));
        // Odd sizes: kept for RGBA, rounded down to even for NV12.
        assert_eq!(fit_size((99, 77), unlimited, false), (99, 77));
        assert_eq!(fit_size((99, 77), unlimited, true), (98, 76));
        // Tiny limits still give a usable picture.
        assert_eq!(fit_size((1920, 1080), (1, 1), true), (2, 2));
        assert_eq!(fit_size((1920, 1080), (0, 0), false), (1, 1));
    }
}
