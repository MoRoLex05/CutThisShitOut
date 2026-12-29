//! Visual properties of a clip: position, crop, flips, opacity, animation (ADR 0005, section 4).
//!
//! None of these are used by the MVP. Every field defaults to "no change" and is left out of the file while
//! it has that value, so a clip with an untouched look writes no `look` at all.

use serde::{Deserialize, Serialize};

use super::{finite_f32, is_default, is_false, is_one, is_zero};

/// How a visual clip is drawn on the canvas. The default changes nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Look {
    /// Position, scale and rotation.
    #[serde(skip_serializing_if = "is_default")]
    pub transform: Transform,
    /// How much of the picture is cut off at each edge.
    #[serde(skip_serializing_if = "is_default")]
    pub crop: Crop,
    /// Mirror left to right.
    #[serde(skip_serializing_if = "is_false")]
    pub flip_h: bool,
    /// Mirror top to bottom.
    #[serde(skip_serializing_if = "is_false")]
    pub flip_v: bool,
    /// 1.0 = fully visible, 0.0 = invisible.
    #[serde(with = "finite_f32", skip_serializing_if = "is_one")]
    pub opacity: f32,
    /// A preset movement such as a slow zoom. `None` = still.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animation: Option<AnimationPreset>,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            transform: Transform::default(),
            crop: Crop::default(),
            flip_h: false,
            flip_v: false,
            opacity: 1.0,
            animation: None,
        }
    }
}

/// Where the picture sits on the canvas. The default leaves it centred, at its fitted size, upright.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Transform {
    /// Horizontal shift of the picture's centre, as a fraction of the canvas width (0.0 = centred).
    #[serde(with = "finite_f32", skip_serializing_if = "is_zero")]
    pub x: f32,
    /// Vertical shift of the picture's centre, as a fraction of the canvas height (0.0 = centred).
    #[serde(with = "finite_f32", skip_serializing_if = "is_zero")]
    pub y: f32,
    /// Size factor (1.0 = unchanged).
    #[serde(with = "finite_f32", skip_serializing_if = "is_one")]
    pub scale: f32,
    /// Rotation in degrees, clockwise.
    #[serde(with = "finite_f32", skip_serializing_if = "is_zero")]
    pub rotation: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform {
            x: 0.0,
            y: 0.0,
            scale: 1.0,
            rotation: 0.0,
        }
    }
}

/// Fractions of the (upright) picture cut off at each edge: 0.1 = 10 % of the width or height.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Crop {
    #[serde(with = "finite_f32", skip_serializing_if = "is_zero")]
    pub left: f32,
    #[serde(with = "finite_f32", skip_serializing_if = "is_zero")]
    pub right: f32,
    #[serde(with = "finite_f32", skip_serializing_if = "is_zero")]
    pub top: f32,
    #[serde(with = "finite_f32", skip_serializing_if = "is_zero")]
    pub bottom: f32,
}

/// A preset movement of a visual clip. Written as `{"type": "zoom_in"}`.
///
/// Only the presets ADR 0005 names without settings are here. Presets with settings (Ken Burns, slide in)
/// are added as new variants once their settings are designed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnimationPreset {
    /// A slow zoom into the picture.
    ZoomIn,
    /// A camera shake.
    Shake,
}
