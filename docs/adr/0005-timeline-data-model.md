# ADR 0005: Timeline data model

**Status:** Accepted · **Date:** 2026-12-01 · **Related:** [0004 project folder and file format](0004-project-folder-and-file-format.md),
[0006 undo and autosave](0006-undo-and-autosave.md)

## In one paragraph

The project's data lives in a **plain Rust library crate, `cts-core`**, with no UI and no media-backend code, so
it can be tested on its own with `cargo test`. **Time is an integer count of "ticks"**, with 254,016,000,000 ticks
per second, the same unit Adobe Premiere uses internally. Every common frame rate (including 29.97 fps), every
common audio sample rate and the timestamp units used by phone and FFmpeg files fit into it **exactly**, and all
maths is plain integer adding and subtracting. Frame rates and speeds are exact fractions (`30000/1001`, `1/2`).
Every object gets a **random 64-bit id** that never changes. A sequence has numbered video tracks (V1, V2, …) and
audio tracks (A1, A2, …). Clips sit on a track at a start time with a duration, and **gaps are simply the empty
space between clips**: nothing stores them. A video clip and its audio are **two clips that share a link id**.
"Detach audio" just removes that shared id. Clip properties (speed, crop, volume, fades, text, effects) are fields
with default values that are **left out of the file while unused**, so features can be added later without
breaking old projects.

## Context

What the model has to support (`docs/QUESTION_CATALOG.md`, sections 1, 2, 4, 5):

- **Classic numbered tracks**, V1, V2, … and A1, A2, … **Not magnetic**: deleting a clip leaves a gap. "Delete gap"
  and "Close all gaps on track" are explicit actions.
- **Linked audio**: a video's audio moves with it until "Detach audio" makes it an independent clip.
- The **MVP is a single-track cutter**, but the model must grow to many tracks without a rewrite.
- Clip features that come later: speed (faster, slower, reverse, freeze frame, loop/boomerang), crop/rotate/flip
  and pan/zoom, fades and transitions, volume/mute, meme text and titles, stickers (PNG/GIF/WebP), animation
  presets, and full keyframes in the backlog.
- **Sources**: phone videos, often **variable frame rate** (VFR: the time between frames changes, for example
  when the phone gets dark or hot), HEVC/H.264, portrait. Also GIFs, WebPs, still images and **photo sequences**
  for time-lapses.
- **Frame-accurate cutting**: a cut must land exactly between two frames, and preview and export must agree on
  which frame that is.

Explained terms:

- A **sequence** (or timeline) is one arrangement of clips on tracks that gets exported as one video.
- A **clip** is a piece of the timeline that shows or plays part of a **media source** (a file in `media/`) or
  generated content (text).
- **Source time** is a position inside a media file ("2.5 s into the phone video"). **Timeline time** is a
  position on the sequence ("at 10 s of the meme").
- A **newtype** is a Rust struct with one field, like `struct ClipId(u64)`. It costs nothing at runtime, but the
  compiler stops you from passing a `TrackId` where a `ClipId` is expected.
- A **rational number** is a fraction of two integers, like 30000/1001. Unlike floating point (`f64`), it is exact.

The other architecture ADRs (0001 to 0003) choose the UI toolkit and the media backend. This ADR must not depend
on either. The only contract with the media backend is: it gives the core a `Probe` struct when a file is
imported, and it asks the core "which source time is visible at timeline time t?" when rendering.

## Options considered

### A. How to represent time

| Option | Pros | Cons |
|---|---|---|
| **1. `f64` seconds** | Simple, what many quick tools do | 0.1 + 0.2 ≠ 0.3. Errors pile up, cuts drift by a frame. **Ruled out by the requirement.** |
| **2. Integer frame numbers at the sequence rate** (MLT, Kdenlive, Shotcut) | Very simple, frame-accurate by construction | Can't describe positions between frames (audio, VFR source timestamps). Changing the sequence frame rate means converting every position. Source positions in VFR files are not frame numbers |
| **3. Integer nanoseconds** (GStreamer / GES) | Simple integers, one unit everywhere | 1/30 s is not a whole number of nanoseconds (33,333,333.3…). Every frame boundary is rounded, so rounding rules must be right in many places |
| **4. A full fraction per value** (`num/den` with any denominator, like FFmpeg's `AVRational`) | Exact for everything | Adding two times with different denominators makes the denominators grow until they overflow. Comparisons need cross-multiplication. Harder to read and to store |
| **5. A fixed universal tick** (integer count of 1/N s, with N chosen so that common rates divide it) | Integer maths, exact for all common rates, trivially comparable, one unit everywhere | Exotic rates and nanosecond timestamps are not exact and get rounded at the edge of the core. Values are big numbers |

For option 5 there are two well-known tick sizes:

- **Flicks** (Facebook/Oculus, 705,600,000 per second): exact for all common frame and audio rates, but **not**
  for microseconds (timescale 1,000,000) or the 15360 and 12800 timescales FFmpeg typically writes into MP4 files.
- **Premiere ticks** (Adobe, 254,016,000,000 per second; Adobe's own API docs and community answers confirm the
  value): exact for 24/25/30/48/50/60/90/100/120/240 fps, all three NTSC rates (24000/1001, 30000/1001,
  60000/1001), audio at 8, 11.025, 16, 22.05, 32, 44.1, 48, 88.2, 96 and 192 kHz, and the timescales 600 (iPhone),
  1000, 90000 (Android, MPEG-TS), 12800, 15360 and 1,000,000. Not exact for nanoseconds. A signed 64-bit integer
  of ticks covers about 420 days, far more than any edit.

### B. How video and its audio stay together

1. **One clip that contains both** video and audio, plus an "audio detached" flag. Simple for a single track, but
   the timeline shows them on separate rows (V1 and A1), and after detaching the audio needs its own position
   anyway. Two shapes of the same thing.
2. **Two clips on two tracks that share a link id** (Premiere, Kdenlive). Each clip is an ordinary clip. Editing
   operations act on the whole link group. Detach = remove the link id.

### C. Where clips are stored

1. **Inside each track, as a list sorted by time.** Reads naturally, but moving a clip to another track means
   removing it from one list and inserting it into another, and the undo history (ADR 0006) has to know which list
   a clip was in.
2. **In one map per sequence, keyed by clip id, each clip naming its track.** Moving between tracks is a one-field
   change, every clip can be found by id in one step, and the undo history can record "clip X before / after"
   without caring about positions in lists. "Clips on track V1 in time order" is computed when needed (sorting a
   few hundred clips takes microseconds).

### D. What ids look like

1. **A counter per project** (`1`, `2`, `3`). Short and readable, but the counter itself is part of the document,
   so undo winds it back and ids get reused. Pasting clips between projects collides.
2. **UUIDs** (36 characters). Unique everywhere, but long and noisy in diffs.
3. **Random 64-bit numbers written as 16 hex digits** (`"8c1f2a9e04b7d3a1"`). Unique for any realistic project
   (the chance of any collision among 10,000 objects is about 1 in 370 billion, and the core checks for it
   anyway), short enough
   to read, no counter to keep.

## Decision

### 1. One crate, no outside dependencies on UI or media

`crates/cts-core` (workspace layout from ADR 0003) is a library crate. Its dependencies are `serde`,
`serde_json`, `num-rational`, `blake3`, `rand` and `thiserror`, all MIT/Apache/CC0 licensed and compatible with
GPL-3.0-or-later. It contains the types below, the time maths, validation, the editing commands, undo history
(ADR 0006) and file loading and saving (ADR 0004). Everything is testable with `cargo test -p cts-core`, no
display and no video files needed.

### 2. Time: integer ticks, 254,016,000,000 per second

```rust
/// A point in time or a length of time, counted in ticks.
/// 1 second = 254_016_000_000 ticks. Integers only, so maths is exact.
/// Negative values are allowed for differences ("3 s earlier").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(i64);

impl Time {
    pub const TICKS_PER_SECOND: i64 = 254_016_000_000;
    pub const ZERO: Time = Time(0);
}

/// An exact fraction, e.g. 30000/1001. From the num-rational crate.
pub type Rational = num_rational::Ratio<i64>;

/// Frames per second, always > 0. "30" or "30000/1001" in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRate(Rational);
```

Conversion rules. These are the only places where rounding is allowed, and each one is tested:

| Conversion | Rule |
|---|---|
| frame number → time | `frame × den × TPS / num`. Exact for every rate listed above; for exotic rates, round to the nearest tick, computed fresh from the frame number each time so errors never add up |
| time → "which frame is showing" | **floor** (round down): the frame that started at or before `t` |
| snapping an edit to the frame grid | round to the **nearest** frame boundary. The playhead, split points and video clip edges always sit on the sequence's frame grid |
| time × speed (source mapping) | computed in `i128` so nothing overflows, then **floor** |
| FFmpeg timestamp (`pts × time_base`) → time | exact for the timescales listed above; otherwise round to the nearest tick. Done by **one shared function** in the media layer (`cts-media`), which hands the core only `Time` values. Because every frame time and every stored source time goes through the same function, lookups stay consistent even when rounding happens (two frames would have to be less than 4 picoseconds apart to collide) |
| audio sample number ↔ time | exact for all listed sample rates; time → sample number is **floor**, like frames |

**Ties** (added 2026-12-02 with task C1): wherever a rule says "nearest", an exact half rounds toward +infinity,
i.e. to the later tick or frame. One rule everywhere, so shifting a value by whole ticks or frames never changes
which way it rounds.

In the project file, times are written as **exact seconds in a string**: a decimal when the value has one
(`"2.5"`, `"14.957"`), otherwise a fraction (`"1001/30000"`, `"1/3"`). The reader accepts both forms. A value that
isn't a whole number of ticks (only possible through hand editing, like `"1/11"`) is rounded to the nearest tick
with a warning. This makes the file readable ("this clip starts at 2.5 s") instead of showing
`"start": 635040000000`.

Numbers in the file other than times (positions, scale, volume) stay ordinary floating point. They are not used
to decide which frame is shown, so tiny rounding there does no harm.

#### Variable frame rate and "frame-accurate"

- The **sequence** has one constant frame rate. Frame accuracy means: every cut and clip edge sits exactly on that
  grid, and every output frame is rendered at an exact grid time.
- **Source positions are times, not frame numbers.** For a VFR phone video, "frame 300" has no fixed time, but
  "14.2 s" always means the same moment.
- **Which source frame is shown at source time `s`**: the frame with the largest timestamp that is `≤ s`, also
  called "sample and hold". This rule works identically for constant and variable frame rate files, so we don't
  convert VFR files to constant frame rate on import. "≤ s" allows for rounded timestamps, see ADR 0002 "Rounded
  timestamps" (amended 2026-12-29).
- **Source time 0 is the start of the file** (amended 2026-12-29): the earliest start of its picture and audio
  streams, but never before timestamp 0. It is one value per file, so sound and picture keep their offset; MPEG-TS
  files that start hours in still begin at source time 0.
- The "largest timestamp `≤ s`" lookup uses the **per-file frame index** from ADR 0002 (the timestamp of every
  frame, cached in `cache/index/`). The same index lets a source viewer step frame by frame and set an in-point
  on an exact source frame. In that case `source_in` is that frame's timestamp.
- **A split never changes what you see.** When you split on the timeline, the right part's `source_in` is the
  exact source time at the split point, *not* rounded to the timestamp of the source frame showing there.
  Rounding it would shift every later frame of that clip by up to one source frame, which can make a VFR clip
  visibly jump at the cut. ADR 0002 has been aligned with this: edit points are stored as exact source times in
  ticks, and the frame shown is found through the frame index.
- The probe stores a `nominal_rate` (the average) and a `variable_rate` flag. They are used only for display and
  to suggest a sequence frame rate. They are never used for timing maths.
- Phone videos store their portrait orientation as a **rotation tag** rather than in the pixels. The probe records
  it, and every crop or transform works on the upright picture.

### 3. Ids

```rust
/// Names one object forever. Random, written as 16 hex digits: "8c1f2a9e04b7d3a1".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClipId(u64);
// The same pattern (via a small macro) for: MediaId, SequenceId, TrackId, LinkId, TransitionId.
```

Ids come from an `IdGen` trait. The app uses random numbers; tests use a counter so test output is repeatable.
Creating an id checks that it isn't already used in the project.

### 4. The types (illustrative sketch, not final code)

```rust
use std::collections::BTreeMap; // a map kept sorted by key, so iteration order is stable

/// Everything that goes into project.ctso.json (and everything that undo can change).
pub struct Project {
    pub name: String,
    pub media: BTreeMap<MediaId, MediaSource>,
    pub sequences: BTreeMap<SequenceId, Sequence>, // exactly one for now (owner decision); the map
                                                   // keeps the door open for several later
}

/// One imported file (or photo folder) inside media/.
pub struct MediaSource {
    pub id: MediaId,
    pub name: String,                  // shown in the media panel
    pub path: RelPath,                 // "media/clip.mp4": relative, checked to stay inside the folder
    pub imported_from: Option<String>, // original location, information only
    pub fingerprint: Fingerprint,      // size + quick hash (ADR 0004)
    pub kind: MediaKind,
    pub probe: Probe,                  // facts read at import time
}

pub enum MediaKind {
    Video,                 // may also have audio streams
    Audio,
    Image,                 // still: PNG, JPEG, ... (no duration of its own)
    AnimatedImage,         // GIF, animated WebP, APNG
    ImageSequence { frame_rate: FrameRate, count: u32 }, // photo folder, files in natural name order
}

pub struct Probe {
    pub duration: Option<Time>,   // None for still images
    pub video: Option<VideoInfo>, // width, height, rotation, time_base, nominal_rate, variable_rate,
                                  // pixel_format, bit_depth, hdr (the list ADR 0002 asks for)
    pub audio: Vec<AudioInfo>,    // one entry per audio stream: sample_rate, channels
}

/// One timeline.
pub struct Sequence {
    pub id: SequenceId,
    pub name: String,
    pub settings: SequenceSettings,  // width, height, frame_rate, sample_rate (48000), background
    pub video_tracks: Vec<Track>,    // index 0 is V1 (the bottom layer), index 1 is V2, ...
    pub audio_tracks: Vec<Track>,    // index 0 is A1, ...
    pub clips: BTreeMap<ClipId, Clip>,             // all clips; each one says which track it's on
    pub transitions: BTreeMap<TransitionId, Transition>,
}

pub struct Track {
    pub id: TrackId,
    pub name: Option<String>, // None -> shown as "V1", "A2", ... from its position
    pub enabled: bool,        // false = hidden (video) or muted (audio)
    pub locked: bool,
}

pub struct Clip {
    pub id: ClipId,
    pub track: TrackId,
    pub start: Time,          // where the clip begins on the timeline
    pub duration: Time,       // how long it lasts on the timeline, always > 0
    pub link: Option<LinkId>, // same LinkId = video and its audio move and cut together
    pub content: ClipContent, // what the clip shows or plays
    pub timing: Timing,       // which part of the source, how fast
    pub fades: Fades,         // fade_in / fade_out lengths, default 0
    pub effects: Vec<Effect>, // empty for now; color, chroma key, ... later
}

/// What a clip shows. The variant must match its track kind (checked by validation).
pub enum ClipContent {
    Visual { media: MediaId, look: Look },            // video, image, GIF, sticker, photo sequence
    Audio  { media: MediaId, stream: u32, mix: Mix }, // one audio stream of a media file
    Text   { text: TextSpec, look: Look },            // meme text and titles: no media file
}

/// Visual properties. Each field defaults to "no change" and is left out of the file while default.
pub struct Look {
    pub transform: Transform,  // position, scale, rotation in degrees
    pub crop: Crop,            // fractions of the picture cut off each edge
    pub flip_h: bool,
    pub flip_v: bool,
    pub opacity: f32,          // 1.0 = fully visible
    pub animation: Option<AnimationPreset>, // ZoomIn, KenBurns { .. }, SlideIn { .. }, Shake
}

pub struct Mix {
    pub volume: f32, // linear gain, 1.0 = unchanged
    pub muted: bool,
}

/// How timeline time maps to source time.
pub enum Timing {
    /// Play the source starting at `source_in`, at `speed`, optionally repeating.
    Play { source_in: Time, speed: Speed, repeat: Option<Repeat> },
    /// Show one moment of the source for the whole clip (freeze frame).
    Freeze { at: Time },
}

pub struct Speed {
    pub rate: Rational, // 1 = normal, 2 = twice as fast, 1/2 = slow motion; always > 0
    pub reverse: bool,
}

pub struct Repeat {
    pub length: Time,     // the source span that repeats
    pub mode: RepeatMode, // Loop (A-B, A-B) or Boomerang (A-B-A)
}

/// A transition sits on the cut between two touching clips on the same track.
pub struct Transition {
    pub id: TransitionId,
    pub track: TrackId,
    pub left: ClipId,
    pub right: ClipId,
    pub kind: TransitionKind, // CrossFade, DipToBlack, Wipe { .. }, ...
    pub duration: Time,       // centred on the cut
}

/// Later effects are new variants. Written as { "type": "...", ... } in the file.
pub enum Effect { /* ColorAdjust { .. }, ChromaKey { .. }, ... */ }
```

All of these derive `Clone`, `Debug`, `PartialEq`, `Serialize` and `Deserialize`. `PartialEq` (comparing two
values for equality) is what the undo system uses to find out what changed (ADR 0006). Where the in-memory shape
and the file shape differ (clips are a map in memory, a sorted list in the file), a small serde helper module does
the conversion.

### 5. Linked clips (video + audio)

- Adding a phone video to the timeline creates **two clips**: a `Visual` clip on a video track and an `Audio`
  clip on an audio track, with the same `start`, `duration`, `timing` and a new shared `LinkId`. A file without
  audio (GIF, image) creates one clip and no link.
- Every editing command treats the **link group** (all clips with the same `LinkId`) as one unit: move, trim,
  split, delete, speed change.
- **Detach audio** removes the `LinkId` from both clips. Nothing else changes, so the audio stays exactly where it
  was and is now an ordinary clip on its audio track.
- **Delete just the audio** (select the audio part, press Delete): the audio clip goes away. A link group with
  only one member left has its `LinkId` cleared automatically.
- **Mute** sets `Mix::muted` on the audio clip. The link stays.
- Splitting a linked group gives the new right-hand parts a new shared `LinkId`, so each half stays linked.

### 6. Gaps exist implicitly

Nothing in the data says "gap". A gap is any stretch of a track between `0` and the first clip, or between the end
of one clip and the start of the next. A function computes them:

```rust
impl Sequence {
    /// Empty time ranges on a track, in time order. Computed, never stored.
    pub fn gaps(&self, track: TrackId) -> Vec<TimeRange> { /* walk clips sorted by start */ }
}
```

What the gap-related edits do:

| Edit | Effect on the model |
|---|---|
| Delete clip | Removes the clip (and its link partners). Nothing moves, so a gap appears |
| Delete gap (command `CloseGap`) | Shifts every clip on that track that starts after the gap left by the gap's length. Link partners on other tracks shift with them. If a full shift would make a partner overlap something on its own track, the shift is **reduced to the largest amount that fits**. The gap gets smaller instead of disappearing, and a short notice says so ("Gap shortened to 1.2 s: A1 is in the way"). If nothing fits at all, nothing changes and the notice says why |
| Close all gaps on track (`CloseAllGaps`) | The same, for every gap on the track, from left to right, with one notice summarising any gaps that could only be shortened |
| Split | Clip becomes two clips with no gap between them. The left part keeps its id, the right part gets a new one |
| Drop a clip onto other clips (overwrite) | See below |
| Move a clip by dragging (`Move`) | The whole link group moves by the same amount. Where it lands, it overwrites like a drop (below). The place it left becomes a gap. In the MVP clips stay on their own track; moving to another track comes with multi-track |
| Trim an edge by dragging (`Trim`) | Dragging the **In** edge changes `start`, `duration` and `source_in` together, so the picture inside the clip stays put. Dragging the **Out** edge changes `duration`. Limits: not before the start of the source, not past its end (still images have no end), at least one frame long, and **not into the neighbouring clip** (a trim stops at the neighbour's edge instead of overwriting it). Link partners are trimmed by the same amount |

**Snapping while dragging.** Positions always land on the sequence's frame grid. In addition, a dragged edge or
clip snaps to nearby clip edges (on any track), to the playhead and to 0 when it comes within a few pixels. A
toolbar toggle with a snap icon (tooltip "Snap to clip edges", **on by default**) switches this edge snapping
off; frame snapping always stays on. The toggle only affects where a *dragged* clip or edge lands. It never
moves other clips and never closes gaps, so the timeline stays non-magnetic. (The UI avoids the word "magnet"
for this reason.) The snapping maths is a pure function in `cts-core` (`snap(t, targets, tolerance)`), so it
can be tested without the UI.

**Overwrite.** When a clip (or a linked video + audio pair) is dropped so that it covers part of other clips, the
covered time range is removed from them on every track the dropped clips land on. A clip that is partly covered
is shortened. A clip that is covered in the middle is split, and the middle part removed. A clip that is fully
covered is deleted. Nothing outside the covered range moves, so this fits "not magnetic". If a clip that gets cut
is linked, its partners lose the same time range, so linked pairs stay in sync. As with Split, the right-hand
pieces of a middle cut get a new shared `LinkId`. (So dropping a video-only GIF onto
V1 also cuts the linked audio under it on A1. To keep that audio, detach it first.) Overwrite plus the clip
placement is one command, so it is one undo step.

**Sequence settings.** The first video added to an empty timeline sets the canvas size (a portrait phone video
gives 1080×1920) and the frame rate (its average rate snapped to the nearest standard rate, so a VFR phone clip
at 29.7 fps gives 30). They can be changed later in the right panel when nothing is selected. Changing the frame
rate snaps all video clip edges to the new grid, in one undoable step.

### 7. Rules the model always keeps (validation)

`Project::validate()` runs after every edit and after loading a file. An edit that would break a rule is refused
and leaves the project untouched.

1. Clips on the same track never overlap (a clip covers `[start, start + duration)`, so touching is fine).
2. `start ≥ 0` and `duration > 0`.
3. A clip's track exists, and its content fits the track: `Visual` and `Text` on video tracks, `Audio` on audio
   tracks.
4. Referenced media exists in `Project::media` (the *file* may be missing, see ADR 0004). A media clip doesn't
   read past the end of its source, unless it repeats or is a still image.
5. A `LinkId` is shared by at least two clips, each on a different track.
6. A transition's two clips are on its track and touch (`left.end == right.start`), and the transition is no
   longer than either clip.
7. Video clip edges lie on the sequence's frame grid. This is guaranteed by the editing commands rather than
   enforced on load, so that a hand-edited file with an off-grid value still opens. The value is snapped on the
   next edit of that clip.

### 8. The core contract with the media backend

```rust
impl Clip {
    /// Which moment of the source should be seen or heard at timeline time `t`?
    /// None if `t` is outside the clip. Handles speed, reverse, repeat and freeze.
    pub fn source_time_at(&self, t: Time) -> Option<Time>;
}
```

The renderer (preview and export alike) walks the output frame by frame on the sequence grid, asks each visible
clip for its source time, and the media layer returns the frame showing at that time (largest timestamp `≤ s`).
Because preview and export use the same function, they agree frame for frame.

ADR 0003 asks for two more pure queries, built on top of `source_time_at`:

```rust
impl Sequence {
    /// Everything visible or audible at `t`, bottom layer first: media id, stream, exact source time,
    /// and the clip's Look / Mix / fade values at that moment. Used by preview and export alike.
    pub fn active_at(&self, t: Time) -> Vec<ActiveItem>;
    /// The next clip start or end after `t` on any track, so the playback engine can prefetch.
    pub fn next_boundary_after(&self, t: Time) -> Option<Time>;
}
```

The model is plain owned data (no `Rc`, no `RefCell`, no raw pointers), so `Project` is automatically `Send + Sync`
and can be shared with the engine threads as an `Arc<Project>`. ADR 0006 adds the revision number ADR 0003 asks
for.

### 9. Adding features later without breaking files

- **New property on an existing thing** (for example `Look::blur`): add the field with
  `#[serde(default, skip_serializing_if = "is_default")]`, bump the schema version with a do-nothing migration
  (ADR 0004). Old files load because the field has a default. Files that don't use it don't change.
- **New kind of thing** (an effect, a transition kind, a clip content type, an animation preset): add an enum
  variant. Enums are written with a `"type"` field (`{"type": "chroma_key", ...}`).
- **Keyframes** (backlog): a property like `opacity: f32` later becomes `opacity: Animatable<f32>`, an enum of
  either a plain value or a list of keyframes, written untagged. A plain `1.0` in an old file still reads as
  "plain value", so old files don't even need a migration for this step.
- **Several sequences / nested sequences**: the file already holds `sequences` as a list. A clip that plays
  another sequence would be one more `ClipContent` variant.

## Consequences

**Good**

- Frame-accurate by construction: positions are exact integers, rounding happens only in the few conversions
  listed above, and preview and export share one mapping function.
- VFR phone videos need no special conversion step. The "largest timestamp `≤ s`" rule handles them.
- The MVP (one video track and its audio track) uses exactly these types. Multi-track is "more entries in
  `video_tracks`", not a new model.
- Detach audio is a one-field change, and so is moving a clip to another track. Both are easy to undo and to diff.
- The core crate builds and tests without a display, GPU or video files.

**Bad / costs**

- Ticks are big numbers in Rust. That's why the file shows seconds instead, which needs a custom serde
  implementation for `Time` (about 50 lines plus tests).
- A source with an unusual time base (one that doesn't divide the tick rate) gets its timestamps rounded to the
  nearest tick. This is harmless as long as every conversion uses the one shared function in `cts-media`, but
  that discipline has to be kept: a second, slightly different conversion somewhere would cause off-by-one-frame
  bugs. Had GStreamer been chosen, its nanosecond timestamps would always need rounding; with FFmpeg (ADR 0002)
  the common cases are exact.
- Clips in one map per sequence means "clips on V1 in order" is computed by filtering and sorting. That's fast for
  hundreds of clips. If it ever shows up in profiling, a cached per-track index can be added behind the same
  function.
- Random ids are less friendly than `1, 2, 3` when reading the file.
- Every enum and every default needs care in serde attributes. A wrong attribute is a file-format change, so the
  core crate needs round-trip tests (load, save, compare bytes) from the start.

## How this fits ADRs 0001–0003

This ADR was written in parallel with them and then checked against them:

- **FFmpeg** (ADR 0002) reports `pts` and `time_base` per frame and builds a per-file frame index. That is exactly
  what the conversion rule and the "largest timestamp `≤ s`" lookup above need.
- **Proxies keep the original frame timestamps** (`-fps_mode passthrough`, ADR 0002). Without that, preview from a
  proxy and export from the original could show different frames for VFR sources.
- ADR 0002 lists per-media metadata to keep: stream time base, duration, rotation, VFR flag, audio yes/no, pixel
  format / bit depth, HDR flag. The `Probe` struct holds all of these (the sketch above is shortened). The frame
  index itself is derived data in `cache/index/`, not part of the project. The owner's phone records 8-bit SDR,
  and HDR/10-bit support is in the backlog. The flags are still recorded so the app can say "not supported yet"
  instead of silently showing wrong colours.
- **Pull-mode rendering and immutable snapshots** (ADR 0003) are served by `source_time_at`, `active_at`,
  `next_boundary_after` and `Arc<Project>`.
- **Crate name** follows ADR 0003's workspace: `cts-core`, with `serde`, `serde_json`, `blake3`, `num-rational`,
  `rand` and `thiserror` as dependencies (ADR 0003's table has been updated to match).
- **Edit points**: ADR 0002 now also stores edit points as exact source times in ticks and finds the frame through
  the frame index. The two ADRs agree.
- **`cts-media` needs `Time`**: the shared pts→ticks function in `cts-media` returns `cts_core::Time`, so
  `cts-media` depends on `cts-core`. That's harmless, because `cts-core` has no UI or media dependencies. Its own
  `MediaInfo` type is converted into the core's `Probe` in `cts-engine`.

## Resolved (2026-12-01)

- **Delete gap when linked clips would collide:** close as much as fits and show a short notice (section 6).
  *(Orchestrator default, owner can override.)*
- **Dropping a clip onto another clip:** overwrite (section 6). *(Owner.)*
- **Overwrite also cuts the linked audio** under a dropped clip, so linked pairs stay in sync. *(Owner.)*
- **Move and trim by dragging** are in the MVP, with frame snapping and snapping to clip edges and the playhead
  (section 6). *(Owner.)* A trim stops at the neighbouring clip instead of overwriting it. *(Architect default,
  owner can override.)*
- **Timelines per project:** one for now. The model keeps `sequences` as a map so several stay possible later.
  *(Owner.)*
- **Default sequence settings:** taken from the first video added, changeable in the right panel when nothing is
  selected (section 6). *(Orchestrator default, owner can override.)*
- **HDR / 10-bit:** not needed now (the phone records 8-bit SDR). Moved to the backlog. The probe flags stay.
  *(Owner.)*

## Fact checks (2026-12-01)

- num-rational 0.4.2 (latest stable), `Rational64 = Ratio<i64>`, MIT OR Apache-2.0:
  [crates.io](https://crates.io/crates/num-rational), [docs.rs](https://docs.rs/num-rational/0.4.2/num_rational/)
- Premiere's 254,016,000,000 ticks per second:
  [Adobe Media Encoder UXP API, TickTime](https://developer.adobe.com/media-encoder/uxp/media-encoder-api/tick-time/),
  [Adobe community thread](https://community.adobe.com/t5/premiere-pro-discussions/inconsistency-in-audio-durations-frames-clip-posistioning-relative-to-the-30-frames/td-p/14304491)
- Divisibility of the tick rate by every frame rate, sample rate and timescale listed above was checked with a
  short script. Nanoseconds (10⁹) do not divide it.
- serde_json 1.0.154, blake3 1.8.9: [crates.io](https://crates.io/crates/serde_json),
  [crates.io](https://crates.io/crates/blake3)
