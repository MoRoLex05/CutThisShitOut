//! Colours for custom-drawn widgets (timeline, preview overlays).
//!
//! CSS cannot style widgets that draw themselves, so they read their colours from here. Each constant
//! has a CSS twin in `resources/style.css` (same hex value, the CSS name is `@cts_` plus the lower-case constant name). When you change
//! one, change the other.

use gtk::gdk::RGBA;

/// A colour from 8-bit channels. `const` so the palette below can be plain constants.
const fn rgb(r: u8, g: u8, b: u8) -> RGBA {
    RGBA::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

/// CSS `@cts_bg_base`: window background.
pub const BG_BASE: RGBA = rgb(0x1b, 0x1c, 0x20);
/// CSS `@cts_bg_panel`: side panels and toolbar.
pub const BG_PANEL: RGBA = rgb(0x23, 0x25, 0x2b);
/// CSS `@cts_bg_raised`: buttons and cards.
pub const BG_RAISED: RGBA = rgb(0x2d, 0x30, 0x38);
/// CSS `@cts_border`: thin separators.
pub const BORDER: RGBA = rgb(0x3a, 0x3e, 0x48);
/// CSS `@cts_text`: normal text.
pub const TEXT: RGBA = rgb(0xe6, 0xe8, 0xee);
/// CSS `@cts_text_dim`: secondary text.
pub const TEXT_DIM: RGBA = rgb(0x8d, 0x93, 0xa0);
/// CSS `@cts_accent`: selection, playhead, active icon.
pub const ACCENT: RGBA = rgb(0x6c, 0x8c, 0xff);
/// Timeline: video clip body (no CSS twin yet; used by the timeline widget).
pub const CLIP_VIDEO: RGBA = rgb(0x3c, 0x5a, 0xa8);
/// Timeline: audio clip body.
pub const CLIP_AUDIO: RGBA = rgb(0x2f, 0x7d, 0x6a);
/// Timeline: missing media badge and outline (no CSS twin).
pub const WARNING: RGBA = rgb(0xf0, 0xa0, 0x4b);
