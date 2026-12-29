#![forbid(unsafe_code)]
//! Core data model of CutThisShitOut: timeline, edits, undo, project file. No UI, no FFmpeg.

pub mod autosave;
pub mod edit;
pub mod editor;
pub mod file;
pub mod fs;
pub mod history;
pub mod id;
pub mod model;
pub mod query;
pub mod snap;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod time;
pub mod validate;
