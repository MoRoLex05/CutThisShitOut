# MVP plan: the single-track cutter

**Status:** Proposed · **Date:** 2026-12-01 · **Based on:** ADRs [0001](../adr/0001-ui-toolkit.md) (GTK 4),
[0002](../adr/0002-media-backend.md) (FFmpeg), [0003](../adr/0003-preview-and-playback.md) (preview and playback),
[0004](../adr/0004-project-folder-and-file-format.md) (project folder), [0005](../adr/0005-timeline-data-model.md)
(data model), [0006](../adr/0006-undo-and-autosave.md) (undo and autosave), and the owner's answers of 2026-12-01.

This plan replaces the earlier `core-crate-breakdown.md`. Its core tasks are merged in below, and its
persistent-journal task is now phase 2 item P1. The old file was deleted, so there is only one set of task ids.

## How to read this plan

- The work is split into **waves**. Tasks in the same wave run **in parallel** (one message, several agents), but a
  task can also depend on another task **in the same wave**. Each task starts as soon as everything in its
  "Depends on" line is done, so a wave doesn't have to wait for the whole previous wave. Examples: M2 waits for M1
  in Wave 2, E1 for C6 in Wave 3, X1 for E2 in Wave 4.
- Each task has an **id**, a **suggested agent** with model, tier and score (scope + ambiguity + risk + domain,
  0–8, per `CLAUDE.md`), the **files**, the **contract** (what other code may rely on) and **done when**
  (acceptance criteria).
- **Routing** follows `CLAUDE.md`. Decoding, seeking, frame timing, A/V sync, rendering and export go to
  `media-engineer`. Tasks that are tier 3 by score (or borderline) but are neither architecture nor media work
  go to **`implementer` (Opus override)**.
- **Borderline scores** (exactly 2 or 5, per `CLAUDE.md`) show the four sub-scores. Such a task moves up a tier
  when its **risk is 2** (data loss, corrupt output, architecture) or it is media work; otherwise it stays, and
  the card says why in one line.
- After each wave, **"Owner can try"** names something you can run yourself. Every command it mentions is created
  by a task in that wave or earlier.
- Words used: a **crate** is one Rust library or program inside our workspace. A **spike** is a small throwaway
  experiment that answers a risky question before real code depends on it. **Headless** means without opening a
  window. A **gesture** is one mouse drag, from press to release.

## What the MVP is

A **single-track cutter**: open a clip, play and scrub, mark and remove parts, export.

| In the MVP | Notes |
|---|---|
| New project / open project | A start view inside the main window (no extra window). The folder goes to `~/Videos/CutThisShitOut/<name>/` |
| Import through the **in-app file browser** in the left media panel | Places: Home, Videos, Pictures, Downloads, Project media. A list with file-type icons. No system file chooser. Drag from the browser onto the timeline. Dropping from the external file manager also works |
| Inline **Copy / Link** bar per import | "Copy into project / Link (no extra space)" + "remember for this project" (ADR 0004) |
| Play, pause, scrub, step frame by frame | Audio plays in sync. Scrubbing is silent (ADR 0003) |
| Split, delete (the gap stays), delete gap, close all gaps on track | Dropping onto existing clips overwrites them, including their linked audio (ADR 0005) |
| **Move clips by dragging**, **trim clip edges** by dragging | Overwrite where a moved clip lands; trims are limited by the source length and stop at the neighbouring clip. Snaps to the frame grid always, and to clip edges and the playhead unless the toolbar's "Snap to clip edges" toggle is off (on by default; it only affects where a dragged clip lands and never closes gaps, ADR 0005) |
| **Detach audio**, delete just the audio, mute | Cheap: one core command, one toolbar button, and the engine honours mute. Detached audio can be moved and trimmed like any clip |
| Undo / redo within the session | Ctrl+Z / Ctrl+Shift+Z, 1000 steps; one drag = one undo step (ADR 0006) |
| Project folder, autosave, backups | No Save button (ADR 0006, section 8). Edits made outside the app are detected and offered as "Reload or keep mine?" in an inline bar |
| Export **MP4 (H.264 + AAC)** and **GIF**, always to `~/Videos` | Presets, background job with progress and a simple queue, editing continues meanwhile |
| **"Fit under X MB"** for MP4 and GIF | **Guaranteed**: re-encode until the file is under the limit. If even the lowest settings don't fit, the export fails with a clear message and **no file is delivered** (ADR 0002) |
| Sequence settings | Taken from the first video. Editable in the right panel when nothing is selected |

**Not in the MVP** (phase 2 unless noted): persistent undo journal and crash recovery from it, proxies (see below),
thumbnails and waveforms on the timeline, a browser grid view with thumbnails, relinking missing media (the MVP
shows a "missing" badge and blocks export), more tracks and moving clips between tracks, speed tools,
crop/rotate/aspect and the 9:16 preset, fades and transitions, text, stickers, animated WebP/APNG export, the
Ctrl+K command palette, "Duplicate project", HDR/10-bit (backlog).

### Proxies: deferred

The owner's phone records mostly **1080p, 8-bit SDR** (H.264/HEVC), which the GPU decodes. ADR 0002 measured on
this laptop: VAAPI decodes 1080p HEVC at about **480 frames/s**, or about **200 frames/s** including the copy to
RAM, at roughly 1.6 CPU-seconds per 300 frames. Playing 30 fps therefore costs about 15 % of one core for
decoding, and GIFs and images are cheap anyway. **Proxies are deferred to phase 2** (P2), and `proxies/` stays
reserved in the folder layout.

**Escape hatch:** spike S2 plays the owner's *real* clips. If one of them needs more than about 60 % of the CPU
at preview size, or can't hold 24 fps, P2 moves into Wave 5. The engine is designed for "best available version"
(ADR 0003), so adding proxies later changes nothing else.

**S2 result:** not triggered. The owner's phone clips (H.264, not HEVC) play at 29.9 fps with about 25–28 % of one
core. Proxies stay in P2 ([`spike-results.md`](spike-results.md)).

## Before anything builds: prerequisites (owner)

- **O1. Install clang:** `sudo pacman -S clang`. `ffmpeg-sys-next` generates its FFmpeg bindings at build time
  with bindgen, which needs libclang. It is needed from the spikes and **M1** on (the first task that adds
  `ffmpeg-next`). The scaffold S1 and all of Wave 1 build without it.
- **O2. Sample clips:** put 3–5 typical files in `~/Videos/cts-samples/` (outside the repo, never committed),
  **including a GIF and a WebP**, for example a portrait phone video, a long phone video, a GIF and a WebP.
  Spikes S2–S4 run on these.

## Wave overview

| Wave | Theme | Tasks |
|---|---|---|
| 0 | Setup and spikes | S1 scaffold · S2 decode-and-show spike · S3 audio clock spike · S4 proxy spike |
| 1 | Foundations | C1 time · C2 ids + atomic write · A1 app shell, theme, paths, inline bar |
| 2 | Model, reading media, file browser | C3 model types · M1 probe + frame index · M2 video decoder (after M1) · M3 audio decoder (after M1) · A2 file browser |
| 3 | Core behaviour, background jobs | C4 validation and gaps · C5 source mapping and render queries · C6 project folder and file I/O · C7 session undo · E1 job runner (after C6) · Q1 fixtures |
| 4 | Commands, saving, playback, export pipeline, timeline drawing | C8 commands (+ Q2 tests) · C10 move, trim, snapping (after C8) · C9 autosave · E2 playback engine · E3 audio engine · X1 export renderer (after E2) · A3 timeline widget |
| 5 | Wiring the app, finishing export | A4 app state · X2 MP4 audio + GIF + presets · X3 export queue · X4 fit under X MB (after X2 and X3) |
| 6 | MVP features in the UI | A5 start view and lifecycle · A6 import flow · A7a preview widget · A7b frame clock and A/V sync (after A7a) · A8 editing actions · A9 right panel · A10 timeline dragging |
| 7 | Integration and checkpoint | Q3 end-to-end tests · Q4 performance pass · R1 review and update note |

Suggested owner checkpoints (one branch each, per `CLAUDE.md`): after Wave 0 (spike results, proxy decision),
after Wave 3 (the core works headless), after Wave 5 (headless export works), after Wave 7 (MVP done).

---

## Wave 0: setup and spikes

S2–S4 are standalone packages under `spikes/`, listed in the workspace's `exclude`, so they don't wait for S1.
They do need clang (O1). Their findings go into `docs/design/spike-results.md`.

### S1. Workspace scaffold
- **Agent:** `file-ops` (Haiku, tier 1, score 1). **Depends on:** nothing.
- **Files:** `Cargo.toml` (virtual workspace, `resolver = "3"`, `members = ["crates/*"]`, `exclude = ["spikes"]`),
  `crates/cts-core/`, `crates/cts-media/`, `crates/cts-engine/`, `crates/cts-app/` (each with `Cargo.toml` and an
  empty `src/lib.rs`, or `src/main.rs` for `cts-app`).
- **Contract:** edition 2024, licence `GPL-3.0-or-later`, `#![forbid(unsafe_code)]` in `cts-core` and `cts-app`.
  **The scaffold must build without clang**, so it contains only what compiles without `ffmpeg-sys-next`:
  - `cts-core` with its real dependencies: serde (derive), serde_json, num-rational, blake3, rand, thiserror
  - `cts-media`, `cts-engine`, `cts-app` as **empty stubs** with only their path dependencies on each other
    (`cts-media` → `cts-core`; `cts-engine` → `cts-core`, `cts-media`; `cts-app` → all three). `cts-app`'s
    `main` prints the version.

  The heavy dependencies are added by the task that first needs them: `ffmpeg-next` 9.1 by **M1**, `gtk4` 0.11
  (with the crate feature for GTK 4.20 APIs) by **A1**, `async-channel` 2.5 by **E1**, `cpal` 0.18 and `rtrb` 0.4
  by **E3**. Neither `cts-core` nor `cts-engine` ever gets glib or `dirs`: system folders are looked up only in
  `cts-app`.
- **Done when:** `cargo build -p cts-core` and `cargo test -p cts-core` pass; `cargo check --workspace` passes on
  a machine **without** clang; `cargo run -p cts-app` prints the version; `cargo tree -p cts-core` contains no gtk,
  glib, ffmpeg or cpal.

### S2. Spike: decode and show (+ do we need proxies?)
- **Agent:** `media-engineer` (Opus, tier 3, score 7). **Depends on:** O1, O2.
- **Files:** `spikes/decode-show/`, a section in `docs/design/spike-results.md`.
- **Contract:** ADR 0003 spike 1: `ffmpeg-next` + VAAPI decode → NV12 `gdk::MemoryTexture` → `gtk::Picture`.
  In addition, measure on **each of the owner's sample clips**: decode fps, CPU % while playing at preview size
  (about 960 px wide), dropped frames.
- **Done when:** a portrait HEVC VFR clip plays upright with correct colours; 20 random seeks return exactly the
  frames `ffprobe -show_frames` lists; the results table ends with a clear **"proxies needed in the MVP: yes/no"**
  with numbers (escape hatch above).

### S3. Spike: audio clock
- **Agent:** `media-engineer` (Opus, tier 3, score 7). **Depends on:** O1.
- **Files:** `spikes/av-sync/`, a section in `spike-results.md`.
- **Contract:** ADR 0003 spike 2: cpal output, audio-master clock, frame-clock presentation rule.
- **Done when:** a generated flash+beep clip stays within ±40 ms for 60 s; pause and seek don't glitch.

### S4. Spike: proxy
- **Agent:** `media-engineer` (Opus, tier 3, score 6). **Depends on:** O1, O2.
- **Files:** `spikes/proxy/` (a script plus notes), a section in `spike-results.md`.
- **Contract:** ADR 0003 spike 3, **reduced to 8-bit** sources (HDR/10-bit is in the backlog).
- **Done when:** proxy frame count and timestamps equal the source's (`-fps_mode passthrough`), the portrait
  proxy is upright, and generation time per minute of footage is recorded.

**Owner can try:** `cargo run --manifest-path spikes/decode-show/Cargo.toml -- ~/Videos/cts-samples/<clip>` plays
your phone clip in a window. Read `docs/design/spike-results.md` for the measurements and the proxy verdict.

---

## Wave 1: foundations

Starts when S1 is done. It doesn't wait for the spikes.

### C1. Time and rationals
- **Agent:** `media-engineer` (Opus, tier 3; score 4, but frame timing and rounding are media-engineer territory
  per `CLAUDE.md`). **Depends on:** S1.
- **Files:** `crates/cts-core/src/time.rs`, the workspace `Cargo.toml` (one profile entry, see below).
- **Contract:** `Time(i64)` with `TICKS_PER_SECOND = 254_016_000_000`; `FrameRate(Rational)` (`num_rational::Ratio<i64>`,
  always > 0); `TimeRange { start, end }` (half-open); `Time::from_frame(i64, FrameRate)`,
  `Time::frame_floor(FrameRate) -> i64`, `Time::snap_to_frame(FrameRate)` (nearest),
  `Time::mul_rational_floor(Rational)` (i128 inside), `Time::from_samples(u64, u32)` / `to_samples`. Serde as a
  string: a decimal when exact, otherwise `n/d`. Both forms are parsed, and inexact values are rounded to the
  nearest tick with a returned warning. The rounding rules are exactly ADR 0005's table.
  - **i128 for products.** With 254 billion ticks per second, a product of ticks with nanoseconds, sample
    counts, frame numbers or a rational's numerator overflows i64 quickly (nanoseconds × ticks per second
    already overflows at about 45 ms). Every such product is computed in **i128**, and only the final result is
    narrowed to i64 (checked). This was a real bug in spike S3: release builds wrapped silently and the decoder
    computed a negative time.
  - **Overflow checks in release builds too.** C1 adds to the workspace `Cargo.toml`:
    `[profile.release.package.cts-core]` with `overflow-checks = true`. The public API still returns an error at
    the i64 limit (checked maths); the profile entry is the safety net that turns any forgotten unchecked
    operation into a panic instead of a silently wrong number.
- **Done when:** tests prove exactness for every frame rate, sample rate and timescale listed in ADR 0005;
  frame→time→frame round-trips for frames 0..1,000,000 at 30000/1001; `"2.5"`, `"10"`, `"1001/30000"`, `"-1/3"`
  parse and format back identically; overflow at the i64 limit is an error, not a panic; a test with values
  near the i64 limit (for example a 3-hour time times 48,000 samples) gives the exact result; the workspace
  `Cargo.toml` contains the `[profile.release.package.cts-core]` entry.

### C2. Ids and the atomic write helper
- **Agent:** `implementer` (Opus override). Score 5 (scope 1, ambiguity 1, **risk 2**, domain 1): borderline
  with risk 2, because `atomic_write` is the data-safety primitive every saved file relies on. **Depends on:**
  S1.
- **Files:** `crates/cts-core/src/id.rs`, `crates/cts-core/src/fs.rs`.
- **Contract:**
  - Ids: newtypes `MediaId, SequenceId, TrackId, ClipId, LinkId, TransitionId` (one small macro), serde as
    16 lowercase hex digits; `trait IdGen { fn next_u64(&mut self) -> u64; }` with `RandomIds` (rand) and
    `SequentialIds` (tests).
  - `cts_core::fs::atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()>`: write to `<name>.tmp` in the same
    folder, `sync_all`, rename over the target, open the folder and `sync_all` it (ADR 0004). This is **the one
    helper** for every file the app rewrites as a whole: project file, backups, frame index, session state.
- **Done when:** id round-trip tests pass; wrong length, upper case and non-hex are rejected; atomic-write tests
  show that a failing write (for example a read-only folder) leaves the old file untouched and no `.tmp` behind.

### A1. App shell, theme, paths and the inline bar
- **Agent:** `ui-builder` (Sonnet, tier 2, score 4). **Depends on:** S1.
- **Files:** `crates/cts-app/src/{main.rs, window.rs, theme.rs, paths.rs}`, `crates/cts-app/resources/style.css`,
  `crates/cts-app/src/panels/{mod.rs, icon_bar.rs, media_panel.rs, toolbar.rs}`,
  `crates/cts-app/src/panels/right/mod.rs` (a stub that A9 fills), `crates/cts-app/src/widgets/inline_bar.rs`.
- **Contract:**
  - A `gtk::Application` with one main window laid out as in the catalog sketch: left icon bar (only "Media"
    active in the MVP; the others are disabled with a "coming later" tooltip), media panel, preview area
    (placeholder), right context panel (`panels/right/`), toolbar (Split, Delete, Detach audio, Undo, Redo,
    a snap toggle, Export), timeline area (placeholder). The snap toggle uses a **snap icon** (not a magnet; the
    owner rejected a "magnetic" timeline), its tooltip reads "Snap to clip edges", and it is **on by default**.
  - Adds the `gtk4` dependency to `cts-app` (S1 left it out).
  - Own dark CSS loaded at a priority above the user's GTK theme; no libadwaita; `theme.rs` holds the colours for
    custom-drawn widgets next to their CSS twins (ADR 0001).
  - `paths.rs`: `videos_dir()` (`glib::user_special_dir(UserDirectory::Videos)`, falling back to `~/Videos`),
    `projects_dir()` (`videos_dir()/CutThisShitOut`), `state_dir()` (`glib::user_state_dir()/cutthisshitout`),
    and the other XDG places the browser shows. **The only place** in the workspace that asks the system for
    folders; everything else receives `PathBuf`s.
  - `InlineBar`: a reusable in-window bar (message, up to three buttons, an optional checkbox, an optional
    progress bar) shown at the top of a panel or above the timeline. Never a window. Later tasks use it for the
    Copy/Link question, "file changed outside the app", "ffmpeg missing" and short notices.
- **Done when:** runs on Hyprland with no GTK warnings in the terminal; the layout matches the sketch and resizes
  sensibly down to 1280×720; an `InlineBar` demo appears with `--ui-demo`; a screenshot is added to the update
  note.

**Owner can try:** `cargo run -p cts-app` opens the dark window with the empty layout (`-- --ui-demo` also shows an
inline bar). `cargo test -p cts-core` runs the time, id and atomic-write tests; `crates/cts-core/src/time.rs` is a
good first file to read.

---

## Wave 2: model, reading media, file browser

M1–M3 also need the spike results (S2, S3), because they turn the spike code into the real crate.

### C3. Model types and serde layout
- **Agent:** `implementer` (Opus override). Score 5 (scope 1, ambiguity 1, **risk 2**, domain 1): borderline
  with risk 2, because these serde attributes *are* the on-disk file format, and a mistake there corrupts saved
  projects. Ask the `architect` if a type from the sketch doesn't work out. **Depends on:** C1, C2.
- **Files:** `crates/cts-core/src/model/{mod.rs, project.rs, media.rs, sequence.rs, clip.rs, look.rs}`.
- **Contract:** the types of ADR 0005 section 4 (including the full `Probe` with time base, rotation, VFR flag,
  pixel format/bit depth, HDR flag), deriving `Clone, Debug, PartialEq, Serialize, Deserialize`. Defaults are
  skipped when writing; `deny_unknown_fields`; no `flatten`; enums tagged with `"type"`; clips kept in a
  `BTreeMap` but written as a list sorted by (track kind, track index, start, id); media written sorted by path;
  top-level `format` and `version` (1).
- **Done when:** a project built in code serializes to identical bytes twice; it reads back equal; the ADR 0004
  example (completed) loads; a typo field fails with the line number.

### M1. Probe, timestamp conversion, frame index
- **Agent:** `media-engineer` (Opus, tier 3, score 7). **Depends on:** O1 (clang), C1, C2 (atomic write), S2.
- **Files:** `crates/cts-media/Cargo.toml` (adds `ffmpeg-next` 9.1), `crates/cts-media/src/{lib.rs, probe.rs,
  time.rs, index.rs}`, `crates/cts-media/examples/probe.rs`.
- **Contract:**
  - `probe(path) -> Result<MediaInfo, MediaError>`: streams, duration, rotation, time base, average frame rate,
    VFR flag, pixel format/bit depth, HDR flag, audio streams. Works for video, GIF, animated WebP, still images.
  - `pts_to_time(pts: i64, time_base: Rational) -> Time`: **the one shared conversion** (ADR 0002/0005).
    Nothing else in the workspace converts timestamps.
  - `FrameIndex::build(path, stream) -> FrameIndex` (packet scan, no decoding), `FrameIndex::frame_at(Time) ->
    Option<usize>` (largest timestamp ≤ t; with duplicate timestamps the last frame in decode order wins,
    ADR 0002), `keyframe_before(Time)`, `save` / `load` for `cache/index/<id>.idx`; `save` uses
    `cts_core::fs::atomic_write`.
- **Port from the spike:** [`spikes/decode-show/RESULTS.md`](../../spikes/decode-show/RESULTS.md),
  "Recommendations" → "M1" (`src/index.rs` packet scan, PTS for lookup and DTS for seeking, i128 `pts_to_ticks`,
  rotation sign and mirror flag, extra `MediaInfo` fields, don't trust probed pixel formats).
- **Done when:** the index of the owner's VFR clip has the same count and timestamps as `ffprobe -show_frames`;
  probing takes under 100 ms; `cargo run -p cts-media --example probe -- <file>` prints a readable summary.

### M2. Video decoder
- **Agent:** `media-engineer` (Opus, tier 3, score 8). **Depends on:** M1 (same wave), S2.
- **Files:** `crates/cts-media/src/{video.rs, vaapi.rs, scale.rs}`, `crates/cts-media/examples/frame.rs`.
- **Contract:** `VideoDecoder::open(path, VideoOptions { hardware: bool, max_size: (u32, u32) })`;
  `seek_to(Time) -> Result<DecodedFrame>` returns exactly the frame showing at that time (via the index: keyframe
  before, then decode forward); `next_frame()`. `DecodedFrame { time: Time, width, height, format: Nv12 | Rgba,
  planes, colour info }` comes out **upright** (rotation applied) and scaled to fit `max_size`. VAAPI for H.264
  and 8-bit HEVC with automatic software fallback; software decoder threads capped at 2; all `unsafe` in
  `vaapi.rs`, with comments.
- **Port from the spike:** [`spikes/decode-show/RESULTS.md`](../../spikes/decode-show/RESULTS.md),
  "Recommendations" → "M2" (seek like `decode_frame_at` and copy only the target frame to RAM, `src/vaapi.rs`,
  reopen for WebP, keep small animations fully decoded, report `was_hw`; GPU scaling with `scale_vaapi` /
  `transpose_vaapi` if time allows, ADR 0003 "CPU budget").
- **Done when:** 20 random seeks per sample clip return the frame `ffprobe` lists for that time;
  `cargo run -p cts-media --example frame -- <file> 12.5 out.png` writes the right frame; the fallback works when
  VAAPI is disabled.

### M3. Audio decoder
- **Agent:** `media-engineer` (Opus, tier 3, score 6). **Depends on:** M1 (same wave: it brings the
  `ffmpeg-next` dependency and the crate layout), C1, S3.
- **Files:** `crates/cts-media/src/audio.rs`.
- **Contract:** `AudioDecoder::open(path, stream_index)`; `seek(Time)`; `read(&mut [f32]) -> usize`: 48 kHz,
  stereo, interleaved f32 (via `swresample`). After `seek(t)`, the first sample returned belongs exactly to `t`
  (decoded samples before `t` are dropped).
- **Done when:** a generated 1 kHz tone read from t = 1.5 s has no click at the start; the total sample count
  equals duration × 48000 (±1).

### A2. In-app file browser
- **Agent:** `ui-builder` (Sonnet, tier 2, score 4). **Depends on:** A1.
- **Files:** `crates/cts-app/src/browser/{mod.rs, places.rs, listing.rs}`.
- **Contract:** inside the media panel: a row of places (Home, Videos, Pictures, Downloads from `paths.rs`, plus
  "Project media" for `media/` once a project is open), a breadcrumb with "up", and a `gtk::ListView` of folders
  and supported files with **file-type icons** (video: mp4 mov mkv webm m4v; images: gif webp png jpg jpeg apng;
  audio: mp3 wav m4a aac flac ogg opus). Hidden files are hidden. Folders are read asynchronously (gio), never
  blocking the UI. Each file row is a **drag source** offering a `gdk::FileList`. Double-click (or Enter) emits
  an "import these files" request. No thumbnails in the MVP (a grid view with thumbnails is phase 2 item P4).
- **Done when:** a folder with 2000 files opens without freezing the window; dragging a file into another GTK
  drop target delivers its path; keyboard navigation works.

**Owner can try:** browse your folders in the media panel. Run `cargo run -p cts-media --example probe --
~/Videos/cts-samples/<clip>` and compare its frame count with `ffprobe`. Run `cargo run -p cts-media --example
frame -- <clip> 12.5 out.png` and open the picture.

---

## Wave 3: core behaviour, background jobs

### C4. Validation and gaps
- **Agent:** `implementer` (Sonnet, tier 2, score 4). **Depends on:** C3.
- **Files:** `crates/cts-core/src/validate.rs`, queries in `crates/cts-core/src/model/sequence.rs`.
- **Contract:** `Project::validate() -> Result<(), Vec<ValidationError>>` implementing rules 1–7 of ADR 0005;
  `Sequence::clips_on(TrackId) -> Vec<&Clip>` (time order), `Sequence::clips_in(TrackId, TimeRange)`,
  `Sequence::clip_at(TrackId, Time)`, `Sequence::gaps(TrackId) -> Vec<TimeRange>`,
  `Sequence::link_group(LinkId) -> Vec<ClipId>`. These are the UI queries ADR 0001 asks for.
- **Done when:** every rule has a test with a project that breaks only that rule; gaps at the start, middle and
  end are found; touching clips leave no gap.

### C5. Source time mapping and render queries
- **Agent:** `media-engineer` (Opus, tier 3, score 6: frame timing). **Depends on:** C3.
- **Files:** `crates/cts-core/src/model/timing.rs`, `crates/cts-core/src/query.rs`.
- **Contract:** `Clip::source_time_at(Time) -> Option<Time>` for `Play` (any speed, reverse, loop, boomerang)
  and `Freeze`: half-open range, floor rounding, reverse starting just before the end of the source span.
  `Sequence::active_at(Time) -> Vec<ActiveItem>` (bottom layer first, skipping disabled tracks, muted audio
  marked as such) and `Sequence::next_boundary_after(Time) -> Option<Time>` (ADR 0003).
- **Done when:** table-driven tests for normal speed, 2×, 1/2×, a 30000/1001 sequence with a 1/3× clip, reverse
  (first output frame shows the last source frame, and vice versa), loop and boomerang wrap-around, freeze; `None`
  exactly outside `[start, start+duration)`. **Split test:** for every output frame, `active_at` gives the same
  source time before and after splitting (a split never changes the picture).

### C6. Project folder and file I/O
- **Agent:** `implementer` (Opus override). Score 5 (scope 1, ambiguity 1, **risk 2**, domain 1): borderline
  with risk 2 (loading, migrating and importing project files can lose data), and neither architecture nor media
  work. **Depends on:** C2, C3.
- **Files:** `crates/cts-core/src/file/{mod.rs, format.rs, migrate.rs, folder.rs, media_check.rs, lock.rs,
  import.rs}`.
- **Contract:**
  - `ProjectFolder::create(parent: &Path, name: &str) / open(path: &Path)`: creates the sub-folders of ADR 0004
    (not `history/` yet), takes the `File::try_lock` lock, deletes stray `*.tmp`. The caller (`cts-app`) passes
    the parent folder: **no XDG lookup in the core**.
  - `load(folder) -> Result<(Project, LoadReport)>`: version check, migration chain (with a backup first),
    validation. `save_bytes(&Project) -> Vec<u8>` is deterministic and ends with a newline. All writes go through
    `cts_core::fs::atomic_write`.
  - `SessionState` (view state only: playhead, zoom and scroll, proxy-vs-original toggle, remembered import
    choice, last "fit under X MB" value), read and written as `cache/session.json`; a missing or broken file gives
    the defaults.
  - `fingerprint(path)`; `check_media(&Project, &ProjectFolder) -> Vec<(MediaId, MediaState)>` with `Ok`,
    `Missing`, `Changed`, and `PendingImport` (not in `media/` yet, but the original at `imported_from`
    matches the fingerprint).
  - Import helpers: `plan_media_name(folder, original) -> RelPath` (` (2)` clash suffixes);
    `same_filesystem(a, b) -> bool` (compare `MetadataExt::dev()`); `hard_link_into(src, dest)`;
    `copy_into(src, dest, progress: impl FnMut(u64), cancel: &AtomicBool)` (temp name, then rename; on cancel
    the temp file is deleted).
  - Relative path safety: no absolute paths, no `..`.
- **Done when:** newer-version files are refused with the ADR 0004 message; a fake v0→v1 migration runs in a
  test and writes a backup first; a second `open` fails with "already open"; a `..` path is rejected;
  save→load→save is byte-identical; a cancelled copy leaves no file behind; linking across filesystems is reported
  as impossible before it's tried; a deleted `session.json` gives defaults.

### C7. Change sets and session undo
- **Agent:** `implementer` (Opus override). Score 5 (scope 1, ambiguity 1, **risk 2**, domain 1): borderline
  with risk 2, because undo is the safety net. A wrong `before` value silently corrupts the project several
  undos later. **Depends on:** C3.
- **Files:** `crates/cts-core/src/history/{mod.rs, changeset.rs, history.rs}`, `crates/cts-core/src/editor.rs`,
  `crates/cts-core/src/edit/mod.rs`.
- **Owns the `Command` enum skeleton** in `edit/mod.rs`: the enum, `apply`, `label`, the `Group` variant and a
  test-only variant (`#[cfg(test)]`) used until C8 lands. C8 and C10 add their variants there.
- **Contract:** `ChangeSet::between(&Project, &Project)`, `apply_before / apply_after`; `History` (entries,
  cursor, 1000-entry limit, merge rule for repeated nudges); `Editor { execute, undo, redo, can_undo, can_redo,
  undo_label, redo_label, snapshot() -> (Arc<Project>, u64) }` with a runtime `revision` (+1 per change).
  `Command::Group { label, commands }` runs several commands on the same copy as one undo entry (ADR 0006).
  `Editor::replace_project(Project, label)` records an outside edit (reload) as one undoable entry
  ("Changed outside CutThisShitOut").
- **Done when:** a property test applies random command sequences, undoes all of them and gets a project equal to
  the start, then redoes all and gets the end state; a failing command leaves project, history and revision
  untouched; a no-op command creates no entry; the limit drops the oldest; a `replace_project` can be undone.

### E1. Job runner
- **Agent:** `implementer` (Sonnet, tier 2). Score 5 (scope 1, ambiguity 1, risk 1, domain 2): borderline, but it
  stays on Sonnet. Risk is 1 because copies write to a temp name and are renamed only when complete, so a runner
  bug can stall a job but can't damage media or the project, and it is thread plumbing, not media work.
  **Depends on:** M1, C4, C6 (same wave).
- **Files:** `crates/cts-engine/Cargo.toml` (adds `async-channel` 2.5), `crates/cts-engine/src/jobs/{mod.rs,
  light.rs, io.rs, heavy.rs}`, `crates/cts-engine/examples/demo_project.rs`.
- **Contract:** the three lanes of ADR 0003, each with its own thread. The **light** lane does probe, frame index,
  fingerprint and the `ffmpeg -version` tool check. The **I/O** lane does copies into `media/`. The **heavy**
  lane does export, and proxies later. The API is `submit(Job) -> JobId` and `cancel(JobId)`; cancel uses an
  `AtomicBool` checked at least every 100 ms. Events are `JobEvent { id, kind: Progress(f32) | Done(JobResult) |
  Failed(String) }` on an `async-channel`. `cts_media::MediaInfo::to_probe() -> cts_core::model::Probe` (built in M1) is the only
  place the two types meet. The example `demo_project <empty folder> <clip>` probes the clip, creates a project
  folder (C6), copies the clip into `media/`, and **builds the sequence directly from the C3 types**: the clip as
  three video pieces plus linked audio, with a gap between the second and third. It runs `validate()` and saves.
  It does **not** use the editing commands (those come in Wave 4).
- **Done when:** three imports plus a dummy heavy job run at once and all report progress; a cancel takes effect
  within 200 ms; probing a missing or corrupt file gives `Failed`, never a panic; the tool check reports a missing
  `ffmpeg` (test with an empty `PATH`).

### Q1. Fixtures and round-trip tests
- **Agent:** `test-engineer` (Sonnet, tier 2, score 3). **Depends on:** C3; it keeps growing.
- **Files:** `crates/cts-core/tests/fixtures/*.ctso.json`, `crates/cts-core/tests/*.rs`,
  `crates/cts-media/tests/gen_fixtures.rs` (or a script) that **generates** small CFR and VFR test clips (and a
  flash+beep sync clip) with the `ffmpeg` CLI into `target/` at test time. No media files are committed.
- **Contract:** one project fixture per schema version from now on (kept forever, never edited), plus edge cases
  (NTSC rates, VFR probe data, missing media, an off-grid hand edit).
- **Done when:** every fixture loads; current-version fixtures re-save byte-identical; `cargo test -p cts-core`
  runs in under 10 s on the laptop.

**Owner can try:** `cargo run -p cts-engine --example demo_project -- <empty folder> ~/Videos/cts-samples/<clip>`
creates a real project folder. Open its `project.ctso.json` in an editor: it should read like the example in ADR
0004, with your clip in three pieces and a gap. (The pieces are built directly from the data types, not by
editing, so this checks the file format and validation on real media.)

---

## Wave 4: commands, saving, playback, export pipeline, timeline drawing

### C8. MVP editing commands
- **Agent:** `implementer` (Sonnet, tier 2). Score 4 (scope 1, ambiguity 1, risk 1, domain 1), so not
  borderline. Risk is 1, not 2: every command runs on a copy, must pass `validate()`, and is undone exactly by
  C7's change sets. A bug here gives a visible, undoable wrong edit, not lost data. The tests come from Q2 in
  parallel. **Depends on:** C4, C5, C7.
- **Files:** `crates/cts-core/src/edit/mod.rs` (adds variants to C7's enum), `crates/cts-core/src/edit/{media.rs,
  place.rs, split.rs, delete.rs, gaps.rs, link.rs, settings.rs}`.
- **Contract:** `Command` variants:
  - `AddMedia { media }`
  - `AddToTimeline { media, at }`: creates video + linked audio, **overwrites** whatever it covers (including
    linked partners), and sets the sequence settings from the first video
  - `Split { clip, at }`
  - `Delete { clips }`
  - `CloseGap { track, at }` (UI label "Delete gap"): closes as much as fits and returns a notice
  - `CloseAllGaps { track }`
  - `DetachAudio { clip }`
  - `SetMuted { clip, muted }`
  - `SetSequenceSettings { .. }`: a frame-rate change snaps the edges

  `place.rs` exports the overwrite helper `clear_range(&mut Sequence, tracks, TimeRange)`, which C10 reuses. All
  commands act on link groups and snap video edges to the frame grid. Commands return an optional user-facing
  `Notice` (for example "Gap shortened to 1.2 s: A1 is in the way").
- **Done when:** every row of the ADR 0005 gap and overwrite descriptions and every linked-clips bullet has a
  test; a split keeps the picture identical (reuses C5's split test); undoing each command restores the previous
  project exactly; all Q2 tests pass.

### Q2. Behaviour tests for the editing commands
- **Agent:** `test-engineer` (Sonnet, tier 2, score 4). **Depends on:** C4, C5, C7. It writes against the C8
  interface (the variant list above) while C8 is being built.
- **Files:** `crates/cts-core/tests/edit_*.rs`.
- **Contract:** one test per row of ADR 0005's gap, overwrite, move and trim descriptions and per linked-clips
  bullet, each checking the resulting project, the notice (if any) and that undo restores the project exactly.
- **Done when:** the tests compile against C8's final enum, every ADR row and bullet is covered (a table in the
  test file maps rows to tests), and they all pass once C8 is merged. Tests that fail are reported with the ADR
  row they check.

### C10. Move, trim and snapping
- **Agent:** `media-engineer` (Opus, tier 3). Score 5 (scope 1, ambiguity 1, risk 1, domain 2): borderline and
  media work (frame timing, source-length limits through speed), so it moves up. **Depends on:** C8 (same wave,
  for `clear_range`), C5.
- **Files:** `crates/cts-core/src/edit/mod.rs` (adds `Move` and `Trim` to C7's enum),
  `crates/cts-core/src/edit/{move_clip.rs, trim.rs}`, `crates/cts-core/src/snap.rs`.
- **Contract:**
  - `Command::Move { clip, start }`: moves the whole link group by the same amount on its own tracks and
    overwrites where it lands (`clear_range`); the old place becomes a gap.
  - `Command::Trim { clip, edge: In | Out, to }`: the In edge changes `start`, `duration` and `source_in`
    together (the picture stays put); the Out edge changes `duration`. Limits: the source start and end (computed
    through the clip's timing), at least one frame, and the neighbouring clip's edge (no overwrite on trim).
    Link partners are trimmed by the same amount. If the requested position is past a limit, it is clamped, not
    refused.
  - `snap.rs`: `SnapTargets::collect(&Sequence, playhead, exclude: &[ClipId]) -> SnapTargets` (clip edges on all
    tracks, the playhead, 0); `snap(t, &SnapTargets, tolerance: Time, edges_on: bool) -> (Time, Option<SnapHit>)`.
    The result always lies on the frame grid. The UI converts its pixel tolerance to `Time` at the current zoom.
- **Done when:** tests for move with and without overwrite, linked moves, trim clamped at source start/end, at
  one frame and at the neighbour, In-edge trim keeping the source frame under a fixed timeline point identical,
  snapping to edge and playhead within tolerance and not outside it, and frame-grid results at 30000/1001.

### C9. Autosave policy and saver thread (MVP part)
- **Agent:** `implementer` (Opus override). Score 5 (scope 1, ambiguity 1, **risk 2**, domain 1): borderline
  with risk 2, because the saver decides when the project reaches the disk and must never overwrite an outside
  edit. **Depends on:** C6, C7.
- **Files:** `crates/cts-core/src/autosave.rs`.
- **Contract:** a pure `AutosavePolicy` that takes events (`Changed`, `ViewChanged`, `Tick(now)`, `Closing`) and
  returns actions (`WriteProject`, `WriteSession`, `WriteBackup`, `PruneBackups`), tested with a fake clock. A
  `Saver` runs the actions on a `std::thread` fed by an `mpsc` channel with `(Arc<Project>, revision)` snapshots
  and `SessionState` updates. Before each project write it checks that the file still has the size, time and hash
  it wrote last; if not, it pauses project writes and reports `SaverEvent::ExternalChange` until told
  `Reloaded` or `KeepMine`. No journal (phase 2, ADR 0006 section 8), but it keeps the BLAKE3 hash of every
  write so phase 2 can add `saved` lines.
- **Done when:** fake-clock tests show a 1 s debounce, at most 5 s between project writes under constant changes,
  `session.json` debounced about 1 s, an immediate write of both on `Closing`, a backup every 10 minutes only
  when changed, the newest 20 kept; an outside edit pauses saving instead of overwriting it.

### E2. Playback engine (video)
- **Agent:** `media-engineer` (Opus, tier 3, score 8). **Depends on:** M2, C5, S2.
- **Files:** `crates/cts-engine/src/playback/{mod.rs, cache.rs, decoders.rs}`, `crates/cts-engine/src/render.rs`.
- **Contract:** the engine thread of ADR 0003.
  - Inbox: `EngineCmd::{ SetTimeline { project: Arc<Project>, revision, media_paths: Arc<HashMap<MediaId,
    PathBuf>> }, Play, Pause, Seek(Time), Scrub(Time), Step(i32), SetPreviewSize(u32, u32) }`. `media_paths` is
    resolved by the app: the file in `media/`, or the original while an import is pending.
  - Outbox: `EngineEvent::{ Frame { generation, time, frame }, Position(Time), Ended }`.
  - Generation numbers per seek; scrub coalescing; decode-ahead of 4–8 frames; a 512 MB LRU frame cache keyed by
    `(media, source time, quality, size)`.
  - `render_frame(&Project, Time, size, &mut Decoders) -> Frame`, **shared with export**. MVP behaviour: the
    clip under the playhead, scaled to fit the canvas; black in gaps; a placeholder card for missing media.
  - Late frames are dropped **in the decoder**, not only by the presenter; never during seek pre-roll (ADR 0003).
- **Port from the spikes:** [`spikes/av-sync/RESULTS.md`](../../spikes/av-sync/RESULTS.md), "Recommendations" →
  "E2, playback engine" (decoder-side dropping, non-reference skipping only after the seek target, start the
  clock after a seek only when the target frame and a few after it are queued, i128 time maths), and
  [`spikes/decode-show/RESULTS.md`](../../spikes/decode-show/RESULTS.md), "Recommendations" → "A7a / A7b", the
  catch-up rule (the engine skips ahead when the presenter falls behind).
- **Done when:** seeking to any frame of a 1080p HEVC clip shows it within 150 ms; dragging the playhead across
  a 5-minute clip never queues more than one seek; frames of the VFR sample match `ffprobe`; no frame of an old
  generation arrives after a seek.

### E3. Audio engine and clock
- **Agent:** `media-engineer` (Opus, tier 3, score 8). **Depends on:** M3, C5, S3.
- **Files:** `crates/cts-engine/Cargo.toml` (adds `cpal` 0.18 with its `pipewire` feature, and `rtrb` 0.4),
  `crates/cts-engine/src/audio/{mod.rs, output.rs, clock.rs, mix.rs}`.
- **Contract:** the audio thread, cpal output, `rtrb` ring and audio-master clock of ADR 0003. `mix::mix_range(
  &Project, TimeRange, &mut AudioSources, out: &mut [f32])` is a **shared mixer** (also used by export): it
  sums the active audio clips, honours mute and disabled tracks, and puts silence in gaps. The engine's position
  comes from this clock while playing.
  - cpal's PipeWire host first, ALSA as fallback; the clock is anchored on cpal's callback timestamp. Pause =
    fade out 5 ms, then stop the stream; seek = fade out, discard, wait for 2 buffers of new audio, fade in. Ring
    items carry the seek generation and the media position (ADR 0003).
  - The output latency is the one the device reports. A per-device audio offset (for Bluetooth headphones) is
    **phase 2** (owner decision), not part of E3.
- **Port from the spike:** [`spikes/av-sync/RESULTS.md`](../../spikes/av-sync/RESULTS.md), "Recommendations" →
  "E3, audio output" items 1–7 (`audio.rs` clock anchor, ALSA fallback guards, ring items, pause and seek
  sequence, EOF is not an underrun; from item 6 only the latency debug display, not the offset setting).
- **Done when:** the S3 sync test passes inside the engine (±40 ms over 60 s); pause and seek don't glitch; a
  muted clip is silent; a detached audio clip still plays.

### X1. Export renderer and MP4 video
- **Agent:** `media-engineer` (Opus, tier 3, score 7). **Depends on:** E2 (same wave; it can start against
  `render.rs`'s interface), M2, C5, C6 (loads project folders for the example).
- **Files:** `crates/cts-engine/src/export/{mod.rs, preset.rs, ffmpeg_cli.rs, naming.rs}`,
  `crates/cts-engine/examples/export.rs`.
- **Contract:** `ExportJob { project: Arc<Project>, media_paths, preset: ExportPreset, out_dir: PathBuf }`. The
  app passes `out_dir` (`~/Videos` from `paths.rs`); the engine never looks up folders itself.
  `naming::output_path(out_dir, project_name, preset) -> PathBuf` adds ` (2)`, ` (3)` instead of overwriting.
  The output folder is created if it is missing (`std::fs::create_dir_all`).
  Frames are rendered at full size through `render_frame` from the originals (never proxies) on the preset's
  frame grid, and piped as raw frames to `ffmpeg` (`h264_vaapi` via `hwupload`, `libx264` fallback,
  `+faststart`). The job writes to a temp name and renames on success; progress is frames done / total; cancel
  kills the process and deletes the temp file. In this task the file is video only (X2 adds audio). The example
  is `export <project folder> --out-dir <dir>` (preset "MP4 – original size").
- **Done when:** exporting a split-and-gapped fixture timeline gives exactly the expected frame count and
  duration (`ffprobe`); gap frames are black; the frame at every cut equals what `render_frame` gives the preview
  (checksum); exporting into a folder that doesn't exist yet creates it.

### A3. Timeline widget: drawing and hit testing
- **Agent:** `ui-builder` (Sonnet, tier 2, score 4: scope 1, ambiguity 1, risk 1, domain 1). **Depends on:** A1,
  C4, C6 (to load a folder for the demo flag).
- **Files:** `crates/cts-app/src/timeline/{mod.rs, imp.rs, draw.rs, hit.rs}` (a custom GObject widget,
  ADR 0001).
- **Contract:** draws with `snapshot()`: a time ruler with timecodes; track headers V1 and A1; clips (name,
  link marker, muted icon, missing badge, selected state, trim handles on hover); gaps (highlighted on hover); the
  playhead. Zoom with Ctrl+wheel around the mouse, horizontal scroll. Hit testing reports what is under a point:
  clip body, clip In/Out edge, gap, ruler, empty track. Signals: `clip-clicked(ClipId, modifiers)`,
  `clip-context(ClipId)`, `gap-context(TrackId, TimeRange)`, `ruler-dragged(Time)`. It has no editing logic;
  dragging is A10. Developer flag: `cts-app --timeline-demo <project folder>` shows a project read-only in the
  widget.
- **Done when:** a 500-clip project redraws in under 4 ms per frame (GTK inspector); zoom keeps the point under
  the mouse fixed; the drawn gaps equal `Sequence::gaps()`; edge hit zones are at least 6 px wide at every zoom.

**Owner can try:** `cargo run -p cts-engine --example export -- <project folder from Wave 3> --out-dir /tmp/cts`
turns your demo project into a real (silent) MP4 you can play. `cargo run -p cts-app -- --timeline-demo <project
folder>` shows its timeline: zoom and scroll work, editing doesn't yet.

---

## Wave 5: wiring the app, finishing export

### A4. App state and the single action entry point
- **Agent:** `implementer` (Opus override, tier 3). Score 6 (scope 2, ambiguity 1, **risk 2**, domain 1). It
  wires every crate together and decides when the saver hears about changes and what Reload does, so a mistake
  can lose edits. That is tier 3 by score, and neither architecture nor media work. **Depends on:** A1, C8, C9,
  C10, E1, E2, E3.
- **Files:** `crates/cts-app/src/app/{mod.rs, state.rs, action.rs, dispatch.rs, media_status.rs, events.rs}`.
- **Contract:**
  - `AppState`: `Editor`, `ProjectFolder`, `Saver`, `JobRunner`, engine handles, the runtime media status table,
    selection, playhead, `SessionState`, pending import decisions, notices, `external_change_pending`,
    `ffmpeg_available`. It is shared with widgets as `Rc<RefCell<AppState>>`, following ADR 0001's one-state
    pattern.
  - `AppAction` enum: `Edit(Command)`, `Undo`, `Redo`, `Play`, `Pause`, `Seek(Time)`, `Step(i32)`, `Select(..)`,
    `Import { paths, place_at: Option<(TrackId, Time)> }`, `ChooseImportMode { mode, remember }`,
    `Export { preset, fit_mb: Option<u32> }`, `CancelJob(JobId)`, `NewProject`, `OpenProject(path)`,
    `CloseProject`, `ReloadFromDisk`, `KeepMine`, `SetSnapping(bool)`.
  - `dispatch(&mut AppState, AppAction) -> Vec<UiUpdate>` is the **only** way the UI changes anything. After
    every project change it sends `SetTimeline` to the engine, notifies the saver, and returns the widgets to
    refresh. Job, engine and saver events are received with `glib::MainContext::spawn_local`.
  - **Outside edits:** on `SaverEvent::ExternalChange` it sets `external_change_pending`. `ReloadFromDisk` loads
    the file and calls `Editor::replace_project` (one undoable entry); `KeepMine` tells the saver to overwrite.
    The bar itself is A5.
  - Media path resolution as in ADR 0004: the `media/` file if it's complete, else the original while the import
    is pending, else "missing". `out_dir` and `projects_dir` come from `paths.rs`.
- **Done when:** `dispatch` is unit-tested without any widget (scripted action sequences produce the expected
  project and updates, including reload and keep-mine); the reviewer confirms that nothing on the UI thread
  blocks.

### X2. MP4 audio and GIF export, presets
- **Agent:** `media-engineer` (Opus, tier 3, score 6). **Depends on:** X1, E3.
- **Files:** `crates/cts-engine/src/export/{audio.rs, gif.rs, preset.rs}`, the `--preset` option in
  `examples/export.rs`.
- **Contract:** audio through the shared mixer into a temporary WAV (48 kHz stereo), muxed as AAC. GIF through a
  lossless intermediate, then `palettegen` + `paletteuse` (ADR 0002). MVP presets:
  - **MP4 – original size** (`mp4-original`): canvas size, sequence frame rate
  - **MP4 – 1080p** (`mp4-1080p`): shorter side 1080
  - **Meme GIF** (`meme-gif`): 480 px on the longer side, 15 fps, no audio
- **Done when:** a flash+beep fixture exported to MP4 is in sync within 1 frame; the GIF has the expected frame
  count at 15 fps; no file appears under its final name before it is complete.

### X3. Export jobs and queue
- **Agent:** `media-engineer` (Opus, tier 3; score 4, but export is media-engineer territory per `CLAUDE.md`).
  **Depends on:** E1, X1.
- **Files:** `crates/cts-engine/src/export/queue.rs`.
- **Contract:** exports run in the heavy lane, **one at a time in a FIFO queue**. Each holds its own snapshot,
  so later edits don't change it. Progress (including "attempt n" from X4) and cancel go through `JobEvent`. An
  export with missing media is refused up front with the list of missing files.
- **Done when:** two queued exports run one after the other; editing during an export doesn't change its output;
  cancel removes the temp file; missing media is refused before anything is rendered.

### X4. "Fit under X MB" (guaranteed) for MP4 and GIF
- **Agent:** `media-engineer` (Opus, tier 3, score 6). **Depends on:** X2 and X3 (both same wave; X3 for
  progress reporting).
- **Files:** `crates/cts-engine/src/export/size_target.rs`, the `--fit-mb <n>` option in `examples/export.rs`.
- **Contract:** the rules of ADR 0002, "Fit under X MB":
  - **1 MB = 1,000,000 bytes.** The file is delivered **only if its measured size is ≤ the limit**.
  - **MP4:** the first bitrate comes from the budget (limit × 0.95, minus audio, minus about 2 % container
    overhead). If the result is too big, the bitrate is scaled by `limit / actual × 0.95` and the export runs
    again. After 2 bitrate retries: audio 128 → 96 → 64 kbit/s, then resolution **shorter side 1080 → 720 →
    540**, each followed by a new bitrate attempt. When the `libx264` fallback encoder is in use, the first
    attempt runs in two-pass mode for a tighter first hit (ADR 0002); `h264_vaapi` has no two-pass mode, so on
    the GPU path the retries do that job.
  - **GIF:** render the timeline once to a lossless intermediate, then search: colours 256 → 128 → 64 with
    dithering, then frame rate down the rungs 30 → 20 → 15 → 12 → 10 fps, then size in about 15 % steps (binary
    search).
  - **Ladders only go down.** Every ladder starts at the preset's or the source's current value and only ever
    steps down. The frame rate is never raised above the preset's (Meme GIF is 15 fps, so it tries 15 → 12 → 10),
    and the resolution is never scaled above the source's (a 720p source starts at 720, not 1080).
  - **Floor reached:** the export **fails** with a clear message ("Can't fit 2:03 of GIF under 1 MB; try
    shortening it or exporting MP4"), the temp file is deleted, and **no file is delivered**.
  - When it succeeds, the job reports the settings used ("fit 8 MB: 720p, 1.9 Mbit/s, 2 attempts").
- **Done when:** for fixture timelines and several limits, every delivered file is ≤ the limit in bytes; an
  impossible limit fails and leaves no file in `out_dir`; attempts are reported as progress; a Meme GIF export
  never comes out above 15 fps and a 720p source never comes out above 720p.

**Owner can try:** `cargo run -p cts-engine --example export -- <project folder> --out-dir /tmp/cts --preset
meme-gif --fit-mb 2` makes a meme GIF under 2 MB, or fails clearly if that can't be done. `--preset mp4-1080p`
gives an MP4 with sound. `cargo test -p cts-app` runs the dispatch tests (the window itself still only has the
dev flags from earlier waves).

---

## Wave 6: MVP features in the UI

All seven tasks meet only in `AppAction`/`dispatch` (A4) and touch separate files. A7b starts when A7a is done.

### A5. Start view and project lifecycle
- **Agent:** `ui-builder` (Sonnet, tier 2, score 4). **Depends on:** A2, A4.
- **Files:** `crates/cts-app/src/start_view.rs`, `crates/cts-app/src/recent.rs`, `crates/cts-app/src/browser/project_open.rs`,
  `crates/cts-app/src/bars/{external_change.rs, tools_missing.rs}`.
- **Contract:**
  - Shown *inside* the main window when no project is open: a "New project" button (creates
    `projects_dir()/Untitled <date time>/`), the projects found there, and a recent list in
    `state_dir()/recent.json`. `cts-app <folder>` opens a project directly. In the in-app browser (A2), a folder
    containing a `project.ctso.json` shows a project icon and **opens as a project on double-click** (ADR 0001). "Already open" (lock held) shows an
    inline message. Closing a project flushes the saver. Missing and pending media are reported on open (badges,
    plus the Copy/Link bar for pending imports).
  - **"File changed outside the app"** inline bar above the timeline: "project.ctso.json was changed outside
    CutThisShitOut. [Reload] [Keep mine]", wired to `ReloadFromDisk` / `KeepMine`.
  - **ffmpeg check at startup** (light job from E1): if the `ffmpeg` program is missing, an inline bar says
    "Exporting needs the ffmpeg program. Install it with: sudo pacman -S ffmpeg". Export buttons are disabled;
    editing works normally.
- **Done when:** new, open, reopen and close work; reopening shows the same project, playhead and zoom; a second
  instance on the same project is refused politely; double-clicking a project folder in the browser opens it;
  editing the project file in a text editor while the app is
  open shows the bar, and both answers behave as described; with `ffmpeg` hidden from `PATH` the bar appears.

### A6. Import flow
- **Agent:** `ui-builder` (Sonnet, tier 2). Score 5 (scope 2, ambiguity 1, risk 1, domain 1): borderline, but it
  stays. Risk is 1 because all file operations (copy, link, cancel, temp clean-up) are C6's tested helpers, and
  A6 only orchestrates them; it is not media work. **Depends on:** A2, A4, E1.
- **Files:** `crates/cts-app/src/import/{mod.rs, bar.rs, drop.rs}`.
- **Contract:**
  - Three ways in: browser double-click or drag onto the media list; drag from the browser or media list onto
    the timeline; an external file-manager drop (`gtk::DropTarget` with `gdk::FileList`). All of them become
    `AppAction::Import`.
  - Probe job → `Command::Group[AddMedia…, AddToTimeline…]` (one undo step) when dropped on the timeline.
  - The inline **Copy / Link bar** of ADR 0004 (an `InlineBar`): Link is greyed out across filesystems, with its
    tooltip; "remember" goes to `SessionState`. Copy progress shows as a badge on the media item.
  - **Undo cancels copying:** when an undo removes a media item whose copy is still running, the copy job is
    cancelled and its temp file deleted (ADR 0006). A redo starts the copy again if the file isn't complete.
  - Unsupported, HDR or 10-bit files get an inline notice instead of being imported.
- **Done when:** importing a 4 GB file keeps the UI smooth and the clip is usable on the timeline immediately;
  Link is instant and uses no extra space (`df` before and after); "remember" suppresses the bar; quitting before
  answering brings the bar back on reopen; undoing an import mid-copy leaves no temp file.

### A7a. Preview widget and transport controls
- **Agent:** `ui-builder` (Sonnet, tier 2, score 3). **Depends on:** A4.
- **Files:** `crates/cts-app/src/preview/{mod.rs, transport.rs}`.
- **Contract:** the preview area: a `gtk::Picture` placeholder for A7b's paintable, play/pause button (Space),
  frame-step buttons (← / →), timecode label `00:12.08 / 00:40.00`, and the missing-media placeholder card. It
  sends `Play`, `Pause`, `Step` and `Seek` actions only; no frame or clock logic.
- **Port from the spike:** [`spikes/decode-show/RESULTS.md`](../../spikes/decode-show/RESULTS.md),
  "Recommendations" → "A7a / A7b", the A7a line (`gtk::Picture` with `ContentFit::Contain` and `can_shrink(true)`).
- **Done when:** the controls and shortcuts dispatch the right actions (tested with a fake dispatcher); the layout
  holds at small window sizes.

### A7b. Frame presentation and A/V playhead sync
- **Agent:** `media-engineer` (Opus, tier 3, score 7). **Depends on:** A7a (same wave), A3, E2, E3.
- **Files:** `crates/cts-app/src/preview/{paintable.rs, presenter.rs}`, `crates/cts-app/src/playhead_sync.rs`.
- **Contract:** the paintable that swaps NV12 or RGBA memory textures on the GTK frame clock, picks the newest
  frame whose time is ≤ the audio clock **at GTK's predicted presentation time** (not "now"), tags SDR textures
  with the sRGB transfer, and drops frames from old generations (ADR 0003). The playhead in the
  timeline and the timecode follow the engine position, without fighting a user who is dragging the ruler. While
  A10 drags a trim edge, the preview shows the frame at the edge (through `Scrub`), and the normal position comes
  back on release.
- **Port from the spikes:** [`spikes/decode-show/RESULTS.md`](../../spikes/decode-show/RESULTS.md),
  "Recommendations" → "A7a / A7b", the A7b lines (texture building, sRGB transfer tag, cached `ColorState`s,
  presentation rule, the catch-up rule), and [`spikes/av-sync/RESULTS.md`](../../spikes/av-sync/RESULTS.md),
  "Recommendations" → "E3, preview widget" (predicted presentation time).
- **Done when:** A/V sync is checked on the generated flash+beep test clip (flash and beep line up within one frame). Your own clip (a silent time-lapse) is only checked for smooth playback;
  scrubbing follows the mouse without lag building up; each arrow press moves exactly one sequence frame; the
  trim preview shows the exact edge frame.

### A8. Editing actions
- **Agent:** `ui-builder` (Sonnet, tier 2, score 4). **Depends on:** A3, A4.
- **Files:** `crates/cts-app/src/actions/{mod.rs, shortcuts.rs, context_menus.rs, selection.rs}`.
- **Contract:**
  - Toolbar buttons: Split, Delete, Detach audio, Undo, Redo, and the snap toggle (snap icon, tooltip "Snap to
    clip edges", on by default; only drag snapping, never gap closing). No UI text uses the word "magnet".
  - Shortcuts: S, Delete, Ctrl+Z, Ctrl+Shift+Z, Space, M (mute).
  - Flat right-click popovers (one level, no submenus): on a clip, "Split at playhead / Delete / Detach audio /
    Mute"; on a gap, "Delete gap / Close all gaps on track".
  - Selection: a linked pair is selected together, a detached audio clip on its own.
  - Notices from commands appear in the notice area. Undo and redo tooltips show the label ("Undo Split clip").
- **Done when:** every action works by mouse and by keyboard; every action is undoable; no popover ever opens a
  second popover.

### A9. Right panel: settings, clip info, export
- **Agent:** `ui-builder` (Sonnet, tier 2, score 4). **Depends on:** A4, X2, X3, X4.
- **Files:** `crates/cts-app/src/panels/right/{mod.rs, project.rs, clip.rs, export.rs}` (replacing A1's stub).
- **Contract:**
  - Nothing selected: project name, canvas size, frame rate (sent as `SetSequenceSettings`), and the remembered
    import choice with a reset button.
  - Clip selected: source name, in/out, duration, a Mute toggle.
  - **Export** section (opened by the toolbar's Export button, never a window): the three preset cards, a
    **"Fit under [ ] MB"** field for MP4 and GIF (remembered per project in `SessionState`), the queue with
    progress bars ("attempt 2"), the settings used, cancel buttons, and "Open folder" for finished files. Exports
    always go to `~/Videos` with no folder picker. If media is missing: the list, and the export button disabled.
    If a size target can't be met: the clear failure message, and no file.
  - Advanced options fold away in a collapsed "More" section.
- **Done when:** changing the frame rate visibly snaps the clips and is undoable; two exports can be queued while
  editing continues; a finished export opens in the file manager; an impossible size target shows the failure and
  creates no file.

### A10. Timeline dragging: move, trim, drop
- **Agent:** `ui-builder` (Sonnet, tier 2). Score 5 (scope 1, ambiguity 2, risk 1, domain 1): borderline, but it
  stays. The timing-sensitive maths is in C10 and the trim preview in A7b, so what's left is gesture handling,
  and a wrong drag is one undo step away. **Depends on:** A3, A4, C10.
- **Files:** `crates/cts-app/src/timeline/{drag.rs, drop.rs, ghost.rs}`.
- **Contract:**
  - **Move:** drag a clip body; a ghost shows where the link group will land. **Trim:** drag an In or Out edge
    (the cursor changes over edges). **Drop:** files or media items dragged in show an insertion marker.
  - Positions go through `snap::snap` (tolerance about 8 px converted to `Time` at the current zoom; edge
    snapping follows the "Snap to clip edges" toggle, on by default); a thin line shows what was snapped to. The
    toggle only affects where the dragged clip or edge lands. It never moves other clips or closes gaps.
  - The ghost is drawn from the **actual result**: the widget runs the `Move`/`Trim` command on a scratch copy of
    the project, so what you see while dragging is exactly what you get.
  - **One gesture = one command** on release (ADR 0006); Escape cancels the drag and changes nothing.
- **Done when:** moving onto another clip overwrites it exactly as the ghost showed; trimming stops at the source
  end and at the neighbour; snapping to the playhead and clip edges works and turns off with the toggle; every
  drag is a single undo step.

**Owner can try:** the whole MVP. Create a project, drag a phone clip from Downloads onto the timeline, choose
Link, play it, split it, drag the pieces around, trim an edge until it snaps to the playhead, delete a piece,
close the gap, detach and mute the audio, undo everything, redo it, close and reopen the app, export a Meme GIF
under 2 MB and an MP4 to `~/Videos`.

---

## Wave 7: integration and checkpoint

### Q3. End-to-end tests and an acceptance checklist
- **Agent:** `test-engineer` (Sonnet, tier 2, score 4). **Depends on:** Wave 6.
- **Files:** `crates/cts-app/tests/mvp_flow.rs`, `docs/design/mvp-acceptance-checklist.md`.
- **Contract:** a headless test of the whole flow through `AppState`/`dispatch` and generated fixtures: new
  project in a temp dir, import (copy and link), place, split, move with overwrite, trim, delete, close gaps,
  detach, mute, undo/redo, an outside edit with reload, close and reopen (the project is equal), export MP4 and
  GIF with and without a size target, checked with `ffprobe` (duration, frame count, audio present or absent,
  size ≤ limit). Plus a short manual checklist for the owner.
- **Done when:** the test passes in `cargo test --workspace`; the checklist covers every row of the MVP table.

### Q4. Performance pass on the laptop
- **Agent:** `media-engineer` (Opus, tier 3, score 6); escalate to `deep-debugger` if something is stuck.
  **Depends on:** Wave 6.
- **Contract:** measure CPU during playback of the owner's clips, UI frame times while dragging clips, while
  exporting and while copying a 4 GB file, and memory after an hour of editing. Fix the worst offender or file
  follow-ups. Confirm (or overturn) the proxy decision with real numbers.
- **Done when:** the numbers are in `spike-results.md`; the UI never freezes for more than 100 ms in any
  measured scenario.

### R1. Review and checkpoint
- **Agents:** `reviewer` (Sonnet) on the combined diff; `git-scribe` (Haiku) for the update note and suggested
  commit messages. **Depends on:** Q3, Q4.

**Owner can try:** go through `docs/design/mvp-acceptance-checklist.md`, then read the update note.

---

## Phase 2: next after the MVP (contracts recorded so they aren't lost)

- **P1. Persistent undo journal.**
  - **Agent:** `implementer` (Opus override). Score 5 (scope 1, ambiguity 1, **risk 2**, domain 1): borderline
    with risk 2 (crash recovery rewrites the user's project). `test-engineer` builds the crash-scenario suite in
    parallel; escalate to `deep-debugger` after one failed fix round.
  - **Files:** `crates/cts-core/src/history/{journal.rs, recover.rs, compact.rs}`.
  - **Contract:** the line format is ADR 0006 section 3. Open/recovery implements every row of the section 5
    table. Compaction keeps the current state and the newest 1000 entries.
  - **Done when** tests cover:
    - normal open
    - a crash with 1 and with 3 unsaved changes, including an undo after the last save
    - an older file restored (redo reaches the newer state)
    - a hand-edited file (one "Changed outside" entry)
    - a journal cut mid-line
    - a journal from another schema version (archived)
    - a `before` mismatch (stops and archives)
- **P2. Proxies** (ADR 0002 format and trigger; S2 did not pull them into the MVP). They run in the heavy lane,
  and **an export pauses proxy generation** until it is finished (ADR 0003). Port from
  [`spikes/proxy/RESULTS.md`](../../spikes/proxy/RESULTS.md), sections 3 (commands) and 6 (recommendations).
- **P3. Timeline thumbnails and waveforms.**
- **P4. Browser grid view with lazy thumbnails** (thumbnails generated in the light lane, cached in
  `cache/thumbs/`).
- **P5. Relink missing media** through the in-app browser (ADR 0004).
- **P6. Animated WebP / APNG export**, the "Sticker WebP 512px" preset, and the size target for WebP/APNG (ADR
  0002 ladders).
- **P7.** More tracks (V2/A2…) and moving clips between tracks, speed tools, crop/rotate/aspect and a
  **"9:16 vertical"** export preset, fades and transitions, text and stickers (they need the compositing ADR from
  ADR 0003), the Ctrl+K command palette, "Duplicate project".
- **P8. Per-device audio offset** (owner, step-04 checkpoint): a setting that shifts the audio clock per output
  device, for Bluetooth headphones that misreport their latency (≈ 200 ms). The MVP trusts the device-reported
  latency (ADR 0003).
