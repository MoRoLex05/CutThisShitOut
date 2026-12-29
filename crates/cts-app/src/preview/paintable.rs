//! The paintable that shows the current frame, and how frames become textures.

use cts_engine::render::Frame;
use cts_media::FrameFormat;
use cts_media::probe::{ColourInfo, ColourRange};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

mod imp {
    use std::cell::RefCell;

    use gtk::subclass::prelude::*;
    use gtk::{gdk, glib, graphene, gsk};

    use gtk::prelude::*;

    #[derive(Default)]
    pub struct FramePaintable {
        pub(super) texture: RefCell<Option<gdk::Texture>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FramePaintable {
        const NAME: &'static str = "CtsFramePaintable";
        type Type = super::FramePaintable;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for FramePaintable {}

    impl PaintableImpl for FramePaintable {
        // No size of its own, so the layout doesn't depend on the resolution of the frames.
        fn intrinsic_aspect_ratio(&self) -> f64 {
            self.texture.borrow().as_ref().map_or(0.0, super::aspect)
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            let texture = self.texture.borrow();
            if let (Some(texture), Some(snapshot)) =
                (&*texture, snapshot.downcast_ref::<gtk::Snapshot>())
            {
                let area = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
                snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Linear, &area);
            }
        }
    }
}

glib::wrapper! {
    /// Shows one texture at a time. For a `gtk::Picture`.
    pub struct FramePaintable(ObjectSubclass<imp::FramePaintable>) @implements gdk::Paintable;
}

impl Default for FramePaintable {
    fn default() -> FramePaintable {
        glib::Object::new()
    }
}

impl FramePaintable {
    pub fn show(&self, texture: gdk::Texture) {
        let ratio = Some(aspect(&texture));
        let old = self.imp().texture.replace(Some(texture));
        if old.as_ref().map(aspect) != ratio {
            self.invalidate_size();
        }
        self.invalidate_contents();
    }

    #[cfg(test)]
    pub fn texture(&self) -> Option<gdk::Texture> {
        self.imp().texture.borrow().clone()
    }
}

fn aspect(texture: &gdk::Texture) -> f64 {
    f64::from(texture.width()) / f64::from(texture.height())
}

/// The numbers that describe colours to GTK (ITU-T H.273), and whether YUV has the full range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cicp {
    primaries: u32,
    transfer: u32,
    matrix: u32,
    full: bool,
}

const BT709: Cicp = Cicp {
    primaries: 1,
    transfer: 13,
    matrix: 1,
    full: false,
};

impl Cicp {
    /// The file's description with the sRGB transfer (ADR 0003): with the BT.709 one GTK would lift the
    /// mid-tones, unlike every player. HDR files are refused on import, so all video here is SDR.
    fn for_display(colour: &ColourInfo) -> Cicp {
        Cicp {
            // GTK refuses the others. They are rare, and all are close to one of these.
            primaries: match colour.primaries.code {
                known @ (1 | 5 | 6 | 9 | 12) => known,
                7 => 6,
                _ => 1,
            },
            transfer: 13,
            matrix: match colour.matrix.code {
                known @ (1 | 5 | 6 | 9) => known,
                4 => 6,
                10 => 9,
                _ => 1,
            },
            full: colour.range == ColourRange::Full,
        }
    }

    fn color_state(self) -> Option<gdk::ColorState> {
        let params = gdk::CicpParams::new();
        params.set_color_primaries(self.primaries);
        params.set_transfer_function(self.transfer);
        params.set_matrix_coefficients(self.matrix);
        params.set_range(if self.full {
            gdk::CicpRange::Full
        } else {
            gdk::CicpRange::Narrow
        });
        params.build_color_state().ok()
    }
}

/// Turns frames into textures. The pixels are shared, not copied; GTK uploads them when it draws.
#[derive(Default)]
pub struct Textures {
    /// Building a colour state is not free, and a project has only a few.
    states: Vec<(Cicp, gdk::ColorState)>,
    last: Option<(Frame, gdk::Texture)>,
}

impl Textures {
    /// `None`: the same picture as last time.
    pub fn next(&mut self, frame: &Frame) -> Option<gdk::Texture> {
        if let Some((last, _)) = &self.last
            && last.ptr_eq(frame)
        {
            return None;
        }
        let texture = self.build(frame);
        self.last = Some((frame.clone(), texture.clone()));
        Some(texture)
    }

    fn build(&mut self, frame: &Frame) -> gdk::Texture {
        let bytes = glib::Bytes::from_owned(frame.clone());
        // Frames are far smaller than i32::MAX pixels wide.
        let mut builder = gdk::MemoryTextureBuilder::new()
            .set_bytes(Some(&bytes))
            .set_width(frame.width() as i32)
            .set_height(frame.height() as i32);
        for (number, plane) in (0..).zip(frame.planes()) {
            builder = builder
                .set_offset(number, plane.offset)
                .set_stride_for_plane(number, plane.stride);
        }
        match frame.format() {
            FrameFormat::Nv12 => builder
                .set_format(gdk::MemoryFormat::G8B8r8420)
                .set_color_state(&self.state(Cicp::for_display(&frame.colour()))),
            // Frames are opaque, and GTK can draw faster if it knows. The default colour state is sRGB.
            FrameFormat::Rgba => builder.set_format(gdk::MemoryFormat::R8g8b8x8),
        }
        .build()
    }

    fn state(&mut self, cicp: Cicp) -> gdk::ColorState {
        if let Some((_, state)) = self.states.iter().find(|(known, _)| *known == cicp) {
            return state.clone();
        }
        let state = cicp.color_state().or_else(|| BT709.color_state());
        let state = state.expect("GTK knows BT.709 with the sRGB transfer");
        self.states.push((cicp, state.clone()));
        state
    }
}

#[cfg(test)]
mod tests {
    use cts_media::probe::CicpValue;

    use super::*;

    #[test]
    fn video_keeps_its_matrix_and_range_but_gets_the_srgb_transfer() {
        let value = |code| CicpValue { code, name: None };
        let colour = |primaries, transfer, matrix, range| ColourInfo {
            primaries: value(primaries),
            transfer: value(transfer),
            matrix: value(matrix),
            range,
        };
        let cicp = Cicp::for_display(&colour(1, 1, 1, ColourRange::Limited));
        assert_eq!(cicp, BT709);
        let cicp = Cicp::for_display(&colour(6, 6, 5, ColourRange::Full));
        assert_eq!((cicp.primaries, cicp.transfer), (6, 13));
        assert_eq!((cicp.matrix, cicp.full), (5, true));
        // Every description gives a colour state for YUV, also odd ones.
        for code in 0..30 {
            let odd = colour(code, code, code, ColourRange::Unspecified);
            assert!(Cicp::for_display(&odd).color_state().is_some(), "{code}");
        }
    }
}
