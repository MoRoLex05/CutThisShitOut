//! The difference between two versions of a project, as before/after pairs per object (ADR 0006, section 2).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::id::{ClipId, MediaId, SequenceId, TransitionId};
use crate::model::{Clip, MediaSource, Project, Sequence, SequenceSettings, Track, Transition};

/// The project's own fields, without the objects it contains.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInfo {
    pub name: String,
}

impl ProjectInfo {
    fn of(project: &Project) -> ProjectInfo {
        // Destructured without `..` on purpose, here and in `SequenceHeader::of`: a new model field must not
        // compile until undo covers it.
        let Project {
            name,
            media: _,
            sequences: _,
        } = project;
        ProjectInfo { name: name.clone() }
    }

    fn write_to(&self, project: &mut Project) {
        let ProjectInfo { name } = self;
        project.name.clone_from(name);
    }
}

/// A sequence without its clips and transitions: name, settings and track lists.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceHeader {
    pub id: SequenceId,
    pub name: String,
    pub settings: SequenceSettings,
    pub video_tracks: Vec<Track>,
    pub audio_tracks: Vec<Track>,
}

impl SequenceHeader {
    fn of(sequence: &Sequence) -> SequenceHeader {
        let Sequence {
            id,
            name,
            settings,
            video_tracks,
            audio_tracks,
            clips: _,
            transitions: _,
        } = sequence;
        SequenceHeader {
            id: *id,
            name: name.clone(),
            settings: settings.clone(),
            video_tracks: video_tracks.clone(),
            audio_tracks: audio_tracks.clone(),
        }
    }

    /// The sequence with this header and the given contents.
    fn with_contents(
        &self,
        clips: BTreeMap<ClipId, Clip>,
        transitions: BTreeMap<TransitionId, Transition>,
    ) -> Sequence {
        let header = self.clone();
        Sequence {
            id: header.id,
            name: header.name,
            settings: header.settings,
            video_tracks: header.video_tracks,
            audio_tracks: header.audio_tracks,
            clips,
            transitions,
        }
    }
}

/// One changed object: how it looked before and after. `None` = it didn't exist.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    ProjectInfo {
        before: ProjectInfo,
        after: ProjectInfo,
    },
    Media {
        id: MediaId,
        before: Option<MediaSource>,
        after: Option<MediaSource>,
    },
    /// Only the header. The clips and transitions of an added or removed sequence are changes of their own.
    Sequence {
        id: SequenceId,
        before: Option<SequenceHeader>,
        after: Option<SequenceHeader>,
    },
    Clip {
        seq: SequenceId,
        id: ClipId,
        before: Option<Clip>,
        after: Option<Clip>,
    },
    Transition {
        seq: SequenceId,
        id: TransitionId,
        before: Option<Transition>,
        after: Option<Transition>,
    },
}

/// Which object a change is about.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ChangeKey {
    ProjectInfo,
    Media(MediaId),
    Sequence(SequenceId),
    Clip(SequenceId, ClipId),
    Transition(SequenceId, TransitionId),
}

impl Change {
    fn key(&self) -> ChangeKey {
        match self {
            Change::ProjectInfo { .. } => ChangeKey::ProjectInfo,
            Change::Media { id, .. } => ChangeKey::Media(*id),
            Change::Sequence { id, .. } => ChangeKey::Sequence(*id),
            Change::Clip { seq, id, .. } => ChangeKey::Clip(*seq, *id),
            Change::Transition { seq, id, .. } => ChangeKey::Transition(*seq, *id),
        }
    }

    fn is_noop(&self) -> bool {
        match self {
            Change::ProjectInfo { before, after } => before == after,
            Change::Media { before, after, .. } => before == after,
            Change::Sequence { before, after, .. } => before == after,
            Change::Clip { before, after, .. } => before == after,
            Change::Transition { before, after, .. } => before == after,
        }
    }

    /// Takes over the `after` value of a later change to the same object.
    fn continue_with(&mut self, later: Change) {
        match (self, later) {
            (Change::ProjectInfo { after, .. }, Change::ProjectInfo { after: new, .. }) => {
                *after = new;
            }
            (Change::Media { after, .. }, Change::Media { after: new, .. }) => *after = new,
            (Change::Sequence { after, .. }, Change::Sequence { after: new, .. }) => *after = new,
            (Change::Clip { after, .. }, Change::Clip { after: new, .. }) => *after = new,
            (Change::Transition { after, .. }, Change::Transition { after: new, .. }) => {
                *after = new;
            }
            _ => debug_assert!(false, "changes to different kinds of object"),
        }
    }
}

/// The project was not in the state the change set starts from, so the change set does not fit it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{object} is not in the state the undo history expects")]
pub struct ApplyError {
    /// The object that differs, e.g. `clip 00000000000000ab`.
    pub object: String,
}

/// Which side of each change to write.
#[derive(Clone, Copy)]
enum Side {
    Before,
    After,
}

impl Side {
    /// `(expected, target)`: the value that must be there now, and the value to write.
    fn pick<'a, T>(self, before: &'a T, after: &'a T) -> (&'a T, &'a T) {
        match self {
            Side::Before => (after, before),
            Side::After => (before, after),
        }
    }
}

/// Everything one edit changed. Written to JSON as a plain list of changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChangeSet(Vec<Change>);

impl ChangeSet {
    /// Compares two versions of a project. Equal projects give an empty set, and the same input always gives
    /// the same order.
    pub fn between(before: &Project, after: &Project) -> ChangeSet {
        let mut changes = Vec::new();

        let (info_before, info_after) = (ProjectInfo::of(before), ProjectInfo::of(after));
        if info_before != info_after {
            changes.push(Change::ProjectInfo {
                before: info_before,
                after: info_after,
            });
        }

        diff_maps(&before.media, &after.media, |id, before, after| {
            changes.push(Change::Media { id, before, after });
        });

        // The empty maps stand in for the contents of a sequence that exists on one side only.
        let (no_clips, no_transitions) = (BTreeMap::new(), BTreeMap::new());
        let added = after
            .sequences
            .keys()
            .filter(|id| !before.sequences.contains_key(id));
        for &id in before.sequences.keys().chain(added) {
            let (old, new) = (before.sequences.get(&id), after.sequences.get(&id));
            let (old_header, new_header) =
                (old.map(SequenceHeader::of), new.map(SequenceHeader::of));
            if old_header != new_header {
                changes.push(Change::Sequence {
                    id,
                    before: old_header,
                    after: new_header,
                });
            }
            diff_maps(
                old.map_or(&no_clips, |s| &s.clips),
                new.map_or(&no_clips, |s| &s.clips),
                |clip, before, after| {
                    changes.push(Change::Clip {
                        seq: id,
                        id: clip,
                        before,
                        after,
                    });
                },
            );
            diff_maps(
                old.map_or(&no_transitions, |s| &s.transitions),
                new.map_or(&no_transitions, |s| &s.transitions),
                |transition, before, after| {
                    changes.push(Change::Transition {
                        seq: id,
                        id: transition,
                        before,
                        after,
                    });
                },
            );
        }
        ChangeSet(changes)
    }

    /// `true` if nothing changed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The individual changes.
    pub fn changes(&self) -> &[Change] {
        &self.0
    }

    /// Undo: writes every `before` value. Every object must currently have its `after` value.
    ///
    /// On an error `project` may be partly changed, so call this on a copy.
    pub fn apply_before(&self, project: &mut Project) -> Result<(), ApplyError> {
        self.apply(project, Side::Before)
    }

    /// Redo: writes every `after` value. Every object must currently have its `before` value.
    ///
    /// On an error `project` may be partly changed, so call this on a copy.
    pub fn apply_after(&self, project: &mut Project) -> Result<(), ApplyError> {
        self.apply(project, Side::After)
    }

    fn apply(&self, project: &mut Project, side: Side) -> Result<(), ApplyError> {
        // A clip can only be written while its sequence exists. So sequences appear before the clips are
        // handled, and disappear after.
        for change in &self.0 {
            match change {
                Change::ProjectInfo { before, after } => {
                    let (expected, target) = side.pick(before, after);
                    ensure(ProjectInfo::of(project) == *expected, || {
                        "the project's name".to_owned()
                    })?;
                    target.write_to(project);
                }
                Change::Media { id, before, after } => {
                    let (expected, target) = side.pick(before, after);
                    let done = replace(&mut project.media, *id, expected, target);
                    ensure(done, || format!("media {id}"))?;
                }
                Change::Sequence { id, before, after } => {
                    let (expected, target) = side.pick(before, after);
                    let current = project.sequences.get(id).map(SequenceHeader::of);
                    ensure(current == *expected, || format!("sequence {id}"))?;
                    if let Some(header) = target {
                        let (clips, transitions) = match project.sequences.remove(id) {
                            Some(old) => (old.clips, old.transitions),
                            None => Default::default(),
                        };
                        project
                            .sequences
                            .insert(*id, header.with_contents(clips, transitions));
                    }
                }
                Change::Clip { .. } | Change::Transition { .. } => {}
            }
        }

        for change in &self.0 {
            match change {
                Change::Clip {
                    seq,
                    id,
                    before,
                    after,
                } => {
                    let (expected, target) = side.pick(before, after);
                    let done = project
                        .sequences
                        .get_mut(seq)
                        .is_some_and(|s| replace(&mut s.clips, *id, expected, target));
                    ensure(done, || format!("clip {id}"))?;
                }
                Change::Transition {
                    seq,
                    id,
                    before,
                    after,
                } => {
                    let (expected, target) = side.pick(before, after);
                    let done = project
                        .sequences
                        .get_mut(seq)
                        .is_some_and(|s| replace(&mut s.transitions, *id, expected, target));
                    ensure(done, || format!("transition {id}"))?;
                }
                _ => {}
            }
        }

        for change in &self.0 {
            if let Change::Sequence { id, before, after } = change
                && side.pick(before, after).1.is_none()
            {
                // Anything still inside is unknown to this change set and would be lost.
                let empty = project
                    .sequences
                    .remove(id)
                    .is_some_and(|s| s.clips.is_empty() && s.transitions.is_empty());
                ensure(empty, || format!("sequence {id}"))?;
            }
        }
        Ok(())
    }

    /// Adds the changes of the edit made right after this one, as if both had been one edit: the first
    /// `before` and the last `after` stay. Objects that end up as they started drop out.
    pub fn merge(&mut self, later: ChangeSet) {
        let mut index: BTreeMap<ChangeKey, usize> = self
            .0
            .iter()
            .enumerate()
            .map(|(i, change)| (change.key(), i))
            .collect();
        for change in later.0 {
            match index.get(&change.key()) {
                Some(&i) => self.0[i].continue_with(change),
                None => {
                    index.insert(change.key(), self.0.len());
                    self.0.push(change);
                }
            }
        }
        self.0.retain(|change| !change.is_noop());
    }
}

/// Calls `report` with (id, before, after) for every entry that differs between two maps.
fn diff_maps<K: Ord + Copy, V: Clone + PartialEq>(
    before: &BTreeMap<K, V>,
    after: &BTreeMap<K, V>,
    mut report: impl FnMut(K, Option<V>, Option<V>),
) {
    for (&id, old) in before {
        let new = after.get(&id);
        if new != Some(old) {
            report(id, Some(old.clone()), new.cloned());
        }
    }
    for (&id, new) in after {
        if !before.contains_key(&id) {
            report(id, None, Some(new.clone()));
        }
    }
}

/// Swaps `expected` for `target` in the map. `false`, with nothing changed, if `expected` isn't there.
fn replace<K: Ord, V: Clone + PartialEq>(
    map: &mut BTreeMap<K, V>,
    id: K,
    expected: &Option<V>,
    target: &Option<V>,
) -> bool {
    if map.get(&id) != expected.as_ref() {
        return false;
    }
    match target {
        Some(value) => map.insert(id, value.clone()),
        None => map.remove(&id),
    };
    true
}

fn ensure(ok: bool, object: impl FnOnce() -> String) -> Result<(), ApplyError> {
    if ok {
        Ok(())
    } else {
        Err(ApplyError { object: object() })
    }
}
