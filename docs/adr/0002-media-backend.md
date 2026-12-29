# ADR 0002: Media backend

**Status:** Accepted · **Date:** 2026-12-01 · **Deciders:** owner (merges), architect agent (proposes)
**Related:** [0001 UI toolkit](0001-ui-toolkit.md), [0003 preview and playback](0003-preview-and-playback.md)

## In one paragraph

We use **FFmpeg for everything media**, in two ways. **Inside the app** we link the FFmpeg libraries through the
**`ffmpeg-next`** crate to read files, decode video and audio (with VAAPI hardware decoding), seek to exact
frames, and make thumbnails and waveforms. **Outside the app** we run the **`ffmpeg` command-line program** as a
child process to make proxies and to encode exports (MP4, GIF, WebP, APNG). Our own code produces the final
frames and audio of an export and pipes them into `ffmpeg`, which does the encoding and file writing. This
"hybrid" keeps the hard, fiddly encoder code out of our codebase, makes export crashes harmless to the editor,
and gives the owner commands they can copy and run by hand. A "fit under X MB" export is **guaranteed**: the
file is measured and re-encoded at lower quality until it fits, or the export fails with a clear reason. GStreamer was rejected: on this machine it cannot
even decode H.264 or HEVC without extra packages, its editing layer (GES) is a small niche, and running two media
frameworks would mean the preview and the export could disagree.

## Context

Requirements (`docs/QUESTION_CATALOG.md` sections 0, 2, 7, 8):

- **Inputs:** phone videos (often **variable frame rate**, HEVC or H.264, portrait), downloaded clips, GIF,
  WebP (also animated), still images, photo sequences.
  - **The owner's phone records H.264**, not HEVC (checked in the Wave 0 spikes): H.264 High, 1080p, 8-bit,
    portrait (rotation 90), variable frame rate, a keyframe every second (1 s GOP), no B-frames. The sample clips
    are time-lapses, so they have no audio track. H.264 is the main path; 8-bit HEVC was checked on a generated
    clip and works too.
- **Editing:** frame-accurate cutting; detach/mute/delete audio; speed tools including reverse.
- **Outputs:** MP4 (H.264, using the GPU encoder where possible, software otherwise), GIF with a good palette,
  animated WebP and APNG, one-click presets, a **"fit under X MB"** size target that is **guaranteed** (owner,
  2026-12-01), **background export with a queue**. Exports always go to `~/Videos`.
- **Footage colour:** the owner's phone records standard **8-bit SDR**. HDR / 10-bit (tone mapping) is in the
  backlog, not the MVP.
- **Performance:** weak laptop (2 cores / 4 threads, Intel HD 520). Automatic background **proxies**.
  The UI never blocks.
- **Licence:** the app is GPL-3.0-or-later.
- **Owner:** Rust learner who reads every diff.

Words used below:

- **Codec:** the method used to compress video or audio (H.264, HEVC, AAC). **Encoder/decoder:** the code that
  compresses/decompresses. **Container:** the file format that holds the compressed streams (MP4, MKV).
  **Demuxing:** reading the compressed packets out of a container. **Muxing:** writing them into one.
- **VAAPI (Video Acceleration API):** the Linux interface for using the GPU's video hardware to decode and
  encode. On this laptop it handles H.264 and 8-bit HEVC.
- **VFR (variable frame rate):** the time between frames is not constant (phones do this). Frame N is not
  at `N / fps`; each frame carries its own timestamp.
- **PTS (presentation timestamp):** the time at which a frame should be shown, as an integer in the stream's
  **time base** (a fraction such as 1/600 or 1/90000 of a second).
- **Keyframe:** a frame that can be decoded on its own. Other frames depend on earlier ones, so seeking means
  "jump to the keyframe before the target, then decode forward to the target".
- **GOP (group of pictures):** the run of frames from one keyframe to the next.
- **Proxy:** a small, easy-to-decode copy of a source file, used only for preview.
- **FFI / bindings:** Rust code that calls a C library. **bindgen:** the tool that generates those bindings
  from C headers at build time; it needs **libclang**.

### Facts checked on this machine (December 2026)

- FFmpeg **9.1** is installed (libavcodec 63), built with `--enable-gpl --enable-version3`, libx264, libwebp,
  VAAPI. Available encoders include `h264_vaapi`, `hevc_vaapi`, `libx264`, `gif`, `apng`, `libwebp_anim`, `aac`.
- VAAPI works with the Intel iHD driver (`intel-media-driver` 26.3.5).
- Quick benchmark, 300 frames of synthetic 1080p (`testsrc2`; real phone footage is heavier):

  | Task | Wall time | CPU time |
  |---|---|---|
  | H.264 decode, VAAPI | 0.53 s | 0.31 s |
  | H.264 decode, software, 4 threads | 1.01 s | 2.80 s |
  | HEVC decode, VAAPI | 0.63 s | 0.30 s |
  | HEVC decode, VAAPI + copy frames to RAM | 1.45 s | 1.64 s |
  | HEVC decode, software | 1.68 s | 4.52 s |
  | H.264 encode, `h264_vaapi` | 2.62 s | 3.11 s |
  | H.264 encode, `libx264 -preset veryfast` | 5.45 s | 15.7 s |
  | Proxy 540p, decode + scale + encode all on GPU | 1.58 s | 0.68 s |
  | Decode that 540p proxy, software, 1 thread | 0.67 s | 0.71 s |

  Take-aways: hardware decode/encode leaves the CPU almost free; software HEVC eats the whole CPU; a GPU proxy
  is ~190 frames/s and proxies are trivial to decode.
- A proxy made with `-fps_mode passthrough` had **exactly the same list of frame timestamps** as its source
  (checked with `ffprobe`). **Correction (spike S4):** this only held because that clip's timestamps sat on a
  1/30 s grid. On a clip with irregular timestamps, `-fps_mode passthrough` alone got 599 of 600 timestamps
  wrong. The full recipe is under "Proxies" below.
- Animated WebP round-trip works (encode with `libwebp_anim`, decode all frames back). FFmpeg 9.0 added
  animated WebP decoding. Source: [Phoronix: FFmpeg 9.0 released](https://www.phoronix.com/news/FFmpeg-9.0-Released).
- **GStreamer 1.28.9 is installed but has no H.264 or HEVC decoder** (no `gst-libav`, no `gst-plugins-bad`
  with its `va` plugin). GES (`gst-editing-services`) is not installed.
- `clang` is **not** installed, and `ffmpeg-sys-next` needs it (bindgen) to build.

### Facts checked online (December 2026)

- **`ffmpeg-next` 9.1.0 / `ffmpeg-sys-next` 9.1.1** (2026-11-11). The bindings repo has commits "Add support
  for FFmpeg 9.0" (July 2026) and "Update for ffmpeg 9.1" (October 2026). The README states the crate is in
  **maintenance-only mode**: it is kept compiling against new FFmpeg releases and bugs get fixed, but new
  safe APIs mostly need outside contributions. Licence WTFPL (GPL-compatible). ~2.7 M downloads in 90 days.
  Sources: [crates.io ffmpeg-next](https://crates.io/crates/ffmpeg-next),
  [rust-ffmpeg README](https://github.com/zmwangx/rust-ffmpeg),
  [rust-ffmpeg-sys commits](https://github.com/zmwangx/rust-ffmpeg-sys/commits/master).
- **`ffmpeg-the-third`** 6.0.0 (FFmpeg 9.0), an actively developed fork of ffmpeg-next with a near-identical
  API. Source: [ffmpeg-the-third](https://github.com/shssoichiro/ffmpeg-the-third).
- **`rsmpeg`** 0.18.0 supports **FFmpeg up to 8.0** (released August 2025). It does not match the installed
  FFmpeg 9.1, so it would require building our own FFmpeg. Source: [docs.rs rsmpeg](https://docs.rs/crate/rsmpeg/latest).
- `gstreamer` crate 0.25.4 is healthy; `gstreamer-editing-services` crate has ~5 k downloads in 90 days.
- FFmpeg's VAAPI decode pattern (create a device, attach it to the decoder, pick the hardware pixel format,
  copy or map frames) is documented in FFmpeg's `hw_decode.c` example. ffmpeg-next has no safe wrapper for it,
  so we need a small amount of `unsafe` code. Source: [FFmpeg hw_decode.c](https://ffmpeg.org/doxygen/7.0/hw_decode_8c-example.html).

### Licensing

- The system FFmpeg is built with `--enable-gpl --enable-version3`, i.e. it is GPL-3.0. Linking it dynamically
  into a GPL-3.0-or-later program is allowed; so is running the `ffmpeg` program.
- libx264 is GPL-2.0-or-later, compatible with GPL-3.0-or-later.
- ffmpeg-next / ffmpeg-sys-next are WTFPL; GTK and GStreamer are LGPL; all compatible.
- H.264 and HEVC are patent-encumbered formats. For a personal, self-built tool this is not a practical
  concern; it becomes one only if the app is distributed widely (packaging is in the backlog).

## Options considered

### A. FFmpeg libraries only, in-process (via a Rust binding)

Everything (decode, seek, filter, encode, mux) through FFmpeg's C libraries called from Rust.

Pros:
- One framework, one process, full control; frames never leave our memory.
- Hardware decode → hardware encode without copies is possible.
- FFmpeg decodes every input on the list (including VFR phone video, GIF, animated WebP, APNG, image sequences).

Cons:
- **Encoding and muxing code is the most bug-prone part** of any media app (time bases, flushing encoders,
  interleaving audio and video, two-pass, hardware frame pools). It would be a lot of `unsafe`-adjacent code for
  the owner to read.
- A crash in an encoder takes down the editor with all open work.
- The Rust bindings are maintenance-only; anything they don't wrap (hardware frames, some filter options)
  needs raw FFI.

Which binding (if any FFmpeg library is used):

| Crate | Supports installed FFmpeg 9.1? | Status | Notes |
|---|---|---|---|
| `ffmpeg-next` 9.1 | yes | maintenance-only, but tracks every FFmpeg release promptly | most users, most examples |
| `ffmpeg-the-third` 6.0 | 9.0 headers (9.1 is the same major ABI, very likely fine) | active fork | almost the same API; fallback |
| `rsmpeg` 0.18 | no (up to 8.0) | active, nicer safe API incl. hardware contexts | would need our own FFmpeg build |

### B. GStreamer (gstreamer-rs), with or without GES

GStreamer is a pipeline framework: you connect elements (file source → demuxer → decoder → sink).
GES (GStreamer Editing Services) adds a timeline model on top (used by the Pitivi editor).

Pros:
- Playback with audio/video sync is built in; `gtk4paintablesink` (installed) shows video in GTK and accepts
  dmabuf for zero-copy.
- gstreamer-rs is an excellent, actively maintained binding.
- GES would give a ready-made multi-track timeline and rendering.

Cons:
- **On this machine GStreamer cannot decode H.264 or HEVC at all** without installing `gst-plugins-bad`
  (for the `va` decoders) or `gst-libav` (which is FFmpeg underneath anyway).
- **GES is niche** (tiny Rust user base, one main editor using it), and its data model would compete with ours
  (ADRs 0004–0006) instead of serving it.
- Frame-exact seeking and VFR handling go through layers of elements; when it misbehaves, debugging caps
  negotiation and pipeline state changes is hard, especially for a learner.
- GIF palette generation, animated WebP and size targeting are weaker or missing compared to FFmpeg's tools.
- Mixing GStreamer for preview and FFmpeg for export would give **two decoders that may disagree** on frame
  timing, which breaks "what you see is what you export".

### C. `ffmpeg` command-line program only (as a subprocess)

Every operation is an `ffmpeg`/`ffprobe` call (the approach of tools like LosslessCut).

Pros:
- Simplest code: building argument lists. The owner can copy any command and run it in a terminal.
- Crash isolation, easy cancel (kill the process), progress reporting built in (`-progress`).
- Full access to every FFmpeg feature, including two-pass encoding, `palettegen`/`paletteuse`, VAAPI.

Cons:
- **Interactive preview and scrubbing are poor:** every seek would start a process and decode from a keyframe,
  adding tens of milliseconds of startup and no reusable decoder state.
- Getting decoded frames back means piping raw pixels out of a process for every request.

### D. Hybrid: FFmpeg libraries for reading and decoding, `ffmpeg` CLI for proxies and encoding

Pros:
- In-process decoding gives fast seeking and scrubbing, a persistent decoder per clip, and direct access to
  VAAPI frames for the zero-copy display path (ADR 0003).
- The CLI does what it is best at: long-running batch jobs with complex encoder settings. Our side of the
  pipe is "write raw frames to stdin", which is easy to read and test.
- **One decoder for preview and export:** the export uses the same in-process decode and render code as the
  preview, so both show the same frames. Only the final compression step is in the subprocess.
- Export runs in a separate process, so an encoder crash or hang cannot lose the user's project; cancelling
  is "stop writing, kill the process, delete the temporary file".
- The ffmpeg CLI and libraries come from the same package, so their versions always match.

Cons:
- Two ways of talking to FFmpeg to learn (API calls and command lines).
- Export frames make one extra trip through system memory and a pipe (decode on GPU → copy to RAM → our
  renderer → pipe → upload to GPU → encode). On this hardware that still leaves plenty of headroom (see the
  benchmark: the VAAPI encoder alone ran at ~115 frames/s from raw input).
- Depends on the `ffmpeg` executable being present at runtime (fine for "own machine"; packaging must ship it).

## Decision

**Option D, the hybrid.**

1. **In-process: `ffmpeg-next` 9.1** (with `ffmpeg-sys-next`), linked dynamically to the system FFmpeg 9.1.
   Used for: probing files (streams, duration, rotation, frame rate, pixel format, HDR flags), demuxing,
   decoding video and audio, frame-accurate seeking, scaling and pixel-format conversion (`swscale`), audio
   resampling (`swresample`), thumbnails, waveform data, and building per-file frame indexes.
   - All FFmpeg calls live in **one crate (`cts-media`, see ADR 0003)** behind our own small Rust types (`MediaInfo`,
     `VideoDecoder`, `DecodedFrame`, `AudioDecoder`). Nothing outside it imports `ffmpeg_next`. This keeps the
     `unsafe` VAAPI code in one reviewed place and makes a later switch to `ffmpeg-the-third` (or another
     binding) a local change.
   - VAAPI decode for H.264 and 8-bit HEVC (and VP8/VP9/MPEG-2 if the driver offers them); automatic software
     fallback for everything else (10-bit HEVC, AV1, GIF, WebP, images). A 10-bit or HDR file still opens
     through the software fallback, but **no HDR→SDR tone mapping in the MVP** (backlog); the probe records an
     HDR flag so the UI can show a small "HDR: colours may look flat" note.
2. **Out of process: the `ffmpeg` CLI** for:
   - **Proxies:** one `ffmpeg` job per source, run in the background at low priority (see "Proxies" below).
   - **Export encoding and muxing:** our renderer (ADR 0003) writes raw frames to `ffmpeg`'s stdin; the audio
     mix is written first to a temporary WAV file and passed as a second input.
3. **GStreamer is not used.** The installed `gtk4paintablesink` is not needed.

### Frame-accurate seeking with VFR

- On import, a background job builds a **frame index** per video stream: the PTS of every frame and whether it
  is a keyframe. It comes from a packet-only scan (no decoding), so it is fast (1.2 s for a 505 MB phone clip),
  and it is cached on disk. The packet scan is the reference. The container's own index is only a shortcut: it
  lists decode times (DTS), which equal the PTS only when frames are not reordered (spike S2).
- An edit point stores an **exact source time** in ticks (ADR 0005), not a rounded frame number. The frame
  shown for it is **the source frame with the largest PTS ≤ that time**, looked up in the frame index. This
  always gives one exact frame, but avoids visible jumps at cuts in VFR clips that rounding to a PTS could
  cause. Seeking = seek to the nearest keyframe at or before that frame, then decode forward and drop frames
  until its PTS is reached. Spike S2 confirmed this: 20 random seeks per file landed on exactly the right frame,
  with hardware and software decoding.
- **Rounded timestamps** (amended 2026-12-29): a stored PTS is only accurate to one unit of its stream's time
  base (Matroska rounds to milliseconds: half a unit for the PTS, half for the start or cut it counts from), so
  "PTS ≤ that time" means **PTS ≤ that time + one time base unit, at most 1 ms**. The limit is for time bases of one unit per frame (AVI), which are coarse but exact. The rule lives in
  one place, `FrameIndex::frame_at`, which preview and export both use.
- **Duplicate timestamps** (two frames with the same PTS) really occur. Tie-break: among frames with the same
  PTS, **the last one in decode order** is "the frame at that time".
- **One conversion function only.** Every `pts × time_base → ticks` conversion goes through a single shared
  function in `cts-media`. Common time bases convert exactly; unusual ones are rounded, and that only stays
  consistent if nothing converts differently anywhere else.
- The index also tells the UI where frame boundaries are, so the playhead and the split tool snap to real frames
  even when frame spacing varies.
- Rotation metadata (portrait phone video) is read once and applied consistently, so frames always come out of
  the media layer upright, whether from the original or the proxy. The rotation belongs to the media item: a
  proxy carries the same rotation metadata as its source, so the same code turns both upright.
- **Animated WebP can't seek** in FFmpeg 9.1: the seek call reports success, but no frame comes out after it.
  The decoder reopens the file instead (cheap for small animations). Also, `ffprobe` reports animated WebP as
  `argb` while the decoder outputs `yuva420p`, so the pixel format is taken from the first decoded frame, not
  from the probe.

### Proxies

*When: phase 2. Spike S2 confirmed that the MVP preview doesn't need them: the GPU plays the owner's phone clips
at full speed with about a quarter of one core (see "Phasing" under Export).*

- **Format:** H.264 in MP4, shorter side 540 px, keyframe every 15 frames (cheap to seek), no B-frames, no audio
  (audio is decoded from the original, which is cheap).
- **Orientation:** the proxy keeps the source's **stored** orientation and **the same rotation metadata**. A
  portrait phone proxy is stored as 960×540 with "rotate 90" and shows as 540×960. The media layer applies the
  media item's rotation to frames from either file.
- **Timestamps kept exactly**, so proxy frame N == source frame N. `-fps_mode passthrough` alone is **not
  enough** (spike S4: 599 of 600 timestamps wrong on an irregular VFR clip). The required options are:
  `-noautorotate -fps_mode passthrough -enc_time_base:v demux -video_track_timescale <source timescale>
  -g 15 -bf 0 -an`. With them, every proxy in S4 had the same frame count and the same timestamp integers as its
  source.
- **Made on the GPU** where possible (VAAPI decode → `scale_vaapi` → `h264_vaapi`), falling back to
  `libx264 -preset ultrafast -tune fastdecode` for inputs the GPU can't decode. Measured: GPU ≈ 4 s, CPU fallback
  ≈ 15–18 s of work per minute of footage; about 20 MB per minute.
- Generated automatically after import, **one proxy job at a time**, with lowered CPU priority, and paused
  while an export is running. A badge in the media panel shows progress (parsed from `ffmpeg -progress`).
- **Only made when useful:** files the GPU (VAAPI) can't decode (for example 10-bit HEVC, AV1), files with long
  GOPs (keyframes far apart), or sources above 1080p. 8-bit H.264/HEVC up to 1080p, small clips, GIFs and images
  are used directly. While the GPU decodes the original, a proxy saves almost nothing (S4). (The exact
  thresholds are tunables, not an architecture decision.)
- Export **always** reads the originals.
- The full command lines and the implementation notes for phase 2 task P2 are in
  [`spikes/proxy/RESULTS.md`](../../spikes/proxy/RESULTS.md), sections 3 and 6.

### Export

| Target | How |
|---|---|
| **MP4 (H.264 + AAC)** | Frames piped to `ffmpeg` → `h264_vaapi` (upload with `hwupload`), fallback `libx264`. Audio: native `aac` encoder. `-movflags +faststart` so the file plays while downloading. |
| **GIF** | Render once to a short **lossless intermediate** file at the target size/fps, then `palettegen` + `paletteuse` (two steps, so frames are not all held in RAM). |
| **Animated WebP** | From the same intermediate, `libwebp_anim` with a quality setting (lossy) or lossless. |
| **APNG** | From the same intermediate, `apng` encoder; optional palette reduction to shrink it. |

- **Output location:** always `~/Videos` (the XDG Videos folder, created if missing). The folder is looked up
  **only in `cts-app`** with `glib::user_special_dir` (falling back to `~/Videos`) and handed to `cts-engine` as a
  plain `PathBuf`; core and engine do not depend on glib. File name from the project name and preset, with
  " (2)", " (3)" appended (same rule as ADR 0004) instead of overwriting an existing file. Per the catalog (section 9) exports **always** go there, so there is
  no folder picker in the export panel; one could be added later with the in-app browser (ADR 0001).
- **Background queue:** one export runs at a time; each export job holds its **own frozen copy of the
  timeline**, taken when it was queued, so later edits don't change it. Output is written to a temporary file
  and renamed on success, so a cancelled or failed export never leaves a broken file with the real name.
- **Phasing** (owner, 2026-12-01):
  - **MVP:** MP4 and GIF, **including the guaranteed "fit under X MB"** for both.
  - **Phase 2:** animated WebP (with its size target), APNG, and the **"9:16 vertical"** preset (catalog
    section 8). Proxies are also deferred: the owner's footage is mostly 1080p 8-bit SDR, which VAAPI decodes
    directly. Spike S2 confirmed that the preview doesn't need them.
- **"Fit under X MB" is a guarantee** (owner decision). The rule: **the file is only delivered if its measured
  size on disk is ≤ the limit.** Estimates choose the first attempt; the measurement decides.
  - **What "MB" means:** we count 1 MB = 1,000,000 bytes, the smaller of the two common meanings, so the file
    also fits limits that mean MiB (1,048,576 bytes). The UI shows the exact byte limit used.
  - **MP4:** first attempt uses a video bitrate computed from the budget (limit × 0.95 safety margin, minus the
    audio, minus ~2 % container overhead), with a capped maximum rate. If the file is too big, the bitrate is
    scaled down by `limit / actual × 0.95` and the export runs again. After 2 bitrate retries the ladder moves on:
    audio bitrate 128 → 96 → 64 kbit/s, then resolution one step down (shorter side 1080 → 720 → 540, so
    portrait video shrinks the same way), each followed by a new bitrate attempt. Each retry re-renders the timeline (no huge intermediate file for long videos); with a
    good first estimate retries are rare. With `libx264` two-pass mode is used for a tighter first hit.
  - **GIF / WebP / APNG** have no bitrate control. They are short, so we render the timeline **once** to a
    lossless intermediate and then search a **quality ladder** by encoding from it, which is fast:
    GIF: colours 256 → 128 → 64 and dithering, then frame rate (e.g. 30 → 20 → 15 → 12 → 10 fps), then size in
    ~15 % steps; WebP: quality 90 → 75 → 60 → 45 → 30, then frame rate, then size; APNG: palette reduction, then
    frame rate, then size. A binary search over the size step keeps the number of attempts small.
  - **Ladders only go down.** Every ladder (MP4 and GIF/WebP/APNG alike) starts at the preset's or the
    source's current value and only ever steps down: the frame rate is never raised above the preset's (Meme GIF
    is 15 fps, so its rungs are 15 → 12 → 10 fps), and the resolution is never scaled above the source's (a
    720p source starts at 720, not 1080).
  - **Fixed-size presets keep their size.** "Sticker WebP 512px" never shrinks below 512 px on its long side; only
    quality and frame rate go down.
  - **Floor reached:** if even the lowest rung is too big (for example a 2-minute GIF under 1 MB), the export
    fails with a clear message ("Can't fit 2:03 of GIF under 1 MB; try shortening it or exporting MP4") and
    **no file is delivered**. It never silently hands over a file that is over the limit.
  - **Visible:** the queue shows "attempt n" while searching and, at the end, the settings that were used
    (e.g. "fit 8 MB: 720p, 1.9 Mbit/s, 2 attempts").

## Consequences

Good:
- One decoder implementation serves preview, thumbnails, waveforms and export, so what you see is what you get.
- Hardware decoding keeps the CPU free for the UI; GPU proxies cost almost no CPU.
- The encoding side is readable as plain command lines; the owner can reproduce any export by hand.
- An encoder crash or hang cannot take the project with it.
- All inputs on the list are covered by FFmpeg 9.1, including animated WebP.

Bad, and what we do about it:
- **Build dependency: `clang` must be installed** (`sudo pacman -S clang`) because `ffmpeg-sys-next` generates
  its bindings with bindgen at build time. Decided; it is the first setup step for the code phase.
- **`ffmpeg-next` is maintenance-only.** Mitigation: it is only used inside the `cts-media` crate; the fork
  `ffmpeg-the-third` has almost the same API. Pin the version and upgrade deliberately when Arch updates FFmpeg
  (an FFmpeg major update on Arch can break the build until the crate catches up).
- **Some `unsafe` code** for VAAPI (device setup, `get_format` callback, frame transfer/mapping). Kept in one
  small file with comments explaining each step, modelled on FFmpeg's `hw_decode.c`.
- **Runtime dependency on the `ffmpeg` executable.** The app checks for it at start and shows a clear message.
- **10-bit / HDR HEVC** is not hardware-decodable on the HD 520. The owner's phone records 8-bit SDR, so this
  is an edge case: such files open through the software fallback (slow, proxies help) and are **not** tone
  mapped in the MVP, so their colours may look flat. Tone mapping is in the backlog.
- **The size guarantee costs time.** GIF/WebP need several encode passes (fast, from the intermediate); an MP4
  that misses the first time is rendered again. And a request can fail when the limit is impossible; that is
  intended, and the message says what to change.

Requirements this puts on the data model (ADRs 0004–0006):
- **Exact time, no floats in the file.** Source in/out points are exact source times in ticks (ADR 0005); the
  frame index maps them to one exact source frame. Timeline positions use an exact integer or
  rational unit, never floating-point seconds, or VFR cuts drift.
- **Per-media metadata** stored or cached: stream time base, duration, rotation, whether it is VFR, has audio,
  pixel format/bit depth, HDR flag. Derived from probing; can be re-probed.
- **Derived files** (proxies, frame indexes, thumbnails, waveform peaks) are keyed by media ID, **safe to delete**
  at any time, not part of undo history and not needed to open the project. ADR 0004 already places them:
  proxies in `proxies/<media-id>/540p.mp4` with a `540p.json` sidecar (source fingerprint plus the generator
  settings listed above), thumbnails in `cache/thumbs/<media-id>/`, waveform peaks in
  `cache/waveforms/<media-id>.peaks`, and frame indexes in the index folder ADR 0004 defines.
- **Proxy state is derived, not saved as project data** (or saved only as a hint); the app rebuilds it.
- **Linked audio:** a clip's audio is the same source file's audio stream with its own in/out points, so
  "detach audio" creates an audio clip referencing the same media ID and stream index.
- **Export jobs need a frozen, self-contained copy of the timeline** (cloneable, `Send`).

## Resolved (2026-12-01)

1. **HDR video:** the owner's phone records standard 8-bit SDR. HDR / 10-bit decoding with tone mapping moves to
   the backlog. 10-bit files may use the software fallback; no tone mapping in the MVP.
2. **`clang`** is accepted as a build dependency (`sudo pacman -S clang`).
3. **Size target:** guaranteed. Lower the quality and encode again until the measured file is under the limit;
   fail clearly if the lowest settings still don't fit. See "Fit under X MB" above.
4. **Export location:** always `~/Videos` (catalog section 9); existing files are never overwritten.

## Amendments (2026-12-02, after Wave 0 spikes)

Approved by the owner at the step-04 checkpoint. Evidence: [`docs/design/spike-results.md`](../design/spike-results.md)
and the spike reports it links. The text above already includes these changes.

1. **Context:** the owner's phone records H.264 (High, 1080p, 8-bit, 1 s GOP, no B-frames), not HEVC. The sample
   clips are time-lapses without audio.
2. **Proxy recipe:** `-fps_mode passthrough` alone is not enough. Required: `-noautorotate -fps_mode passthrough
   -enc_time_base:v demux -video_track_timescale <source> -g 15 -bf 0 -an`. Proxies keep the stored orientation
   plus the rotation metadata (stored 960×540 + "rotate 90", shown 540×960). The earlier "verified" note in
   "Facts checked on this machine" is corrected.
3. **Duplicate timestamps:** for "largest PTS ≤ t", the last frame in decode order wins. The packet scan is the
   reference for the frame index; the container index lists DTS.
4. **Animated WebP:** can't seek (reopen the file instead); take its pixel format from the first decoded frame,
   not from `ffprobe`.
5. **Proxy trigger:** files VAAPI can't decode, long GOPs, or sources above 1080p. Proxies stay in phase 2.
