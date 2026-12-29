//! The one place where the project changes (ADR 0006, section 1): execute, undo, redo.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use crate::edit::{Command, EditError, Outcome, join};
use crate::history::{ApplyError, ChangeSet, Entry, History, MergeKey};
use crate::id::IdGen;
use crate::model::Project;
use crate::validate::ValidationError;

/// The undo label for a project file that was changed by something other than the app.
pub const CHANGED_OUTSIDE: &str = "Changed outside CutThisShitOut";

/// Owns the open project and its undo history. Lives on the UI thread; other threads get a [`snapshot`].
///
/// [`snapshot`]: Editor::snapshot
pub struct Editor {
    project: Arc<Project>,
    revision: u64,
    history: History,
    ids: Box<dyn IdGen>,
}

impl Editor {
    /// Starts editing `project` with an empty history. The project should be valid, as it is after loading:
    /// every edit of an invalid project is refused unless it repairs it.
    pub fn new(project: Project, ids: Box<dyn IdGen>) -> Editor {
        Editor::with_history_limit(project, ids, crate::history::DEFAULT_LIMIT)
    }

    /// Like [`new`](Self::new), keeping at most `limit` undo steps.
    pub fn with_history_limit(project: Project, ids: Box<dyn IdGen>, limit: usize) -> Editor {
        Editor {
            project: Arc::new(project),
            revision: 0,
            history: History::with_limit(limit),
            ids,
        }
    }

    /// The current project.
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Goes up by 1 with every change, undo and redo. Not saved; starts at 0.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The project for another thread, with its revision number.
    pub fn snapshot(&self) -> (Arc<Project>, u64) {
        (Arc::clone(&self.project), self.revision)
    }

    /// Runs a command as one undo step. On an error nothing changes. A command that changes nothing succeeds
    /// without an undo entry and without a new revision.
    pub fn execute(&mut self, command: Command) -> Result<Outcome, EditError> {
        self.run(command, None)
    }

    /// Runs one of several quickly repeated edits, such as arrow-key nudges. It joins the previous undo step
    /// if that was made with an equal `key` at most a second before `now`.
    pub fn execute_merging(
        &mut self,
        command: Command,
        key: MergeKey,
        now: Instant,
    ) -> Result<Outcome, EditError> {
        self.run(command, Some((key, now)))
    }

    /// Ends merging: the next edit gets its own undo step whatever its key.
    pub fn close_merge(&mut self) {
        self.history.close_merge();
    }

    /// Replaces the whole project as one undo step, for example after reloading a file that was edited
    /// outside the app (label [`CHANGED_OUTSIDE`]). On an error nothing changes.
    pub fn replace_project(
        &mut self,
        project: Project,
        label: impl Into<String>,
    ) -> Result<(), EditError> {
        self.commit(project, label.into(), None)
    }

    fn run(
        &mut self,
        command: Command,
        merge: Option<(MergeKey, Instant)>,
    ) -> Result<Outcome, EditError> {
        let mut next = (*self.project).clone();
        let mut ids = UnusedIds {
            used: used_ids(&next),
            source: &mut *self.ids,
        };
        let outcome = command.apply(&mut next, &mut ids)?;
        self.commit(next, command.label().to_owned(), merge)?;
        Ok(outcome)
    }

    /// Checks the new project, records what changed and makes it the current one.
    fn commit(
        &mut self,
        next: Project,
        label: String,
        merge: Option<(MergeKey, Instant)>,
    ) -> Result<(), EditError> {
        let changes = ChangeSet::between(&self.project, &next);
        if changes.is_empty() {
            return Ok(());
        }
        // NaN is not equal to itself, so undo would never find the state it expects.
        #[allow(clippy::eq_op)]
        if changes != changes {
            return Err(EditError::NotANumber);
        }
        next.validate().map_err(EditError::Invalid)?;

        let entry = Entry { label, changes };
        match merge {
            Some((key, now)) => self.history.push_merging(entry, key, now),
            None => self.history.push(entry),
        }
        self.set_project(next);
        Ok(())
    }

    fn set_project(&mut self, project: Project) {
        self.project = Arc::new(project);
        self.revision += 1;
    }

    /// `true` if there is an edit to undo.
    pub fn can_undo(&self) -> bool {
        self.history.next_undo().is_some()
    }

    /// `true` if there is an undone edit to redo.
    pub fn can_redo(&self) -> bool {
        self.history.next_redo().is_some()
    }

    /// Name of the edit that [`undo`](Self::undo) would take back.
    pub fn undo_label(&self) -> Option<&str> {
        self.history.next_undo().map(|entry| entry.label.as_str())
    }

    /// Name of the edit that [`redo`](Self::redo) would apply again.
    pub fn redo_label(&self) -> Option<&str> {
        self.history.next_redo().map(|entry| entry.label.as_str())
    }

    /// Takes back the last edit. `Ok(false)` if there is none.
    ///
    /// An error means a bug in the app: the history doesn't fit the project. Nothing changes then, and the
    /// caller should log the error.
    pub fn undo(&mut self) -> Result<bool, UndoError> {
        let Some(entry) = self.history.next_undo() else {
            return Ok(false);
        };
        let mut next = (*self.project).clone();
        entry.changes.apply_before(&mut next)?;
        next.validate().map_err(UndoError::Invalid)?;
        self.history.step_back();
        self.set_project(next);
        Ok(true)
    }

    /// Applies the last undone edit again. `Ok(false)` if there is none. Errors as for [`undo`](Self::undo).
    pub fn redo(&mut self) -> Result<bool, UndoError> {
        let Some(entry) = self.history.next_redo() else {
            return Ok(false);
        };
        let mut next = (*self.project).clone();
        entry.changes.apply_after(&mut next)?;
        next.validate().map_err(UndoError::Invalid)?;
        self.history.step_forward();
        self.set_project(next);
        Ok(true)
    }
}

/// Undo or redo was refused because the history doesn't fit the project.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum UndoError {
    #[error(transparent)]
    Mismatch(#[from] ApplyError),
    #[error("the restored project would be invalid: {}", join(.0))]
    Invalid(Vec<ValidationError>),
}

/// Passes on ids from `source`, skipping those the project already uses (ADR 0005, section 3).
struct UnusedIds<'a> {
    used: HashSet<u64>,
    source: &'a mut dyn IdGen,
}

impl IdGen for UnusedIds<'_> {
    fn next_u64(&mut self) -> u64 {
        loop {
            let id = self.source.next_u64();
            if self.used.insert(id) {
                return id;
            }
        }
    }
}

/// The numbers of all ids in the project, whatever their kind.
fn used_ids(project: &Project) -> HashSet<u64> {
    let mut used: HashSet<u64> = project.media.keys().map(|id| id.as_u64()).collect();
    for (id, sequence) in &project.sequences {
        used.insert(id.as_u64());
        let tracks = sequence.video_tracks.iter().chain(&sequence.audio_tracks);
        used.extend(tracks.map(|track| track.id.as_u64()));
        used.extend(sequence.transitions.keys().map(|id| id.as_u64()));
        for (id, clip) in &sequence.clips {
            used.insert(id.as_u64());
            used.extend(clip.link.map(|link| link.as_u64()));
        }
    }
    used
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    use super::*;
    use crate::edit::Notice;
    use crate::edit::test_command::TestCommand as T;
    use crate::id::{ClipId, SequenceId, SequentialIds, TrackId};
    use crate::model::{Color, Sequence, SequenceSettings, Track};
    use crate::time::{FrameRate, Time};

    fn secs(seconds: i64) -> Time {
        Time::from_seconds(seconds).unwrap()
    }

    fn project() -> Project {
        let mut project = Project::new("Test");
        let id = SequenceId::from_u64(1);
        project.sequences.insert(
            id,
            Sequence {
                id,
                name: "Main".to_owned(),
                settings: SequenceSettings {
                    width: 1920,
                    height: 1080,
                    frame_rate: FrameRate::from_integer(30).unwrap(),
                    sample_rate: 48000,
                    background: Color::default(),
                },
                video_tracks: vec![Track::new(TrackId::from_u64(2))],
                audio_tracks: vec![Track::new(TrackId::from_u64(3))],
                clips: BTreeMap::new(),
                transitions: BTreeMap::new(),
            },
        );
        project
    }

    fn editor() -> Editor {
        Editor::new(project(), Box::new(SequentialIds::new()))
    }

    fn rename(name: &str) -> Command {
        Command::Test(T::Rename(name.to_owned()))
    }

    fn add(start: i64) -> Command {
        Command::Test(T::AddText {
            start: secs(start),
            duration: secs(1),
        })
    }

    fn move_to(clip: ClipId, start: i64) -> Command {
        Command::Test(T::MoveClip {
            clip,
            start: secs(start),
        })
    }

    fn group(commands: Vec<Command>) -> Command {
        Command::Group {
            label: "Several".to_owned(),
            commands,
        }
    }

    fn random_command(project: &Project, rng: &mut StdRng, depth: u32) -> Command {
        let clips: Vec<ClipId> = project
            .sequences
            .values()
            .flat_map(|s| s.clips.keys().copied())
            .collect();
        let kind = rng.random_range(0..12);
        if kind == 0 {
            return rename(&format!("name {}", rng.random_range(0..3)));
        }
        if kind == 1 && depth == 0 {
            let commands = (0..rng.random_range(0..4))
                .map(|_| random_command(project, rng, 1))
                .collect();
            return group(commands);
        }
        if kind == 2 {
            return Command::Test(T::Fail);
        }
        if kind < 7 || clips.is_empty() {
            return add(rng.random_range(0..30)); // refused when it lands on another clip
        }
        let clip = clips[rng.random_range(0..clips.len())];
        match kind {
            7 | 8 => move_to(clip, rng.random_range(-1..30)),
            9 => Command::Test(T::SetOpacity {
                clip,
                opacity: rng.random_range(0.0..=1.0),
            }),
            _ => Command::Test(T::DeleteClip(clip)),
        }
    }

    /// Runs random commands with random undos and redos in between, comparing every state with a plain list
    /// of whole projects. Then undoes everything and redoes everything.
    #[test]
    fn random_commands_undo_and_redo_exactly() {
        let mut refused = 0;
        for seed in 0..60 {
            let mut rng = StdRng::seed_from_u64(seed);
            let mut editor = editor();
            let mut states = vec![editor.project().clone()];
            let mut at = 0;
            for _ in 0..80 {
                let revision = editor.revision();
                match rng.random_range(0..10) {
                    0 | 1 => {
                        let moved = editor.undo().unwrap();
                        assert_eq!(moved, at > 0);
                        at -= usize::from(moved);
                    }
                    2 => {
                        let moved = editor.redo().unwrap();
                        assert_eq!(moved, at + 1 < states.len());
                        at += usize::from(moved);
                    }
                    _ => {
                        let command = random_command(editor.project(), &mut rng, 0);
                        refused += usize::from(editor.execute(command).is_err());
                        if editor.revision() != revision {
                            states.truncate(at + 1);
                            states.push(editor.project().clone());
                            at += 1;
                        }
                    }
                }
                assert_eq!(*editor.project(), states[at], "seed {seed}");
                assert_eq!(editor.can_undo(), at > 0);
                assert_eq!(editor.can_redo(), at + 1 < states.len());
            }
            while editor.redo().unwrap() {}
            for state in states.iter().rev().skip(1) {
                assert!(editor.undo().unwrap());
                assert_eq!(editor.project(), state, "seed {seed}");
            }
            assert!(!editor.undo().unwrap());
            for state in states.iter().skip(1) {
                assert!(editor.redo().unwrap());
                assert_eq!(editor.project(), state, "seed {seed}");
            }
            assert!(!editor.redo().unwrap());
        }
        assert!(refused > 100, "the test should cover refused commands");
    }

    /// Runs a command that must fail, and checks that it leaves no trace, not even in the redo part.
    fn check_refused(editor: &mut Editor, command: Command) -> EditError {
        let (project, revision) = editor.snapshot();
        let entries = editor.history.len();
        let labels = (
            editor.undo_label().map(str::to_owned),
            editor.redo_label().map(str::to_owned),
        );
        let error = editor.execute(command).unwrap_err();
        assert!(Arc::ptr_eq(&project, &editor.project));
        assert_eq!(editor.revision(), revision);
        assert_eq!(editor.history.len(), entries);
        assert_eq!(editor.undo_label(), labels.0.as_deref());
        assert_eq!(editor.redo_label(), labels.1.as_deref());
        error
    }

    #[test]
    fn a_failing_command_changes_nothing() {
        let mut editor = editor();
        let clip = editor.execute(add(0)).unwrap().select[0];
        editor.execute(rename("b")).unwrap();
        editor.undo().unwrap();

        let error = check_refused(&mut editor, Command::Test(T::Fail));
        assert!(matches!(error, EditError::Refused(_)));
        // The group's first command works; it must be dropped with the rest.
        let error = check_refused(
            &mut editor,
            group(vec![rename("c"), Command::Test(T::Fail)]),
        );
        assert!(matches!(error, EditError::Refused(_)));
        // Lands on the existing clip.
        let error = check_refused(&mut editor, add(0));
        assert!(matches!(error, EditError::Invalid(_)));
        let nan = Command::Test(T::SetOpacity {
            clip,
            opacity: f32::NAN,
        });
        assert_eq!(check_refused(&mut editor, nan), EditError::NotANumber);

        assert!(editor.redo().unwrap());
        assert_eq!(editor.project().name, "b");
    }

    #[test]
    fn a_command_without_effect_makes_no_entry() {
        let mut editor = editor();
        editor.execute(rename("b")).unwrap();
        editor.undo().unwrap();
        let revision = editor.revision();

        editor.execute(rename("Test")).unwrap();
        editor.execute(group(vec![])).unwrap();
        // The outcome still arrives, e.g. "Gap not closed: A1 is in the way".
        let outcome = editor
            .execute(Command::Test(T::Notify("in the way".to_owned())))
            .unwrap();
        assert_eq!(outcome.notice, Some(Notice::new("in the way")));

        assert_eq!(editor.revision(), revision);
        assert!(!editor.can_undo());
        assert!(editor.can_redo(), "nothing changed, so redo must survive");
    }

    #[test]
    fn a_group_is_one_entry_with_one_outcome() {
        let mut editor = editor();
        let outcome = editor
            .execute(group(vec![
                add(0),
                Command::Test(T::Notify("one".to_owned())),
                add(5),
                Command::Test(T::Notify("two".to_owned())),
                // The first clip: 1 to 3 are taken by the sequence and its tracks.
                Command::Test(T::DeleteClip(ClipId::from_u64(4))),
            ]))
            .unwrap();
        assert_eq!(outcome.select, [ClipId::from_u64(5)]);
        assert_eq!(outcome.notice, Some(Notice::new("one; two")));
        assert_eq!(editor.undo_label(), Some("Several"));
        assert_eq!(editor.revision(), 1);

        assert!(editor.undo().unwrap());
        assert_eq!(*editor.project(), project());
        assert!(!editor.can_undo());
        assert_eq!(editor.redo_label(), Some("Several"));
        assert_eq!(editor.revision(), 2);
    }

    fn start_of(editor: &Editor, clip: ClipId) -> Time {
        editor.project().sequences[&SequenceId::from_u64(1)].clips[&clip].start
    }

    #[test]
    fn quick_nudges_of_the_same_clip_are_one_entry() {
        let mut editor = editor();
        let a = editor.execute(add(0)).unwrap().select[0];
        let b = editor.execute(add(20)).unwrap().select[0];
        let key = |clip| MergeKey::Nudge(BTreeSet::from([clip]));
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);

        // Each one comes within a second of the previous one, though not of the first.
        for (i, ms) in [(1, 0), (2, 900), (3, 1800)] {
            editor
                .execute_merging(move_to(a, i), key(a), at(ms))
                .unwrap();
        }
        assert_eq!(editor.history.len(), 3);
        // Too late, then another clip, then after an explicit close: a new entry each time.
        editor
            .execute_merging(move_to(a, 4), key(a), at(2801))
            .unwrap();
        editor
            .execute_merging(move_to(b, 21), key(b), at(2900))
            .unwrap();
        editor.close_merge();
        editor
            .execute_merging(move_to(b, 22), key(b), at(2950))
            .unwrap();
        assert_eq!(editor.history.len(), 6);

        for _ in 0..3 {
            editor.undo().unwrap();
        }
        assert_eq!(start_of(&editor, a), secs(3));
        editor.undo().unwrap();
        assert_eq!(start_of(&editor, a), secs(0));
        editor.redo().unwrap();
        assert_eq!(start_of(&editor, a), secs(3));

        // Undo and redo end the gesture, and a normal edit in between does too.
        editor
            .execute_merging(move_to(a, 5), key(a), at(1900))
            .unwrap();
        assert_eq!(editor.history.len(), 4);
        editor.execute(move_to(a, 6)).unwrap();
        editor
            .execute_merging(move_to(a, 7), key(a), at(1950))
            .unwrap();
        assert_eq!(editor.history.len(), 6);
    }

    #[test]
    fn nudges_that_cancel_out_leave_no_entry() {
        let mut editor = editor();
        let clip = editor.execute(add(0)).unwrap().select[0];
        let key = MergeKey::Nudge(BTreeSet::from([clip]));
        let now = Instant::now();
        editor
            .execute_merging(move_to(clip, 1), key.clone(), now)
            .unwrap();
        editor
            .execute_merging(move_to(clip, 0), key.clone(), now)
            .unwrap();
        assert_eq!(editor.history.len(), 1);
        assert_eq!(editor.revision(), 3);
        // The next nudge must not join the entry that added the clip.
        editor.execute_merging(move_to(clip, 1), key, now).unwrap();
        assert_eq!(editor.history.len(), 2);
        editor.undo().unwrap();
        assert_eq!(start_of(&editor, clip), secs(0));
    }

    #[test]
    fn an_undo_that_does_not_fit_is_refused() {
        let mut editor = editor();
        let clip = editor.execute(add(0)).unwrap().select[0];
        // Not possible through the public API: change the project behind the history's back.
        let mut tampered = editor.project().clone();
        let sequence = tampered.sequences.values_mut().next().unwrap();
        sequence.clips.get_mut(&clip).unwrap().start = secs(9);
        editor.project = Arc::new(tampered);

        let (before, revision) = editor.snapshot();
        assert!(matches!(editor.undo(), Err(UndoError::Mismatch(_))));
        assert!(Arc::ptr_eq(&before, &editor.project));
        assert_eq!(editor.revision(), revision);
        assert!(editor.can_undo());
    }
}
