//! The list of undo entries and the cursor in it.

use std::collections::{BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use super::changeset::ChangeSet;
use crate::id::ClipId;

/// How many undo steps are kept unless told otherwise (ADR 0006, "Limits").
pub const DEFAULT_LIMIT: usize = 1000;

/// Repeated edits with the same [`MergeKey`] join one entry if each follows the previous one within this time.
pub const MERGE_WINDOW: Duration = Duration::from_secs(1);

/// One undo step.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// What the user did, e.g. "Split clip".
    pub label: String,
    pub changes: ChangeSet,
}

/// Says which repeated edits belong together. Only edits with equal keys are merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeKey {
    /// Arrow-key nudges of these clips.
    Nudge(BTreeSet<ClipId>),
}

/// The undo entries in order. Those before the cursor can be undone, those after it can be redone.
#[derive(Clone, Debug)]
pub struct History {
    entries: VecDeque<Entry>,
    /// Number of entries that are currently applied.
    cursor: usize,
    limit: usize,
    /// Key and time of the newest entry's last edit, while further edits may still join it.
    open: Option<(MergeKey, Instant)>,
}

impl Default for History {
    fn default() -> Self {
        History::with_limit(DEFAULT_LIMIT)
    }
}

impl History {
    /// An empty history that keeps at most `limit` entries (at least 1).
    pub fn with_limit(limit: usize) -> History {
        History {
            entries: VecDeque::new(),
            cursor: 0,
            limit: limit.max(1),
            open: None,
        }
    }

    /// Number of entries, including those that can only be redone.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` if there is nothing to undo or redo.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds an edit after the cursor. Entries that could be redone are thrown away, and so are the oldest
    /// ones beyond the limit.
    pub fn push(&mut self, entry: Entry) {
        self.entries.truncate(self.cursor);
        self.entries.push_back(entry);
        while self.entries.len() > self.limit {
            self.entries.pop_front();
        }
        self.cursor = self.entries.len();
        self.open = None;
    }

    /// Like [`push`](Self::push), but joins the previous entry if that was made with an equal key at most
    /// [`MERGE_WINDOW`] before `now`. If the joined edits cancel out, the entry disappears.
    pub fn push_merging(&mut self, entry: Entry, key: MergeKey, now: Instant) {
        // `open` is only set while the newest entry is the last applied one, so there is no redo part here.
        let joins = self.open.as_ref().is_some_and(|(open_key, last)| {
            *open_key == key && now.saturating_duration_since(*last) <= MERGE_WINDOW
        });
        if joins && let Some(newest) = self.entries.back_mut() {
            newest.changes.merge(entry.changes);
            if newest.changes.is_empty() {
                self.entries.pop_back();
                self.cursor = self.entries.len();
                self.open = None;
                return;
            }
        } else {
            self.push(entry);
        }
        self.open = Some((key, now));
    }

    /// Ends merging: the next edit gets its own entry whatever its key.
    pub fn close_merge(&mut self) {
        self.open = None;
    }

    /// The entry that undo would take back.
    pub fn next_undo(&self) -> Option<&Entry> {
        self.entries.get(self.cursor.checked_sub(1)?)
    }

    /// The entry that redo would apply again.
    pub fn next_redo(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    /// Moves the cursor back over [`next_undo`](Self::next_undo), once its changes have been taken back.
    pub fn step_back(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
        self.open = None;
    }

    /// Moves the cursor forward over [`next_redo`](Self::next_redo), once its changes have been applied.
    pub fn step_forward(&mut self) {
        self.cursor = (self.cursor + 1).min(self.entries.len());
        self.open = None;
    }
}
