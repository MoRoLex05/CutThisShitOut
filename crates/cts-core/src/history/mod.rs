//! Undo history (ADR 0006): what each edit changed, and where the user is in the list of edits.
//!
//! Lives for one session only. The persistent journal of ADR 0006, section 3, comes later; [`ChangeSet`]
//! already serializes the way its `changes` field needs.

mod changeset;
#[allow(clippy::module_inception)]
mod history;

pub use changeset::{ApplyError, Change, ChangeSet, ProjectInfo, SequenceHeader};
pub use history::{DEFAULT_LIMIT, Entry, History, MERGE_WINDOW, MergeKey};
