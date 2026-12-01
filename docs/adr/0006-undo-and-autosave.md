# ADR 0006: Undo history and autosave

**Status:** Proposed · **Date:** 2026-12-01 · **Related:** [0004 project folder and file format](0004-project-folder-and-file-format.md),
[0005 timeline data model](0005-timeline-data-model.md)

## In one paragraph

Every change to a project goes through **one function**: it copies the project, lets a **command** (like "Split
clip") change the copy, checks the rules from ADR 0005, and then **compares the copy with the original** to find
out which objects changed. Those before/after pairs form one **undo entry**. Undo puts the "before" values back,
redo puts the "after" values back. Nobody has to write an "inverse" for each command, so undo can't drift out of
step with the commands. Each entry is also appended as one line to an **undo journal** (`history/undo.jsonl`), so
the history survives closing the app. There is **no Save button**: the project file is rewritten (atomically, ADR
0004) about a second after every change, and the journal is written even sooner. After a crash the journal brings
back the last few changes. **Background jobs** (copying media, proxies, thumbnails, export) never change the
project. They only write files in `media/`, `proxies/`, `cache/` or the export folder, so they can never create
undo entries. **Staging:** the MVP builds the in-memory undo and the autosave of the project file and backups.
The journal (persistent undo and crash recovery from it) is added in phase 2 without changing the project file
format (section 8).

## Context

From `docs/QUESTION_CATALOG.md`, section 7 and the target machine:

- **Autosave every few seconds.**
- **Persistent undo history** that survives closing and reopening.
- **Background proxies** and **background export** while editing continues. These must not show up in undo.
- The laptop is slow (2 cores), so saving must never freeze the UI.
- The project file is human-readable and may be **edited by hand or restored from git** (ADR 0004). The undo
  system must cope with a project file it didn't write.

Explained terms:

- A **command** is a value that describes one user action, like `Split { clip, at }`. Running it changes the
  project.
- The **undo stack** is the list of past changes. A **cursor** marks where you are in it. Undo moves the cursor
  back, redo moves it forward. Making a new change after some undos throws away the "redo" part. This is the
  usual linear behaviour in almost every editor.
- A **snapshot** is a complete copy of the project at one moment.
- **Structural sharing**: two snapshots share the parts that didn't change instead of copying them. In Rust this
  is done with `Arc` (a shared, reference-counted pointer) or crates like `imbl` and `rpds`.
- A **journal** (or log) is a file that is only ever appended to, one line per event. Appending is fast and a
  crash can at worst damage the last line.
- **JSON Lines** (`.jsonl`): a text file with one complete JSON value per line.
- **Debouncing**: waiting until changes have stopped for a short moment before doing something expensive, so ten
  quick clicks cause one save instead of ten.

## Options considered

### A. How undo works in memory

| Option | How it works | Pros | Cons |
|---|---|---|---|
| **1. Command pattern with inverses** (Qt's `QUndoCommand`, Kdenlive) | Every command has `do()` and a hand-written `undo()` | Very little memory. Well known | Every command needs a correct inverse. A small bug (forgetting to restore a link id) silently corrupts the project several undos later. Inverses are code, so they can't be saved to disk directly |
| **2. Full snapshots with structural sharing** (`imbl`, `rpds` or `Arc`) | After every change, keep the whole previous project. Undo = switch back | Correct by construction. Undo is instant | Saving the history to disk means writing whole snapshots or computing a difference anyway. `imbl`/`rpds` types would appear in every model struct, more for a learner to understand |
| **3. Operation log / event sourcing** | Store only the commands. Rebuild any state by replaying commands from the start | Tiny, readable history file | Replaying an old history with a newer app version can give a *different* result if a command's behaviour was fixed in between. Then history and project file disagree. Gets slow without checkpoints |
| **4. Change sets by comparing** (chosen) | Run the command on a copy, compare copy and original, store before/after of each changed object | Correct by construction like option 2, but stores only what changed. The stored data is plain model values, so it can go to disk as-is. Doesn't depend on how commands work | Needs `PartialEq` on all model types and objects keyed by id (ADR 0005 already provides both). Comparing costs a little time on every edit |

### B. How the history is stored on disk

1. **Not at all.** Fails the requirement.
2. **Commands, replayed on open** (option A3). Same version-drift problem as above.
3. **A full snapshot per step.** Simple, but 1000 steps × a 200 KB project is 200 MB.
4. **A journal of change sets plus one starting snapshot** (chosen). Small, appended line by line, and the
   project file stays the single source of truth: the journal only describes how the project got there.

### C. Autosave model

1. **Classic Save plus a separate recovery file** (Kdenlive, most desktop editors). The user decides when the
   real file changes. Costs: two versions of the project exist at once, "unsaved changes?" dialogs, and a
   recovery dialog after crashes. Confusing next to persistent undo: what does "unsaved" mean if undo history is
   saved anyway?
2. **Always saved** (Clipchamp, Google Docs, most phone apps). The project file follows every change within about a
   second. Mistakes are fixed with undo, which now survives restarts, and with rotating backups. No Save button,
   no "unsaved changes" dialog.

## Decision

### 1. One way to change the project

```rust
/// One user action that changes the project. Plain data: no closures, no references.
pub enum Command {
    AddMedia { media: MediaSource },             // probe already done by the media layer
    AddToTimeline { media: MediaId, at: Time },  // creates video + linked audio clips (overwrite)
    Move { clip: ClipId, start: Time },          // moves the link group (overwrite where it lands)
    Trim { clip: ClipId, edge: Edge, to: Time }, // drags the In or Out edge
    Split { clip: ClipId, at: Time },
    Delete { clips: Vec<ClipId> },
    CloseGap { track: TrackId, at: Time },       // UI label: "Delete gap"
    CloseAllGaps { track: TrackId },
    DetachAudio { clip: ClipId },
    SetMuted { clip: ClipId, muted: bool },
    SetLook { clip: ClipId, look: Look },
    /// Several commands applied to the same copy, recorded as ONE undo entry
    /// (e.g. "import a file and place it on the timeline").
    Group { label: String, commands: Vec<Command> },
    // ... one variant per action; the command palette lists these
}

impl Command {
    /// Change `project` in place. No files, no clock, no threads: easy to test.
    pub fn apply(&self, project: &mut Project, ids: &mut dyn IdGen) -> Result<(), EditError>;
    /// Shown in the UI as "Undo Split clip".
    pub fn label(&self) -> &str;
}

pub struct Editor {
    project: Arc<Project>, // Arc: background threads can hold a read-only copy cheaply
    revision: u64,         // +1 on every execute, undo and redo (ADR 0003 uses it to drop stale frames)
    history: History,
    ids: Box<dyn IdGen>,
}

impl Editor {
    pub fn execute(&mut self, cmd: Command) -> Result<(), EditError> {
        let mut next = (*self.project).clone();       // 1. work on a copy
        cmd.apply(&mut next, &mut *self.ids)?;        // 2. on error the copy is dropped: nothing changed
        next.validate()?;                             // 3. rules from ADR 0005
        let changes = ChangeSet::between(&self.project, &next); // 4. what is different?
        if changes.is_empty() {
            return Ok(()); // the command changed nothing: no undo entry
        }
        self.history.push(Entry { label: cmd.label().to_string(), changes });
        self.project = Arc::new(next);                // 5. the copy becomes the project
        self.revision += 1;                           //    engine and saver are notified (section 4)
        Ok(())
    }
}
```

`execute`, `undo` and `redo` are the **only** functions that change the project, and they run only on the UI
thread. Everything else gets a read-only `Arc<Project>` together with its revision number. The revision is a
runtime counter only: it is not saved, and it starts again at 0 when the project is opened.

**Cost check.** Cloning a project with 1000 clips is roughly a megabyte of memory copying, well under a
millisecond even on the laptop. Comparing walks the sorted id maps side by side. If profiling ever shows the copy
matters, the entities can be wrapped in `Arc` with `Arc::make_mut` (copy only what's written to) without changing
anything else in this design.

### 2. Change sets

```rust
/// One changed object: how it looked before and after. `None` = it didn't exist.
pub enum Change {
    ProjectInfo { before: ProjectInfo, after: ProjectInfo },          // name and other top-level fields
    Media      { id: MediaId, before: Option<MediaSource>, after: Option<MediaSource> },
    Sequence   { id: SequenceId, before: Option<SequenceHeader>, after: Option<SequenceHeader> }, // settings + track lists
    Clip       { seq: SequenceId, id: ClipId, before: Option<Clip>, after: Option<Clip> },
    Transition { seq: SequenceId, id: TransitionId, before: Option<Transition>, after: Option<Transition> },
}

pub struct ChangeSet(Vec<Change>);
```

- **Undo** writes every `before` back (removing objects whose `before` is `None`), **redo** writes every `after`.
  Objects are independent and keyed by id, so the order doesn't matter. `validate()` runs afterwards as a safety
  net. If it ever fails, that is a bug: the app refuses the undo and logs the details instead of loading a broken
  state.
- The granularity is "one clip", "one media item", and so on. Moving a clip changes one `Clip`. "Close all gaps"
  on a track with 300 clips records 300 clips, about 300 KB. That's fine.

**One gesture, one entry.** Dragging a clip, trimming an edge or moving a volume slider shows a live preview but
only runs a command when the mouse button is released. Repeated keyboard nudges (arrow keys) on the same clips
within one second are merged into one entry (the merged entry keeps the first `before` and the last `after`).
Typing in a text clip is merged the same way and closed when the text field loses focus.

**Limits.** By default the history keeps **1000 entries**. When there are more, the oldest are dropped. A
safety cap of **64 MiB** for the journal file applies as well, whichever limit is reached first. Both are
settings.

### 3. The undo journal on disk: `history/undo.jsonl`

One file, JSON Lines, appended to on every change:

```text
{"format":"cutthisshitout-history","version":1,"project_version":1,"base_state":0,"base":{ …full project… }}
{"op":"edit","state":1,"parent":0,"label":"Add media","at":"2026-12-01T10:14:40Z","changes":[ … ]}
{"op":"edit","state":2,"parent":1,"label":"Split clip","at":"2026-12-01T10:15:02Z","changes":[ … ]}
{"op":"saved","state":2,"hash":"9a0f3c…"}
{"op":"undo","to":1}
{"op":"edit","state":3,"parent":1,"label":"Delete clip","at":"2026-12-01T10:15:30Z","changes":[ … ]}
{"op":"saved","state":3,"hash":"41be07…"}
```

- **Line 1** is a header with the journal's format version, the project schema version it belongs to, and
  the **base**: a full copy of the project at the oldest state that can still be undone to.
- **`edit`** lines carry the change set. `state` is a number that is never reused within the journal. `parent`
  is the state the edit was made on. In the example, state 2 was undone and replaced by state 3, so state 2 is
  an abandoned branch.
- **`undo` / `redo`** lines just record where the cursor moved.
- **`saved`** lines are written by the saver after it has replaced the project file. They hold the BLAKE3 hash of
  the bytes it wrote. This is how the app later recognises which state a project file corresponds to, without
  putting a changing "state number" into the project file (which would show up in every git diff).
- **Write order**: a change is appended to the journal *before* the project file is rewritten, so the journal
  is never behind the project file.
- **Damage**: an incomplete last line (crash during append) is ignored.
- **Compaction**: on open, and whenever the file passes the limits, the journal is rewritten from scratch (temp
  file plus rename, ADR 0004). Entries beyond the limit are folded into a new base, abandoned branches and old
  `undo`/`redo`/`saved` lines are dropped, and only the current cursor and the last `saved` record are kept.

### 4. Autosave cadence

All disk writing happens on one background **saver thread**. The UI thread only sends it `Arc<Project>` snapshots
and journal lines through a channel, so a slow disk can never freeze the UI.

| What | When | Durability |
|---|---|---|
| Journal line (phase 2) | immediately on every edit, undo and redo | `fsync` at most once per second, and always before the project file is replaced |
| `project.ctso.json` | **1 s after the last change** (debounce), but at least every **5 s** while changes keep coming, and immediately when the project is closed | atomic write (ADR 0004), then a `saved` line (phase 2) |
| Backup in `backups/` | every **10 min** of editing (only if something changed), and before a format migration. The newest **20** are kept | atomic write |
| `cache/session.json`: view state only (playhead, zoom and scroll, proxy-vs-original toggle, remembered import choice, last "fit under X MB" value) | on change (debounced about 1 s) and on close | atomic write; never part of undo; safe to delete (ADR 0004) |

What can be lost once the journal exists (phase 2; the MVP limits are in section 8):

- **The app crashes:** nothing. The journal lines are already handed to the operating system, which writes them
  out even though the app died.
- **Power loss or kernel crash:** at most about the last second of edits (the fsync batching window).
- **The project file is damaged on disk:** the newest backup plus the journal.

### 5. Opening a project: matching the file with its history

The project file is always the truth. The journal explains how it got there. On open, the app hashes the loaded
project (in its saved form) and compares that with the `saved` records in the journal:

| Situation | How it's detected | What happens |
|---|---|---|
| Normal | file hash = last `saved` record, and that state is the journal's current state | open with the full history |
| **Crash before the last autosave** | file hash = last `saved` record, but the journal has changes after it | walk from the saved state to the journal's current state (back through undone entries and forward through new ones, if there were undos after the save), applying each change to the file and checking that each `before` matches what's there. Then save, and show "Restored 3 changes made just before the app closed". They can be undone like any other change |
| **Older file put back** (from git or a backup) | file hash = an *older* `saved` record | keep the file as it is. Move the undo cursor to that state, so the newer changes are still reachable with **Redo** |
| **File edited outside the app** (hand repair, `git merge`) | the hash matches no `saved` record | rebuild the last saved state from the base plus the journal, compare it with the file, and add one entry "Changed outside CutThisShitOut". Undo can step back over the outside edit |
| Journal missing, unreadable, or from another schema version | header can't be read, or `project_version` differs | move it to `history/archive/` and start a fresh history from the current file. Show a short notice |

If any `before` check fails while walking the journal, the app stops at the last state that matched, moves the
journal to `history/archive/` and says so. It never guesses.

If the file changes on disk *while* the project is open, ADR 0004's check pauses autosave and asks whether to
reload or overwrite. "Reload" turns the outside edit into a "Changed outside CutThisShitOut" entry in the same way.

### 6. Background jobs never touch the project

The rule: **the project only changes through `Editor::execute`, `undo` and `redo`**. Background jobs receive
read-only snapshots and produce files, never project changes.

| Job | Reads | Writes | Changes the project? |
|---|---|---|---|
| Probe (at import, a light job in ADR 0003's job runner) | original file headers | nothing; returns a `Probe` value | no. When it returns (milliseconds), the UI thread finishes the user's import by running the `AddMedia` command, which is one normal undo entry |
| Frame index | original file packets | `cache/index/<media-id>.idx` | no |
| Copy or hard link into `media/` (ADR 0004) | original file | `media/<name>` (copy: temp name, then rename; link: instant) | no. The `AddMedia` entry already holds the final `media/<name>` path. Until the user has chosen copy or link, and while a copy runs, the app plays the original from its `imported_from` location. Answering the inline bar is not an edit either |
| Proxy generation | `media/` | `proxies/<media-id>/` | no |
| Thumbnails, waveforms | `media/` or proxies | `cache/` | no |
| Export | an `Arc<Project>` snapshot taken when the export starts | the export file | no. Later edits don't affect a running export |
| Saver | snapshots and journal lines | project file, journal, backups | no |

Progress and status ("copying 40 %", "proxy ready", "missing") live in a separate **runtime status table** in the
app, keyed by media id. It is not part of the project, not saved and not undoable, and it is rebuilt on open by
looking at the disk.

Edge cases:

- **Undoing an import while its copy is running** cancels the copy and deletes the temp file. A finished copy stays
  in `media/`, because redo may need it.
- **"Clean up unused media"** (an explicit command, later) deletes files in `media/` that neither the project
  **nor any undo entry** refers to, after showing the list and asking. Otherwise an undo could bring back a clip
  whose file was deleted.

### 7. Format upgrades

When a project file is migrated to a newer schema version (ADR 0004), the old journal belongs to the old version.
For now it is moved to `history/archive/` and a fresh history starts. The user is told "Undo history from before
the update was archived". Should that become annoying, there is a clean upgrade path: rebuild each historical
state from base plus journal, migrate each one with the same migration functions, and compare neighbours again to
produce a new journal.

### 8. What the MVP builds, and what phase 2 adds

The owner wants project folders and autosave in the MVP, while persistent undo can wait for phase 2. The split:

| Part | MVP | Phase 2 |
|---|---|---|
| `Command`, `Editor::execute / undo / redo`, change sets, 1000-entry in-memory history, gesture merging | ✔ | |
| Saver thread: atomic `project.ctso.json` writes (1 s debounce, at most 5 s apart, on close), outside-edit check, backups every 10 min (keep 20) | ✔ | |
| `cache/session.json` (view state: playhead, zoom and scroll, proxy-vs-original toggle, remembered import choice, last "fit under X MB" value; debounced about 1 s and on close) | ✔ | |
| `history/undo.jsonl`: `edit`/`undo`/`redo`/`saved` lines, fsync batching, compaction | | ✔ |
| Opening with history (section 5 table), crash recovery from the journal, "Changed outside" entries | | ✔ |
| "Duplicate project" | | ✔ |

Rules that keep the MVP compatible with phase 2:

- The project file contains **no** history data, no state numbers and no hashes, so phase 2 needs no format change
  for the journal.
- The MVP's `History` entries already hold full `Change` values with `before` and `after`, which serialize with
  serde. Phase 2 only adds writing them out.
- The saver already computes the BLAKE3 hash of every file it writes (needed for the outside-edit check). Phase 2
  appends that hash as a `saved` line.
- A phase-2 app opening an MVP project finds no journal. That is the "journal missing" row of section 5: start a
  fresh history from the file. No notice is needed, because there was never a journal.
- In the MVP, undo history ends when the project is closed, and an app crash loses at most the changes since the
  last autosave (up to about 5 s). The backups protect against everything worse.

## Consequences

**Good**

- Undo is correct by construction: no per-command inverse code that can get out of step.
- One code path (`execute`) for every change gives one place for validation, undo, autosave and (later) the
  command palette. Commands are plain data, so they are easy to list, test and bind to shortcuts.
- The history survives restarts, crashes, hand edits and git checkouts, and the project file always remains the
  single source of truth.
- No Save button and no "unsaved changes" dialog. This fits the Clipchamp-style "it just works" feel.
- Background work can never sneak changes into the undo history, because it has no way to change the project.

**Bad / costs**

- Every edit clones and compares the project. Cheap at the expected size, but it is work a command-with-inverse
  design wouldn't do. The `Arc::make_mut` route is the fix if it ever matters.
- Large edits create large journal entries (whole clips before and after, not just the changed field).
- The opening logic (section 5) is the most delicate code in the core and needs thorough tests, including
  simulated crashes (journal cut off mid-line, project file older than the journal, hand-edited file).
- Undo history is lost (archived) on schema upgrades until the upgrade path in section 7 is built.
- "Always saved" means an experiment can't be thrown away by "close without saving". Undo, backups, or
  duplicating the project folder first take that role.

## Resolved (2026-12-01)

- **MVP scope:** project folder and autosave are in the MVP. Undo works within a session. The persistent journal
  and crash recovery from it come in phase 2 (section 8). *(Owner.)*
- **History length:** 1000 steps. *(Orchestrator default, owner can override.)*
- **Format upgrades:** archiving the old undo history is acceptable. *(Orchestrator default, owner can override.)*
- **No Save button:** confirmed. "Duplicate project" comes in phase 2. *(Orchestrator default, owner can
  override.)*

## Fact checks (2026-12-01)

- `im` 15.1.0 has had no release since 2022-04. Its maintained fork `imbl` (7.0.2, 2026-09, MPL-2.0, which is
  GPL-compatible) describes `im` as unmaintained. `rpds` 1.2.1 (2026-05, MIT) is the other maintained option. This
  design doesn't need either. They are noted as fallbacks only:
  [im](https://crates.io/crates/im), [imbl](https://crates.io/crates/imbl), [imbl docs](https://docs.rs/imbl/),
  [rpds](https://crates.io/crates/rpds)
- blake3 1.8.9 for the save hashes: [crates.io](https://crates.io/crates/blake3)
