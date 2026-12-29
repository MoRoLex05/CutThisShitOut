//! The export presets (ADR 0002, "Phasing") and the picture sizes that follow from them.

use cts_core::time::{FrameRate, Rational};

/// Longer side of a [`Preset::MemeGif`].
const GIF_LONG_SIDE: u32 = 480;
/// Frame rate of a [`Preset::MemeGif`], unless the sequence is slower.
const GIF_FPS: u32 = 15;

/// What to export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preset {
    /// H.264 and AAC in the canvas size and frame rate of the sequence.
    Mp4Original,
    /// Like the original, with the shorter side reduced to 1080. Never enlarged.
    Mp4_1080p,
    /// At most 480 pixels on the longer side and 15 frames per second, no sound.
    MemeGif,
}

impl Preset {
    /// In the order the UI shows them.
    pub const ALL: [Preset; 3] = [Preset::Mp4Original, Preset::Mp4_1080p, Preset::MemeGif];

    /// The name on the command line and in settings.
    pub fn slug(self) -> &'static str {
        match self {
            Preset::Mp4Original => "mp4-original",
            Preset::Mp4_1080p => "mp4-1080p",
            Preset::MemeGif => "meme-gif",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Preset> {
        Preset::ALL.into_iter().find(|preset| preset.slug() == slug)
    }

    /// The name the user sees.
    pub fn name(self) -> &'static str {
        match self {
            Preset::Mp4Original => "MP4 – original size",
            Preset::Mp4_1080p => "MP4 – 1080p",
            Preset::MemeGif => "Meme GIF",
        }
    }

    pub fn is_gif(self) -> bool {
        self == Preset::MemeGif
    }

    pub(super) fn extension(self) -> &'static str {
        if self.is_gif() { "gif" } else { "mp4" }
    }

    /// The part of the file name after the project name.
    pub(super) fn file_label(self) -> &'static str {
        match self {
            Preset::Mp4Original => "original size",
            Preset::Mp4_1080p => "1080p",
            Preset::MemeGif => "meme",
        }
    }

    /// The size of the exported picture for a canvas.
    pub(super) fn size(self, canvas: (u32, u32)) -> (u32, u32) {
        match self {
            Preset::Mp4Original => scaled(canvas, 1, 1),
            Preset::Mp4_1080p => with_short_side(canvas, 1080),
            Preset::MemeGif => scaled(canvas, GIF_LONG_SIDE, canvas.0.max(canvas.1)),
        }
    }

    pub(super) fn frame_rate(self, sequence: FrameRate) -> FrameRate {
        let limit = Rational::from_integer(i64::from(GIF_FPS));
        if self.is_gif() && sequence.as_rational() > limit {
            FrameRate::from_integer(GIF_FPS).unwrap_or(sequence)
        } else {
            sequence
        }
    }
}

/// `canvas` with its shorter side reduced to `side`.
pub(super) fn with_short_side(canvas: (u32, u32), side: u32) -> (u32, u32) {
    scaled(canvas, side, canvas.0.min(canvas.1))
}

/// `size × num / den`, never enlarged, both sides rounded down to even numbers of at least 2 (H.264 with
/// 4:2:0 colours can't store odd sizes).
pub(super) fn scaled(size: (u32, u32), num: u32, den: u32) -> (u32, u32) {
    let (num, den) = if num < den { (num, den) } else { (1, 1) };
    // At most the input, so it fits.
    let side = |side: u32| {
        let exact = u64::from(side) * u64::from(num);
        // To the nearest even number, so that 1080 × 480 / 1920 and the like keep their aspect ratio.
        let even = (exact + u64::from(den)) / (2 * u64::from(den)) * 2;
        (even.min(u64::from(side & !1)) as u32).max(2)
    };
    (side(size.0), side(size.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_sizes() {
        for preset in Preset::ALL {
            assert_eq!(Preset::from_slug(preset.slug()), Some(preset));
        }
        assert_eq!(Preset::from_slug("webp"), None);
        assert_eq!(Preset::Mp4Original.size((1921, 1081)), (1920, 1080));
        assert_eq!(Preset::Mp4_1080p.size((3840, 2160)), (1920, 1080));
        assert_eq!(Preset::Mp4_1080p.size((2160, 3840)), (1080, 1920));
        // Never enlarged.
        assert_eq!(Preset::Mp4_1080p.size((1280, 720)), (1280, 720));
        assert_eq!(Preset::MemeGif.size((1920, 1080)), (480, 270));
        assert_eq!(Preset::MemeGif.size((1080, 1920)), (270, 480));
        assert_eq!(Preset::MemeGif.size((320, 240)), (320, 240));
        assert_eq!(Preset::MemeGif.size((10_000, 1)), (480, 2));
        assert_eq!(Preset::Mp4_1080p.size((0, 0)), (2, 2));
    }

    #[test]
    fn a_gif_has_at_most_15_fps() {
        let rate = |n, d| FrameRate::from_fraction(n, d).unwrap();
        assert_eq!(Preset::MemeGif.frame_rate(rate(30_000, 1001)), rate(15, 1));
        assert_eq!(Preset::MemeGif.frame_rate(rate(12, 1)), rate(12, 1));
        assert_eq!(Preset::Mp4_1080p.frame_rate(rate(60, 1)), rate(60, 1));
    }
}
