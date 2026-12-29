# ADR 0004: Project folder and file format

**Status:** Accepted · **Date:** 2026-12-01 · **Related:** [0005 timeline data model](0005-timeline-data-model.md),
[0006 undo and autosave](0006-undo-and-autosave.md)

## In one paragraph

A project is a **normal folder** that you can copy, zip or rename. Inside sits one **project file,
`project.ctso.json`**, written as pretty-printed JSON with the `serde_json` library. Imported media goes into
`media/`, either **copied** or **hard-linked** (no extra disk space). The user picks per import in a small bar
inside the media panel, and it is never changed after that. Everything the app can rebuild by itself (`proxies/`, `cache/`) has its own
folder and can be deleted at any time. The file starts with a **format version number**. When an older file is
opened, small **migration functions** upgrade it step by step. Saving never overwrites the file in place: the app
writes a temporary file, forces it to disk, then **renames it over the old one**, so a crash leaves either the old
version or the new one, never half a file. Media is referenced by a **path relative to the project folder** plus a
cheap **fingerprint** (file size and a hash of the first and last MiB). If a file is missing, the project still
opens. The affected clips show a "missing media" placeholder until the file is relinked.

## Context

What the owner asked for (`docs/QUESTION_CATALOG.md`, section 7 and the backlog):

- A **self-contained project folder**: the project file plus copies of all imported media.
- **Automatic proxies** generated in the background. They need a place in the folder.
- **Zip import** (backlog) extracts into the project folder.
- **Autosave every few seconds** and **persistent undo** (the details are in ADR 0006, but they need space in the
  folder).
- A project file that is **human-readable text, diffable in git and repairable by hand**.

Two facts about the machine matter here. The home partition is **ext4**, which has no cheap file cloning
("reflinks"), so copying a 4 GB phone video really costs 4 GB of disk and some seconds of I/O. And the laptop is
slow, so nothing in this ADR may block the UI thread.

Some terms used below:

- **serde** is the standard Rust library for turning Rust structs into text formats and back ("serializing" and
  "deserializing"). You put `#[derive(Serialize, Deserialize)]` on a struct and serde writes the conversion code
  for you. `serde_json`, `ron` and `toml` are format plug-ins for serde.
- A **schema** is the shape of the file: which fields exist and what they mean. A **schema version** is a number
  we bump every time that shape changes.
- A **migration** is a function that upgrades a file from schema version N to N+1.
- **fsync** (`File::sync_all()` in Rust) tells the operating system to really write a file's data to the disk
  instead of keeping it in memory for a while. Without it, a power cut can lose data the program thought it had
  written.
- **Atomic** means "all or nothing": other programs, and the app itself after a crash, see either the old file or
  the new file, never a mix.

## Options considered

### A. File format: JSON vs RON vs TOML

| | **JSON** (`serde_json`) | **RON** (`ron`) | **TOML** (`toml`) |
|---|---|---|---|
| What it is | The web's data format | "Rusty Object Notation": looks like Rust struct syntax | Config-file format (`Cargo.toml`) |
| Maturity | 1.0 since 2017, the most-downloaded serde format. 1.0.154 released 2026-10 | Pre-1.0 (0.12.3, released 2026-10). Minor versions have changed the output format before | 1.0 spec, mature crate |
| Readability | Good when pretty-printed. A lot of quotes | Best for Rust people: `Some(3)`, enum variants look like Rust | Very good for flat config, poor for deep nesting: a clip list inside tracks inside sequences becomes `[[sequences.clips]]` headers that are hard to follow |
| Hand-repair | Strict syntax: no comments, no trailing commas. A wrong comma gives a parse error with line and column | Allows comments and trailing commas. Friendlier | Friendly for small files |
| Tools | Everything understands it: `jq`, every editor, GitHub's diff view, Python | Only Rust tools and a few editor plug-ins | Many tools |
| serde edge cases | Supports all serde features we need | The ron docs list known problems with `#[serde(flatten)]`, untagged and internally tagged enums (rooted in serde itself) | No `null`, arrays of tables get awkward |
| Migrations | `serde_json::Value` is a simple, well-documented untyped tree to rewrite old files in | `ron::Value` exists but is less convenient | `toml::Value` exists |

Pros of RON are real: comments, and it reads like the Rust code the owner is learning. But the project file is the
one thing that must still open in five years. JSON's stability, its tooling (`jq '.sequences[0].clips | length'`
works out of the box) and its easy migration story outweigh the nicer syntax. TOML is out because a timeline is
deeply nested data, which is exactly what TOML is bad at.

### B. Folder layout

1. **Single file with media embedded** (like a zip container). Self-contained, but not diffable or hand-repairable,
   and every save would rewrite gigabytes. Rejected.
2. **Project file only, media stays where it was** (Kdenlive's default). Small, but breaks the "self-contained
   folder" requirement: moving or deleting the Downloads folder breaks the project.
3. **Folder with fixed sub-folders, media copied in.** What the owner asked for. Costs disk space (see option E).

### C. How media is referenced

1. **Absolute path** (`/home/.../Downloads/clip.mp4`). Breaks as soon as the folder is moved. Rejected.
2. **Relative path only** (`media/clip.mp4`). Survives moving the folder, but cannot tell whether the file at that
   path is still the same file.
3. **Relative path plus full content hash** (hash of every byte). Can recognise a file anywhere, but hashing a
   10 GB time-lapse source reads all 10 GB (tens of seconds on this laptop) at import and again whenever we want to
   check it.
4. **Relative path plus quick fingerprint**: file size plus a BLAKE3 hash of the first and last 1 MiB. Takes
   milliseconds even for huge files. It can in theory be fooled by two files with the same size, start and end,
   which does not happen with real videos.

### D. Saving safely

1. **Overwrite in place** (`File::create` and write). A crash in the middle leaves a truncated, unreadable project.
   Rejected.
2. **Write a temp file, fsync, rename over the original, fsync the folder.** The standard pattern; on Linux
   `rename()` within one filesystem is atomic. About 20 lines of plain `std` code.
3. **Same as 2, using a crate** such as `atomic-write-file` (0.3.1, BSD-3-Clause, GPL-compatible) or `tempfile`'s
   `persist()`. Saves writing the 20 lines, adds a dependency.

### E. How media gets into `media/`

1. **Always copy.** Simple and fully independent of the original. Doubles disk use on ext4.
2. **Always hard-link.** A *hard link* is a second name for the same file data: instant, no extra space, and
   deleting the original doesn't affect the project. It only works when the original is on the same filesystem.
   The catch: a program that edits the original *in place* also changes the project's copy. Phone videos and
   downloads are practically never edited in place.
3. **Ask per import** (chosen by the owner): the user picks copy or link each time, with a "remember for this
   project" option.

## Decision

### 1. Folder layout

```
cat-meme/                       <- the project folder; any name the user likes
├── project.ctso.json           <- THE project: the only file that must never be lost
├── project.lock                <- exists while the project is open (see below)
├── media/                      <- copied or hard-linked originals, never modified after import
│   ├── PXL_20261130_101500.mp4
│   ├── PXL_20261130_101500 (2).mp4    (name clash -> " (2)" suffix)
│   └── timelapse-balcony/      <- a photo sequence keeps its own sub-folder
│       ├── IMG_0001.jpg …
├── history/                    <- persistent undo (format in ADR 0006; created from phase 2 on)
│   ├── undo.jsonl              <- the undo journal
│   └── archive/                <- old journals set aside after a format upgrade or damage
├── backups/                    <- rotating copies of the project file (ADR 0006)
├── proxies/                    <- generated, safe to delete, rebuilt automatically
│   └── 8c1f2a9e04b7d3a1/       <- one folder per media item (the media id, ADR 0005)
│       ├── 540p.mp4            (H.264 proxy, format decided in ADR 0002)
│       └── 540p.json           <- which source fingerprint and settings it was made from
└── cache/                      <- generated, safe to delete
    ├── index/<media-id>.idx    <- per-frame timestamp index (ADR 0002)
    ├── thumbs/<media-id>/…
    ├── waveforms/<media-id>.peaks
    └── session.json            <- view state of this project (see below); never undoable
```

Rules that go with it:

- **What matters and what doesn't.** `project.ctso.json` and `media/` are the project. `history/` and `backups/`
  are valuable but not essential. `proxies/` and `cache/` are disposable. The app must work if they are deleted.
- **Generated files appear atomically too.** Proxies, frame indexes, thumbnails and waveforms are written under a temporary name
  (`*.tmp`) and renamed when finished, so a half-written proxy is never used. A sidecar `*.json` records the
  source fingerprint and generator settings, so a stale proxy (source replaced, settings changed) is detected and
  rebuilt.
- **Media file names** keep the original name (cleaned of `/` and control characters) so the folder stays readable
  in a file manager. Clashes get a ` (2)`, ` (3)`, … suffix. Photo sequences and (later) zip imports go into a
  sub-folder named after the source folder or zip.
- **`cache/session.json` holds view state only**: the playhead position, timeline zoom and scroll, the
  preview's proxy-vs-original toggle, the remembered import choice for this project, and the last "fit under X
  MB" value used for export. It is written on change (debounced about 1 s) and when the project closes. It is
  never part of undo and is safe to delete: the project then simply opens at the start with default zoom, the
  import bar asks again, and the size field is empty.
- **Importing the same file twice** (same fingerprint) reuses the existing copy instead of copying again.
- **Copy or link, asked per import.** Files are imported from the app's own file browser in the left media panel,
  or dropped in from the file manager. There is **no system file chooser** (owner decision). Each import shows a
  small **inline bar at the top of the media panel**, never a dialog window:

  ```
  ┌ Add 2 files to the project ───────────────────────────────┐
  │ [Copy into project]  [Link (no extra space)]  ☐ remember │
  └───────────────────────────────────────────────────────────┘
  ```

  - **Link** makes a hard link (`std::fs::hard_link`). It is only offered when the source is on the same
    filesystem as the project; otherwise the button is greyed out with the reason "on another drive". Its tooltip
    explains the one risk (a program editing the original in place would change the project's file too).
  - **Remember for this project** stores the choice in `cache/session.json`, and the bar no longer appears. If the
    cache is wiped, the bar simply asks again. A setting in the right panel (shown when nothing is selected) can
    change or reset the remembered choice.
  - **The bar does not block anything.** The import itself happens right away: the file is probed, the media item
    appears, and it can be dragged onto the timeline straight from the browser. Its `path` is already the final
    `media/<name>`. Until the user answers, and while a copy is running, the app reads the original file (its
    `imported_from` path). ADR 0006 explains why none of this needs extra undo entries.
  - **Copying** is a background job with progress shown on the media item. **Linking** is instant.
  - If the app is closed before the user answers, the next open finds `media/<name>` missing but the original
    still at `imported_from` with a matching fingerprint. The bar then appears again for those files instead of a
    "missing" badge.
- **New projects** are created as a folder right away, because with autosave there is no "Save as" moment. The
  default location is **`~/Videos/CutThisShitOut/<name>/`** (the XDG videos folder if it is set differently), with
  `<name>` defaulting to `Untitled 2026-12-01 10-15`. The project name inside the file can be changed at any time.
  Renaming the folder from inside the app comes later.
- **No `.gitignore`** is written into project folders. Using git with projects is up to the owner.
- **Lock file.** On open, the app creates `project.lock` and takes an operating-system lock on it with
  `File::try_lock()` (in Rust's standard library since 1.89; the owner has 1.92). If a second app window tries to
  open the same project, the lock fails and it shows "already open". The OS releases the lock automatically if the
  app crashes, so there are no stale locks to clean up by hand.
- **Exports always go to `~/Videos`** (the XDG videos folder), never into the project folder, and there is no
  folder picker (owner decision). The file name is the project name plus the preset (`cat meme - Meme GIF.gif`).
  An existing file is never overwritten: a ` (2)`, ` (3)`, … suffix is added, as in ADR 0002, which also describes
  how the export writes a temporary file and renames it on success.
- **Where XDG folders are looked up.** Only the app crate (`cts-app`) asks the system where "Videos" is, with
  `glib::user_special_dir`, falling back to `~/Videos`. It hands the resulting paths to `cts-core` and
  `cts-engine` as plain `PathBuf`s, so those two crates need no glib or `dirs` dependency and stay testable with
  temporary folders.

### 2. File format: JSON with serde

`project.ctso.json` is JSON written by `serde_json::to_writer_pretty` (two-space indent) plus a trailing newline.
The double extension lets editors and GitHub recognise it as JSON, while `*.ctso.json` is specific enough to
register as a file type for double-click later.

To make git diffs small and meaningful, the output is **deterministic**: the same project always produces the
same bytes.

- Struct fields are written in the order they are declared in Rust.
- Collections are written in a fixed order: media sorted by path, clips sorted by track then start time then id
  (ADR 0005 explains why clips are stored in a map in memory but written as a sorted list).
- Fields that still have their default value are **left out** (`#[serde(default, skip_serializing_if = …)]`).
  A clip at normal speed has no `speed` line at all. This keeps the file short and means new features don't add
  noise to old projects.
- **Times are strings** holding exact fractions of a second: `"2.5"`, `"10"`, `"1001/30000"`. ADR 0005 explains
  the time type. Strings are used because JSON numbers are read as floating point by most tools, which would
  silently round them.
- Spatial values (position, scale, crop, volume) are ordinary JSON numbers (`f32`/`f64`). `serde_json` prints the
  shortest text that reads back as the exact same number, so they also round-trip without drift.
- Structs use `#[serde(deny_unknown_fields)]`, so a typo in a hand edit (`"fadein"` instead of `"fade_in"`) is an
  error with a line number instead of being silently ignored. (This attribute does not combine with
  `#[serde(flatten)]`, so we don't use `flatten` anywhere.)

A shortened example (one phone video, its linked audio, cut in two with a gap in between):

```json
{
  "format": "cutthisshitout-project",
  "version": 1,
  "saved_by": "cutthisshitout 0.1.0",
  "name": "cat meme",
  "media": [
    {
      "id": "8c1f2a9e04b7d3a1",
      "name": "PXL_20261130_101500.mp4",
      "path": "media/PXL_20261130_101500.mp4",
      "imported_from": "/home/<user>/Downloads/PXL_20261130_101500.mp4",
      "fingerprint": { "size": 48213377, "quick_hash": "5e0c41d2a7b39f186e2d04c7a95b13f8e06d2c4a7f91b35e8d0c6a2f4b97e13d" },
      "kind": "video",
      "probe": {
        "duration": "14.957",
        "video": { "width": 1080, "height": 1920, "rotation": 0, "time_base": "1/90000", "nominal_rate": "30", "variable_rate": true },
        "audio": [ { "sample_rate": 48000, "channels": 2 } ]
      }
    }
  ],
  "sequences": [
    {
      "id": "02b7c9d1e4f60a33",
      "name": "Main",
      "settings": { "width": 1080, "height": 1920, "frame_rate": "30", "sample_rate": 48000 },
      "video_tracks": [ { "id": "a1d0c3b2e5f40617" } ],
      "audio_tracks": [ { "id": "b2e1d4c3f6051728" } ],
      "clips": [
        {
          "id": "c3f2e5d4071a2839",
          "track": "a1d0c3b2e5f40617",
          "start": "0",
          "duration": "3",
          "link": "d4a3f6e5182b3940",
          "content": { "type": "visual", "media": "8c1f2a9e04b7d3a1" },
          "timing": { "type": "play", "source_in": "2.5" }
        }
      ]
    }
  ]
}
```

(The second clip and the audio clips are left out of the example. The full set of fields is in ADR 0005.)

*Updated 2026-12-15 (task C3):* the example now has the probe's required `time_base` and a full 64-digit
`quick_hash` (it was shortened to `"5e0c41d2a7…"`), so it loads as written. A completed version with all four
clips is the test fixture `crates/cts-core/tests/fixtures/adr0004-example.ctso.json`.

### 3. Schema version and migrations

- The first two fields are always `"format"` (a fixed marker, so we can tell our file from any other JSON) and
  `"version"` (an integer, starting at 1).
- **Every change to the shape of the file bumps the version**, even purely additive ones (a new optional field).
  The additive case gets a migration that does nothing. Bumping is what stops an *older* app from opening a newer
  file, ignoring the new field and then dropping it on the next save.
- Loading goes in three steps:
  1. Parse the text into an untyped `serde_json::Value` tree.
  2. Read `version`. If it is **newer** than the app understands: refuse with a clear message ("made with a newer
     CutThisShitOut, format version 4; this app reads up to 3"). If it is **older**: first copy the file to
     `backups/project.v<old>.<timestamp>.ctso.json`, then run the migrations `v1→v2`, `v2→v3`, … one after another.
     Each migration is a plain function `fn(&mut serde_json::Value) -> Result<(), MigrationError>`.
  3. Convert the now-current `Value` into the typed Rust structs (`serde_json::from_value`) and run the model's
     validation (ADR 0005).
- The upgraded file is written back on the next autosave. The undo history is handled as described in ADR 0006.
- **Old migrations are never edited.** Each one has a test fixture: a real file of the old version under
  `tests/fixtures/` and the expected result after migration.

### 4. Atomic saving

Saving `project.ctso.json` (and every other file the app rewrites as a whole: compacted undo journal, backups,
proxy sidecars) uses one
small `std`-only helper, written by us so the owner can read all of it:

1. Serialize to bytes in memory. If that fails, nothing on disk has changed.
2. Write the bytes to `project.ctso.json.tmp` in the **same folder** (`rename` is only atomic within one
   filesystem).
3. `sync_all()` the temp file (fsync).
4. `std::fs::rename` the temp file over `project.ctso.json`. This replaces the old file in one step.
5. Open the folder itself and `sync_all()` it, so the rename is also on disk.

A leftover `*.tmp` found when opening is an interrupted save. It is deleted, because the real file is still the
complete previous version.

**Edits from outside while the app is open.** Before each save the app checks that `project.ctso.json` still has
the size, modification time and content hash it wrote last. If not (someone edited it in a text editor), autosave
pauses and the app asks: "The project file was changed outside the app. Reload it, or overwrite it?"

All saving happens on a background thread from a cloned snapshot of the project, never on the UI thread (cadence
and details in ADR 0006).

### 5. Media references and missing media

Each media item stores:

- `path`: relative to the project folder, always with `/`, and it must stay inside the folder. Absolute paths and
  `..` are rejected when loading, so a hand-edited file cannot make the app read or (via proxies) write outside
  the folder.
- `fingerprint`: `size` in bytes plus `quick_hash` = BLAKE3 over (size, first 1 MiB, last 1 MiB), as hex. Fast
  enough to compute at import and to re-check every time the project opens.
- `imported_from`: the original absolute path. It is read from only while an import is unfinished (copy/link not
  yet chosen, or copy still running), and only if its fingerprint matches. Otherwise it is information that helps
  relinking suggest where to look.
- `probe`: the facts read from the file at import (duration, size, frame rate, rotation, audio streams). Storing
  them means the timeline can be drawn and edited even when the file is missing. They are only replaced through
  an explicit user action (relink or "accept changed file").

When a project opens, every media file is checked:

| State | How it's detected | What the user sees | What is allowed |
|---|---|---|---|
| OK | file exists, fingerprint matches | normal | everything |
| Missing | file does not exist | media item and its clips get a red "missing" badge; the preview shows a placeholder frame with the file name | editing still works (move, cut, delete). Export is **blocked** with a list of missing files, because a silent black hole in an exported meme is worse than an error |
| Changed | file exists but fingerprint differs | yellow "changed" badge | "Use anyway" (re-probes, one undoable step) or "Relink…" |

**Relink**: the user picks a file, or a folder to search, in the in-app file browser (left panel). Files with a
matching fingerprint are accepted directly.
A different fingerprint is allowed after a warning, if the new file is long enough for every clip that uses it.
Relinking copies or links the file into `media/` (same inline bar as importing) if it isn't there yet, and is a
normal undoable edit. The app never
deletes or shortens clips because their media is missing.

## Consequences

**Good**

- The folder is the project: copy it to a USB stick, zip it, put the project file in git. Nothing points outside.
- A crash during save cannot corrupt the project file. The worst case is losing the last few seconds. From phase 2
  on, ADR 0006 recovers even those from the undo journal.
- The file can be read, diffed and repaired with any text editor, and checked with `jq`.
- Proxies and caches can be wiped to free disk space without any risk.
- Missing media never stops a project from opening.

**Bad / costs**

- **Copying doubles disk usage**, because ext4 can't share data between the copy and the original. A one-hour
  phone recording is easily 5 to 10 GB. Choosing "Link" avoids this, at the small risk described in option E.
- Copying big files takes time and disk bandwidth on the laptop. It runs in the background, and the app reads the
  original meanwhile.
- One more small thing to answer on every import, until "remember" is ticked.
- JSON has no comments and is unforgiving about commas when editing by hand. The strict parser at least points to
  the exact line.
- Every format change needs a version bump and a migration with a test fixture. That is deliberate friction.
- The quick fingerprint cannot prove two files are identical byte for byte. That is acceptable for spotting
  missing or swapped files, which is all it is used for.

**Follow-up work**

- The core crate (ADR 0005) owns the file format, migrations, atomic save and media checks. This part of it
  needs only `serde`, `serde_json`, `blake3` and `std`, with no UI or media-backend code. The probe data is produced
  by the media backend and handed to the core as a plain struct.
- Proxy format and resolution are decided in ADR 0002. This ADR only fixes where proxies live and how staleness
  is detected. Whether the MVP builds proxies at all is decided in `docs/design/mvp-plan.md` (proposal: not until
  the spikes show a need).
- **MVP scope** (`docs/design/mvp-plan.md`): the MVP already creates project folders, imports with copy/link,
  saves atomically, keeps backups and checks media on open (missing media gets a badge and blocks export).
  Relinking and `history/` (the persistent undo journal) come in phase 2.

## Resolved (2026-12-01)

- **Copy or hard-link:** **ask per import**, in an inline bar inside the media panel (never a dialog), with
  "remember for this project". Link is only offered on the same filesystem. *(Owner.)*
- **File picking:** no system file chooser. An in-app file browser in the left media panel (places: Home, Videos,
  Pictures, Downloads, plus the project's media) is used for importing and relinking. Dropping files in from the
  file manager still works. *(Owner.)*
- **Default project location:** `~/Videos/CutThisShitOut/<name>/`. *(Orchestrator default, owner can override.)*
- **Exports:** always to `~/Videos`, no folder picker. *(Owner.)*
- **`.gitignore` in project folders:** none. *(Orchestrator default, owner can override.)*

## Fact checks (2026-12-01)

- serde_json 1.0.154, released 2026-10-11, MIT OR Apache-2.0: [crates.io](https://crates.io/crates/serde_json)
- ron 0.12.3, released 2026-10-28, still pre-1.0; known limits with flatten/untagged/tagged enums:
  [crates.io](https://crates.io/crates/ron), [docs.rs](https://docs.rs/crate/ron/0.12.3)
- blake3 1.8.9, CC0-1.0 OR Apache-2.0: [crates.io](https://crates.io/crates/blake3)
- atomic-write-file 0.3.1 (2026-08), BSD-3-Clause: [crates.io](https://crates.io/crates/atomic-write-file)
- `File::lock` / `File::try_lock` stable since Rust 1.89.0:
  [std source](https://doc.rust-lang.org/stable/src/std/fs.rs.html),
  [Arti tracking issue](https://gitlab.torproject.org/tpo/core/arti/-/issues/2183)
- Owner's filesystem: `/home` is ext4 (no reflink copy), checked with `findmnt`.
