//! Reusable widgets.

pub mod inline_bar;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use cts_engine::render::Frame;
use gtk::prelude::*;
use gtk::{gdk, glib};

/// A picture of the picture service (opaque RGBA without row padding) as a texture. The pixels aren't copied.
pub fn texture_of(frame: &Frame) -> gdk::Texture {
    let (width, height) = (frame.width(), frame.height());
    let bytes = glib::Bytes::from_owned(frame.clone());
    let format = gdk::MemoryFormat::R8g8b8a8;
    let stride = width as usize * 4;
    gdk::MemoryTexture::new(width as i32, height as i32, format, &bytes, stride).upcast()
}

/// How long nothing may change before pictures are asked for or the preview gets its new size.
pub const CALM: Duration = Duration::from_millis(150);

/// Runs something once, after it has not been put off again for a while. Cloning gives another handle.
#[derive(Clone, Default)]
pub struct Debounce(Rc<RefCell<Option<glib::SourceId>>>);

impl Debounce {
    /// Replaces what is waiting.
    pub fn run_after(&self, delay: Duration, f: impl FnOnce() + 'static) {
        self.cancel();
        let waiting = Rc::clone(&self.0);
        let source = glib::timeout_add_local_once(delay, move || {
            waiting.take();
            f();
        });
        self.0.replace(Some(source));
    }

    pub fn cancel(&self) {
        if let Some(source) = self.0.take() {
            source.remove();
        }
    }
}
