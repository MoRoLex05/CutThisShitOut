#![forbid(unsafe_code)]
//! Core data model of CutThisShitOut: timeline, edits, undo, project file. No UI, no FFmpeg.

pub mod fs;
pub mod id;
pub mod time;
