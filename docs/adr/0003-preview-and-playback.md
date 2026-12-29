# ADR 0003: Preview and playback

**Status:** Accepted · **Date:** 2026-12-01 · **Deciders:** owner (merges), architect agent (proposes)
**Related:** [0001 UI toolkit](0001-ui-toolkit.md), [0002 media backend](0002-media-backend.md)

## In one paragraph

Decoding happens on **worker threads**, never on the UI thread. A **playback engine** thread decodes frames
(from the proxy when there is one, otherwise from the original, with VAAPI hardware decoding where possible),
keeps a small **frame cache**, and sends ready frames to the UI over a channel. The UI shows each frame as a GTK
texture uploaded from memory in **NV12** (the YUV format decoders produce), so the GPU does the colour conversion,
not the CPU. While playing, **the audio device is the clock**: video frames are shown when the audio says it is
their time, and late frames are skipped (by the decoder and by the display) rather than slowing everything down.
A true **zero-copy** path (handing the hardware decoder's GPU buffer straight to GTK as a dmabuf) is planned as a
later optimisation, because it is more complex and the measured cost without it is already acceptable (spike
S2: about a quarter of one core for a phone clip). Preview and export share one "render the frame at time t"
function, so what you see is what you export.

## Context

Requirements (`docs/QUESTION_CATALOG.md` sections 0, 1, 7):

- **The UI must never block.** A perfectly smooth preview is nice to have, not required.
- Play, pause, scrub (drag the playhead), step frame by frame, frame-accurate split.
- Phone videos (VFR, HEVC/H.264, portrait), GIF/WebP/images; automatic background proxies; export uses originals.
- Multi-track later (V1/V2…, A1/A2…), text, stickers, crop/rotate, fades and transitions.
- Weak laptop: 2 cores / 4 threads, HD 520 GPU with VAAPI for H.264 and 8-bit HEVC, 16 GB RAM. Hyprland (Wayland).

Decided elsewhere: GTK 4 (ADR 0001); FFmpeg via `ffmpeg-next` for decoding, `ffmpeg` CLI for proxies and
encoding (ADR 0002).

Words used below:

- **Frame clock:** GTK's per-display-refresh "tick" (usually 60 times a second). Code can run once per tick,
  which is the right moment to swap in the next video frame.
- **Texture upload:** copying an image from normal memory (RAM) to GPU memory so it can be drawn.
- **YUV / NV12:** decoders output pictures as brightness (Y) plus colour (UV) planes, with colour at quarter
  resolution. NV12 is the common layout. Screens need RGB, so somebody must convert; the GPU does it for free.
- **dmabuf and zero-copy:** with VAAPI the decoded picture already sits in GPU memory. A dmabuf is a handle to
  that buffer which GTK can display directly, so the picture is never copied to RAM and back.
- **Graphics offload:** GTK can hand such a buffer to the compositor (Hyprland) as its own layer
  ("subsurface") instead of drawing it itself.
- **Master clock / A/V sync:** audio and video must stay together. Audio cannot skip or wait without audible
  glitches, so the audio output decides what "now" is and video follows it.
- **Ring buffer:** a fixed-size queue between exactly one writer and one reader that needs no locks; the
  standard way to feed a real-time audio callback.
- **Compositing:** combining several layers (video tracks, text, stickers) into one picture.

### Facts checked (December 2026)

- GTK 4.24 is installed. `GdkMemoryTextureBuilder` accepts multi-plane YUV formats such as NV12
  (`G8_B8R8_420`) since GTK 4.20; `GdkDmabufTextureBuilder` and `GtkGraphicsOffload` exist since 4.14.
  Offload needs Wayland and dmabuf content, and is disabled by tricks like rounded video corners; with
  controls drawn over the video it still works but without direct scanout.
  Sources: [GTK MR 7914](https://gitlab.gnome.org/GNOME/gtk/-/merge_requests/7914),
  [Introducing graphics offload](https://blog.gtk.org/2023/11/15/introducing-graphics-offload/),
  [GdkDmabufTextureBuilder](https://docs.gtk.org/gdk4/class.DmabufTextureBuilder.html).
- Hyprland 0.57.2 is running. dmabuf buffers (`linux-dmabuf`) and subsurfaces are standard Wayland features
  that Hyprland implements; how well graphics offload behaves there is confirmed in the zero-copy spike, not
  relied on before.
- `cpal` 0.18.2 (Rust audio output): ALSA host by default (works through `pipewire-alsa`, installed), optional
  native `pipewire` and `pulseaudio` hosts. Licence Apache-2.0. Source: [docs.rs cpal 0.18.2](https://docs.rs/crate/cpal/0.18.2).
  Spike S3 measured all three on this laptop: the **PipeWire host** reports a steady latency, and its clock
  moved by at most ±0.04 ms per callback. The **ALSA host** reported a latency of 0 for the first callbacks,
  then a saw-tooth; its clock jumped by up to 29 ms and sometimes ran backwards. The **PulseAudio host** asked
  for a 2 s buffer and is unusable as is.
- `rtrb` 0.4.1 (lock-free single-producer/single-consumer ring buffer), `async-channel` 2.5.0.
- Benchmarks from ADR 0002: HEVC 1080p VAAPI decode ~480 frames/s; with copying frames to RAM ~200 frames/s at
  1.6 s CPU per 300 frames; a 540p proxy decodes at ~450 frames/s on one core in software.
  **Real phone footage costs more (spike S2):** per 1080p frame, copying from the GPU to RAM takes 7–9 ms of CPU
  and scaling down on the CPU another 4.5 ms; both cost more than decoding. Playing a phone clip at preview size
  with VAAPI still held 29.9 fps with 0 dropped frames at about 25–28 % of one core.

## Options considered

### 1. Getting frames onto the screen

**a) Convert to RGBA on the CPU, upload as a memory texture.** Decode → `swscale` to RGBA at preview size →
`gdk::MemoryTexture` → `gtk::Picture`.
- Pros: simplest, works for every source, one pixel format everywhere.
- Cons: colour conversion and scaling cost CPU on every frame; RGBA is 2.7× bigger than NV12 to upload.

**b) Upload NV12 as a memory texture; GPU converts colour.** Decode (VAAPI then copy to RAM, or software) →
optionally scale to preview size in NV12 → `gdk::MemoryTextureBuilder` with the NV12 format and the right colour
description (BT.601/BT.709, limited/full range) → `gtk::Picture`.
- Pros: no CPU colour conversion; smaller uploads; still simple, safe Rust.
- Cons: needs GTK ≥ 4.20 (we have 4.24); colour metadata must be passed correctly or colours look off;
  composited frames (several layers) are RGBA anyway and use path (a).

**c) Zero-copy dmabuf.** VAAPI frame → `av_hwframe_map` to a DRM PRIME descriptor (file descriptors, plane
offsets, strides, format modifier) → `gdk::DmabufTextureBuilder` → `gtk::Picture` inside `gtk::GraphicsOffload`.
- Pros: no copies at all; lowest CPU and power use for full-resolution hardware-decoded video.
- Cons: `unsafe` FFI and careful lifetime handling (the decoder's GPU buffer must stay alive until GTK releases
  the texture, and VAAPI's surface pool is small, so holding too many stalls the decoder); driver and compositor
  quirks; only usable when the frame is shown as is (one layer, no effects), because anything composited has to
  be in RAM. Little gain when previewing from proxies.

**d) GStreamer `gtk4paintablesink`.** Rejected with GStreamer in ADR 0002.

**e) Our own OpenGL or Vulkan drawing in a `GtkGLArea`.** Full control, but a lot of GPU code for the owner to
learn, for no gain over (b) and (c), which GTK already implements.

### 2. Audio output

**a) `cpal`** (low-level, cross-platform audio output; we write samples in a callback).
Pros: widely used, gives timing information per callback, ALSA works through PipeWire; can switch to its native
PipeWire host with a feature flag. Cons: low level, so we write mixing and the clock ourselves (we need to anyway).

**b) `rodio`** (higher level, built on cpal). Pros: plays sources easily. Cons: hides the sample position we need
as a master clock; mixing and seeking model does not fit an editor.

**c) `pipewire` crate directly / `libpulse-binding`.** Pros: native to the desktop sound server. Cons: more
complex, less documented APIs; Linux-specific details the owner must learn for no real gain over cpal.

### 3. Threading model

**a) Everything on the UI thread with async tasks.** Rejected: decoding is CPU work; the UI would stutter.

**b) A fixed set of long-lived worker threads with message passing** (each thread owns its data; they talk only
through channels; the only shared memory is the audio clock and the audio ring buffer).

**c) An async runtime (tokio) with a thread pool.** Powerful, but async Rust is a hard topic for a learner,
and decoding is blocking CPU work that doesn't fit async well.

### 4. Compositing (combining layers) for preview and export

**a) One CPU compositor shared by preview and export**, drawing into RGBA buffers with Cairo (2D drawing
library already shipped with GTK) and Pango for text; preview renders at preview size, export at full size.
**b) GPU compositing in GTK's renderer (GSK)** for preview, plus a different compositor for export: fast preview,
but two compositors that can disagree. **c) GPU compositor of our own (wgpu)** used for both: fast and
consistent, but a lot of GPU code and GTK interop work. **d) FFmpeg filter graphs** (overlay, drawtext, xfade)
for both: one engine, but graphs are rebuilt on every edit and are awkward for interactive seeking.

## Decision

### Frame display

- **Default: option 1b (NV12 memory textures)**, with **1a (RGBA)** for composited frames and formats that
  don't come as NV12. The preview widget is a `gtk::Picture` showing a paintable whose current texture the UI
  swaps on each frame-clock tick.
- **Colour:** SDR textures are tagged with the **sRGB transfer function** and keep the file's primaries, matrix
  and range. Reason (spike S2): with the file's own BT.709 transfer tag, GTK colour-manages the picture and lifts
  mid-tones (grey 125 shows as 137), so the preview would not match how the export looks in other players. With
  the sRGB tag, GTK's output matched the reference exactly.
- **Preview resolution:** frames are scaled (on the decode worker) to at most the widget's pixel size before
  they cross to the UI, so the UI never handles more pixels than it shows.
- **CPU budget:** with hardware decoding, the GPU→RAM copy (7–9 ms per 1080p frame) and CPU scaling (4.5 ms) cost
  more than decoding. **Scaling and rotating on the GPU** before the copy (FFmpeg's `scale_vaapi` and
  `transpose_vaapi` filters) cuts CPU per frame about 5x. It is optional: done in M2 if time allows, otherwise in
  the performance pass (Q4). It comes before zero-copy. Software-decoded frames keep CPU scaling and rotation.
- **Zero-copy (1c) is a later, optional optimisation**, built only after the MVP and only if measurements show
  the copy matters (expected case: H.264/HEVC originals without a proxy). It applies only to single-layer
  frames without effects, sits behind a setting, and falls back to 1b on any error. The preview must not round
  the video's corners (that would disable offload).

### Threads and messages

```
                 commands (async-channel)                       frames (async-channel)
  UI thread  ─────────────────────────────►  Playback engine  ─────────────────────────►  UI thread
  (GTK main   Play/Pause/Seek/Scrub/          thread: owns          Frame{generation, t,     shows on
   loop)      SetTimeline(Arc<Timeline>)      decoders + cache      texture data}            frame-clock tick
     │                                            │
     │                                            └─ audio commands ─► Audio thread ── rtrb ring ──► cpal callback
     │                                                                 (decode, mix,                (real-time;
     │                                                                  resample)                    advances clock)
     │        jobs (async-channel)
     └──────────────────────────────►  Job runner: 1 light-job thread (probe, frame index)
     │                                 + 1 I/O lane (media copies into the project)
     │                                 + 1 heavy-job slot (proxy or export, via ffmpeg CLI)
     │                                 ── progress/results (async-channel) ──► UI thread
     │        want(what is visible)
     └──────────────────────────────►  Pictures thread: thumbnails, waveform peaks (amended 2026-12-29)
                                       ── pixels/peaks (async-channel) ──► UI thread
```

- **UI thread:** owns the project state (ADRs 0004–0006) and widgets. It never decodes, never waits on a
  channel, never does file I/O larger than a small save. It sends commands and receives results in a
  `glib::MainContext::spawn_local` task.
- **Playback engine thread:** owns the open video decoders and the frame cache. It receives an immutable
  **timeline snapshot** (`Arc<Timeline>`, with a revision number) whenever the project changes.
  - Every seek gets a new **generation number**; frames carry it, and the UI drops frames from old generations.
  - **Scrub coalescing:** before acting, the engine drains its inbox and handles only the newest seek, so fast
    dragging never builds a backlog.
  - While playing it decodes a few frames ahead (about 4–8) into a bounded queue; a full queue makes it wait,
    which naturally limits CPU use.
  - **Late frames are dropped in the decoder**, not only in the display (see "Clock and A/V sync").
  - FFmpeg's own software-decoder threading is capped (2 threads) to leave room for the UI on 4 hardware threads.
- **Audio thread:** decodes the audio of active clips, applies volume/mute/fades, mixes, converts to the device
  format with `swresample`, and writes into an `rtrb` ring buffer. Each item in the ring carries the **seek
  generation** and the **media position** of its samples, so a seek can throw away old audio and the clock
  knows the exact position.
- **Audio output callback (cpal):** copies from the ring buffer to the device. It never allocates or locks; on
  underrun it outputs silence. It updates the **audio clock**.
- **Audio host:** cpal's **PipeWire host first** (cpal feature `pipewire`), the **ALSA host as fallback** when
  PipeWire can't be reached. The PulseAudio host is not used. The ALSA fallback needs guards against its
  unreliable latency report (listed in [`spikes/av-sync/RESULTS.md`](../../spikes/av-sync/RESULTS.md),
  "Recommendations", E3 item 2).
- **Job runner:** background work with progress messages. Light jobs (probe, frame index) on one thread; media
  copies on a separate I/O lane, so a 4 GB copy doesn't hold up probing; heavy jobs (proxy, export) one at a time in
  a separate slot, each driving an `ffmpeg` child process at lowered priority. Export pauses proxy generation. Every job can be cancelled.
- **Pictures thread** (amended 2026-12-29): thumbnails and waveform peaks, at low priority and in software. A new
  request replaces the old one. The app pauses it during playback, an export and an import's probe.
- **One channel library:** `async-channel` everywhere (workers use its blocking `recv_blocking`, the UI awaits),
  so the owner learns one API. The only shared memory is the audio clock (atomics) and the ring buffer.

### Clock and A/V sync

- **While playing with audio, the audio clock is the master.** The clock is "position of the sample now
  audible". After every buffer the callback records "media sample `pos` is audible at time `t`", where `t` is
  **cpal's own callback timestamp** (for PipeWire, the start of the audio cycle) plus the output latency cpal
  reports. Between callbacks the position is interpolated. Anchoring on cpal's timestamp instead of "when the
  callback happened to run" cut the clock's jumps from ±1.6 ms to ±0.04 ms (spike S3).
- **Output latency** is the latency the device reports: about 85 ms on HDMI, about 200 ms on Bluetooth
  headphones. A per-device audio offset setting (for devices that misreport their latency) is **deferred to
  phase 2** (owner decision); the MVP trusts the reported latency.
- **Without audio** (muted timeline, GIF-only project) the clock is GTK's frame-clock time since play started.
- **Presentation:** on each frame-clock tick the preview widget reads the clock for the time the frame will
  actually be on screen, **GTK's predicted presentation time** for that tick, not "now". It takes the newest
  queued frame whose time is ≤ that clock value, shows it and drops older ones. **Audio never waits for video.**
  Target: audio and video within ±1 frame (≈ 40 ms) on this laptop. Spike S3 measured at most 17.6 ms.
- **Never time video by the wall clock while audio plays.** The audio device's clock runs slightly fast or
  slow against the system clock (9–13 ppm here), so video timed by the wall clock would slowly drift away from
  the sound.
- **Late frames are dropped by the decoder, not only by the presenter.** The presenter can only choose among
  frames that are ready; when decoding or uploading is too slow, it has nothing newer to choose, and in spike S3
  video drifted 16 s behind the audio in 60 s. So the decoder drops a frame that would already be late when it
  is ready, and when it falls more than about 150 ms behind it skips frames that no other frame depends on
  (non-reference frames) until it has caught up. **Never during seek pre-roll:** the frames decoded on the way
  from the keyframe to a seek target are always decoded, or the wrong frame would be shown.
- **Pause:** the audio **fades out over 5 ms**; the clock freezes once the faded audio has been heard; then the
  audio stream is stopped. **Resume** starts the stream again and fades in, without a seek, so nothing is
  repeated or lost. A plain stream pause is not enough: in spike S3 it clicked and played part of the sound
  twice. Pause takes effect about one device latency after the key press (≈ 100 ms on HDMI, ≈ 250 ms on
  Bluetooth), because the audio already queued in the device has to play out first.
- **Seek:** the old audio fades out over 5 ms and the rest of the old generation still in the ring is
  discarded. The new audio starts only when **at least 2 buffers** of it are queued (starting earlier left a gap
  in S3), and fades in. The clock holds at the seek target until the new audio is audible, so the target frame
  shows at once and the motion starts in sync with the sound.
- **Scrubbing is silent** (decided); audio scrubbing is in the backlog.
- **When the laptop can't keep up, video frames are skipped and audio stays smooth** (decided). Playback never
  slows down to show every frame. Frame-by-frame stepping (arrow keys) always shows every frame.
- **Speed tools** (later): the clock runs in timeline time; the audio thread time-stretches with FFmpeg's
  `atempo` filter (pitch kept) so preview and export use the same algorithm.

### Frame cache

- An **in-memory LRU cache** (least recently used frames are evicted first) of decoded, preview-sized frames,
  keyed by `(media id, source PTS, quality: proxy|original, size)`. Budget: 512 MB by default (a 540p NV12 frame
  is ~0.8 MB, so several hundred frames). It makes back-and-forth scrubbing and frame stepping instant.
- Composited frames are not cached in the MVP; when they are, the key includes the timeline revision, and any
  edit invalidates them.
- Thumbnails and waveform peaks are separate, persistent caches on disk (locations in ADR 0004), loaded into small
  in-memory textures/arrays for the timeline widget.

### Proxies in playback

- For each source the engine opens the **best available** version: the proxy when it is ready, otherwise the
  original. Because proxy frame N is source frame N (same timestamps, ADR 0002), switching needs no time
  mapping; the cache key's `quality` field keeps proxy and original frames apart.
- When a proxy finishes, the job runner tells the engine, which switches at the next seek or clip boundary.
- **Automatic, with a small indicator and toggle** (decided): a small label button in a corner of the preview
  shows "Proxy" or "Original" for the frame on screen. Clicking it switches the preview between "automatic"
  (proxy when ready) and "always original"; it is a single toggle, no menu. The choice is a view setting, not an
  edit: it is not undoable and is stored in `cache/session.json` (see "Session state" below). Because the
  label is drawn over the video, graphics offload (later zero-copy path) runs in its "video below the window"
  mode, which still avoids copies.
- **Export never uses proxies.** Frame-accurate decisions (split points) always use the frame index of the
  original, never the proxy file.

### Session state (`cache/session.json`)

- **Content (canonical list):** view state only: the playhead position, the timeline zoom and scroll position,
  the proxy-vs-original toggle, the remembered import choice (copy or hard link) for this project, and the last
  "fit under X MB" value used for export.
- **When written:** on every change, debounced to about 1 s, and on close.
- **Never part of undo**, and **safe to delete**: without it the project opens with defaults (playhead at 0,
  default zoom, automatic proxies, import asks again, empty size field). Nothing in it affects the edit, and
  the size value only pre-fills the export panel.

### Compositing

- **MVP (single track): no compositing.** The frame at time t is the decoded frame of the clip under the
  playhead, scaled to fit, or black in a gap.
- **Principle for later:** preview and export call the **same** `render_frame(timeline, t, size)` function;
  preview passes a small size and proxies, export passes the full size and originals.
- **Proposed direction:** option 4a, CPU compositing with Cairo + Pango into RGBA buffers. It is boring,
  already installed with GTK, and fast enough at preview size; export runs in the background where speed is
  less critical. This gets its own ADR before multi-track work starts, with a benchmark of a 3-layer 1080p frame.

### Module boundaries (Cargo workspace)

| Crate | Contains | May depend on |
|---|---|---|
| `cts-core` | project/timeline data model, edits, undo, time types, file format (ADRs 0004–0006) | serde, serde_json, blake3, num-rational, rand, thiserror (per ADRs 0004–0006); no GTK, no FFmpeg |
| `cts-media` | the only code that touches `ffmpeg-next`: probe, decode, seek, frame index, VAAPI, the shared pts→ticks conversion | cts-core (for `Time`), ffmpeg-next, thiserror |
| `cts-engine` | playback engine, audio output, render_frame, job runner, proxy and export jobs | cts-core, cts-media, cpal (with its `pipewire` feature), rtrb, async-channel |
| `cts-app` | GTK UI, widgets, theme, command palette | everything above, gtk4 |

The boundaries make the rules checkable by the compiler: the data model cannot accidentally use GTK, and only
one crate contains FFmpeg FFI.

## Consequences

Good:
- The UI thread only swaps textures and handles input, so it stays responsive even when decoding is slow.
- Simple first version (memory textures, safe Rust) with a clear upgrade path to zero-copy.
- One clock rule (audio leads, video follows, late frames skipped) is easy to explain and to test.
- Preview and export share decoding and rendering code, so they match.

Bad, and what we do about it:
- **Every displayed frame is copied once to RAM and once to the GPU** until zero-copy lands. With 1080p phone
  originals (no proxies in the MVP) playback costs about 25–28 % of one core at 30 fps (spike S2), mostly for
  the copy and the CPU scaling. Acceptable since smooth preview is nice to have; GPU scaling (see "Frame
  display") cuts it about 5x if needed.
- **Colour correctness** of NV12 textures depends on passing the right colour description to GTK. Spike S2
  found that the file's own BT.709 transfer tag makes GTK lift mid-tones; the sRGB transfer tag fixes it (see
  "Frame display").
- **The PipeWire audio host** builds against libpipewire (installed) and needs clang (already required by
  ADR 0002).
- **Pause and seek take effect about one device latency later** (≈ 100 ms on HDMI, ≈ 250 ms on Bluetooth).
  That keeps picture and sound together, but the owner may notice it, especially on Bluetooth.
- **Multi-threading bugs** (stale frames, races) are the classic risk. Mitigation: no shared mutable state
  besides the audio clock and ring buffer; generation numbers for seeks; each thread owns its data.
- **2 cores are tight** when playing while a proxy or export runs. Mitigation: low priority for heavy jobs,
  bounded queues, decoder thread cap. Playback may drop frames during background work; that's by design.

Requirements this puts on the data model (ADRs 0004–0006):
- **Immutable snapshots:** the timeline must be cheap to clone or share (`Arc<Timeline>`), `Send + Sync`, and
  carry a **revision number** that changes on every edit.
- **A pure query** "what is active at timeline time t": for each visible video layer and audible audio clip,
  the media ID, stream, exact source time (including speed, reverse, freeze), and the clip's properties
  (transform, opacity, volume, fades). Plus "next clip boundary after t" for prefetching. Both are plain
  functions in `cts-core` so preview and export use the same logic, and both are unit-testable.
- **Exact time arithmetic** (integers/rationals; see ADR 0002) so the source frame chosen for time t is
  deterministic, including for VFR sources and speed changes.
- **Project output settings** in the model: canvas size and aspect (for example 1080×1920 for 9:16) and a
  timeline frame rate, which defines the playhead's frame grid and the export frame rate.
- **Per-clip audio properties** (volume, mute, fade in/out, linked/detached) as data the audio thread can read
  from the snapshot.
- **One timeline per project** (owner, 2026-12-01): the engine holds exactly one timeline snapshot; no
  timeline IDs are needed in playback messages.
- Nothing playback-related (playhead position, cache contents, proxy readiness, the proxy/original toggle) goes
  into undo history.
  Whether the playhead position is saved in the project is the data-model ADR's call.

## Follow-up work (first spikes, before MVP features)

These validate the riskiest assumptions; each is small and can run in parallel. Suggested agent: `media-engineer`.
Spikes 1–3 ran in Wave 0 and passed; results in [`docs/design/spike-results.md`](../design/spike-results.md).
(The owner's phone turned out to record H.264, not HEVC; HEVC was tested on a generated clip.)

1. **Decode-and-show spike:** open a real phone clip (HEVC, VFR, portrait) with `ffmpeg-next`, VAAPI decode,
   NV12 memory texture in a `gtk::Picture`. Done when: the clip plays upright with correct colours, CPU use is
   reported, and seeking to 20 random frames returns exactly the frames `ffprobe` lists at those timestamps.
2. **Audio clock spike:** play a generated A/V sync test clip (flash + beep every second) with cpal and the
   frame-clock presentation rule. Done when: measured offset stays within ±40 ms for 60 s, and pause/seek
   don't glitch.
3. **Proxy spike:** generate GPU proxies for a portrait 8-bit SDR phone clip (the owner's real footage), plus
   one 10-bit HEVC file only to check the software fallback runs (no tone mapping; HDR is backlog).
   Done when: proxy frame count and timestamps equal the source's, and the portrait proxy displays upright.
4. **Later, after MVP: zero-copy spike** (dmabuf + graphics offload on Hyprland), with a CPU comparison against 1b.

## Resolved (2026-12-01)

Orchestrator defaults written in as decided; the owner can override any of them.

1. **Audio while scrubbing:** silent in the MVP. Audio scrubbing goes to the backlog.
2. **Proxy vs original:** automatic, with a small "Proxy / Original" indicator and toggle in a corner of the
   preview (no menu). See "Proxies in playback".
3. **Can't keep up:** skip video frames, keep audio smooth.
4. **HDR:** the owner's phone records 8-bit SDR; 10-bit/HDR handling is backlog (ADR 0002). The spikes test the
   8-bit SDR path.
5. **One timeline per project** for now.
6. **Per-device audio offset** (for Bluetooth headphones): later, phase 2 (owner, step-04 checkpoint). The MVP
   uses the latency the device reports.

## Amendments (2026-12-02, after Wave 0 spikes)

Approved by the owner at the step-04 checkpoint. Evidence: [`docs/design/spike-results.md`](../design/spike-results.md)
and the spike reports it links. The text above already includes these changes.

1. **Audio output:** cpal's PipeWire host first, ALSA as fallback; the clock is anchored on cpal's callback
   timestamp. Measured clock jitter ±0.04 ms, against up to 29 ms (and backward steps) with ALSA. The PulseAudio
   host is unusable.
2. **Pause:** fade out 5 ms, then stop the stream; resume = start + fade in. Replaces "freezes the clock and stops
   the audio stream", which clicked and repeated sound.
3. **Seek:** fade out, discard old audio, wait for 2 buffers of new audio, then fade in. Ring items carry the
   seek generation and the media position.
4. **Late frames:** the decoder drops frames that would be late, not only the presenter. Never skip frames during
   seek pre-roll.
5. **Presentation time:** pick the frame for GTK's predicted presentation time, not "now". Never time video by
   the wall clock while audio plays.
6. **Colour:** SDR preview textures use the sRGB transfer tag, keeping the file's primaries, matrix and range.
7. **CPU budget:** the GPU→RAM copy and CPU scaling cost more than decoding. GPU scaling and rotation
   (`scale_vaapi`, `transpose_vaapi`) is an optional optimisation for M2 or Q4, before zero-copy.

Also recorded: the per-device audio offset for Bluetooth is deferred to phase 2 (owner); the MVP uses the
device-reported latency.

## Amendment (2026-12-29, step 09)

**Thumbnails and waveforms have a thread of their own** (`cts_engine::pictures`) instead of using the light-job
thread. The text above already includes this. Reasons:

- Jobs are a queue in which everything gets done. Pictures follow what is visible, so a new request replaces the old
  one, and work that nobody looks at any more is cancelled.
- In the light lane, a long file would hold up imports.
- It has to pause during playback and exports; probing an import must not.

Design, file formats and measurements: [`docs/design/step-09-thumbnails.md`](../design/step-09-thumbnails.md), T1.
