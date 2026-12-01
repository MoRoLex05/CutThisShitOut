# Question catalog: product decisions

The owner's answers to the cornerstone questions, asked in 8 rounds on 2026-12-01.
**These are the requirements.** Agents read this before designing or building anything.
If something isn't covered here, ask the owner. Don't guess.

Changing a decision: edit the answer here, add a line to the [change log](#change-log) at the bottom, and
note it in the step's update note.

---

## 0. Target machine (detected, not asked)

| Item     | Value                                                                   |
|----------|-------------------------------------------------------------------------|
| CPU      | Intel Core i5-6300U (Skylake, 2 cores / 4 threads)                      |
| GPU      | Intel HD Graphics 520, VAAPI: H.264 + 8-bit HEVC decode/encode, no AV1  |
| RAM      | 16 GB                                                                   |
| Desktop  | Wayland, Hyprland, 1920×1080                                            |

**Consequence:** everything must stay usable on a weak laptop. Hardware decoding where possible, proxies for
heavy footage, a light UI, and nothing that blocks the UI thread.

---

## 1. Vision and use

| Question | Answer |
|---|---|
| What gets edited? | Should be able to handle **everything** (gaming clips, talking head, tutorials, vertical short-form). **Current real use: time-lapses, and GIFs for memes and stickers.** |
| Core idea | A **lean all-rounder**. It should feel like **Microsoft Clipchamp** and **CyberLink PowerDirector**: capable of what a full editor does, but sleek and fast enough to throw a meme together in a minute. |
| Biggest pain points with existing Linux editors | 1. **Unintuitive, cluttered UI.** Kdenlive's submenus float over each other and a short montage feels like work. 2. **Codec/GPU limits.** 3. Lags with lots of footage. A perfectly smooth preview is *nice to have* (laptop), not a requirement. |
| MVP | **Single-track cutter**: open a clip, play and scrub, mark and remove parts, export. |

Must-have from the start of the full editor: **delete, mute or detach the audio of a clip** and edit it separately.

## 2. Footage and output

| Question | Answer |
|---|---|
| Sources | Phone videos (often variable frame rate, HEVC/H.264, portrait), downloaded clips and GIFs/WebPs/images, photo series |
| Time-lapse | **Both**: speed up long videos, *and* build videos from photo sequences |
| Output formats | **GIF**, **animated WebP / APNG** (stickers), **MP4 (H.264)** |
| Platforms | **Linux only** |

## 3. Tech and look

| Question | Answer |
|---|---|
| Language | **Rust** |
| UI style | **Clipchamp-style**, custom dark theme (layout below) |
| Owner's role | **Review and learn.** The owner reads every diff and wants to understand it, so update notes must explain non-obvious code and concepts in plain words. |

### UI layout and rules

```
+--+--------+------------------+--------+
|🎞| Media  |                  | Clip   |   left icon bar: Media, Text, Stickers/GIFs, Music, Transitions
|T | [clip] |     PREVIEW      | Speed  |   = "add stuff"
|⭐| [gif]  |   ▶ 00:12/00:40  | Volume |   right context panel = "edit what's selected"
|♫| +Import|                  | Fade   |   (changes with the selection, "More" folds open
|⇄|        |                  | ▸ More |    advanced options)
+--+--------+------------------+--------+
| ✂ Split  🗑 Delete  🔇 Detach audio  ↶ |   toolbar: the few actions used constantly
| V1 ▀▀▀▀▀▀▀▀▀▀|▀▀▀▀▀▀▀▀                  |
| A1 ▄▄▄▄▄▄▄▄▄▄|▄▄▄▄▄▄▄▄                  |
+---------------------------------------+
```

**UI rules (hard requirements):**
- **At most one level of popover. Never a menu inside a menu. No floating windows.**
- Right-click menus are short and flat.
- **Ctrl+K command palette** reaches every action by typing, so power features don't clutter the UI.
- Advanced options are collapsible sections inside the right panel, hidden by default.

## 4. Editing model

| Question | Answer |
|---|---|
| Gaps | **Not magnetic.** Deleting leaves the gap and clips stay where they were placed (this matters for multi-track work). Gaps get closed **on demand** via right-click: "Delete gap" and "Close all gaps on track". |
| Tracks (full version) | **Classic numbered tracks**: V1, V2, … and A1, A2, … (Kdenlive/Premiere style) |
| Input | **Mouse first, plus shortcuts** (Space play, S split, Delete, Ctrl+Z, …) |
| Clip audio | **Linked** to its video by default. **One click "Detach audio"** turns it into an independent clip to move, cut, mute or delete. |

## 5. Text, effects, audio

| Area | In scope | Backlog |
|---|---|---|
| Text | Meme text (top/bottom, bold with outline), styled titles (fonts, colors, shadow, simple in/out), emoji and sticker images (PNG/GIF/WebP overlays) | Subtitles/captions (.srt, auto-captions) |
| Visual | **Speed tools** (speed up/down, reverse, freeze frame, loop/boomerang), **crop/rotate/flip/aspect** (9:16, 1:1, 512×512, pan and zoom), **transitions and fades** | Color adjust/filters, green screen, background removal |
| Audio | **Basics plus music**: volume, mute, fade in/out, detach, waveforms on the timeline, music and sound-effect tracks | Noise reduction, loudness normalize, ducking, full mixing |
| Animation | **Presets first** (zoom in, Ken Burns pan, slide in, shake) | Full keyframe editing |

## 6. Automation and smart features

| Question | Answer |
|---|---|
| Which smart features | **None for now**: all in the backlog |
| Where they run | **Local/offline only.** No cloud, no accounts, no uploads. |
| When | **After the core editor** is solid |

## 7. Performance and project files

| Question | Answer |
|---|---|
| Heavy footage | **Automatic proxies in the background** on import (small, fast-to-decode copies). Export always uses the originals. A badge shows progress. |
| Media storage | **Self-contained project folder**: project file plus imported media copied in |
| Saving | **Autosave** every few seconds, plus **persistent undo history** that survives closing and reopening |
| Project file | **Human-readable text** (e.g. JSON or RON): diffable in git and repairable by hand |

## 8. Export and project basics

| Question | Answer |
|---|---|
| Export | **One-click presets** (Meme GIF, Sticker WebP 512px, MP4 1080p, 9:16 vertical) plus a **"fit under X MB"** target for Discord/WhatsApp limits; advanced settings fold open |
| Rendering | **Background export** with progress bar and queue; editing continues meanwhile |
| License | **GPL-3.0-or-later** |
| Install | **Own machine for now** (`cargo run` / simple install script); packaging later |

---

## Rough roadmap (derived; the architect refines it)

1. **MVP: single-track cutter.** Open a clip, play and scrub, split, delete (gap stays), close gap, export MP4/GIF.
2. **Core editor.** Project folder, autosave and persistent undo, multiple V/A tracks, detach audio, proxies,
   speed tools, crop/rotate/aspect, fades and transitions, meme text, titles, stickers, music tracks with waveforms,
   export presets, size target, background export, WebP/APNG.
3. **Polish.** Animation presets, command palette coverage, photo-sequence time-lapse.
4. **Backlog** (below), prioritized by the owner later.

## Backlog

| Item | Source |
|---|---|
| **Zip import**: selecting a .zip (e.g. phone videos exported from Google) extracts it into the project folder | Round 2 |
| Subtitles/captions: .srt import, caption track | Round 5 |
| Color adjust and filters | Round 5 |
| Green screen (chroma key), background removal | Round 5 |
| Full keyframe animation | Round 5 |
| Audio cleanup: noise reduction, normalize, ducking, full mixing | Round 5 |
| Time-lapse to target length ("make this 2 h clip 30 s long") | Round 6 |
| Perfect-loop finder for GIFs/stickers | Round 6 |
| Silence and scene detection as cut suggestions | Round 6 |
| Auto-captions with local Whisper | Round 6 |
| WebM with transparency (Telegram video stickers) | Round 2 (not selected) |
| Packaging: AUR, Flatpak, AppImage | Round 8 |
| Cross-platform (Windows/macOS) | Round 2 (not planned) |

## Open technical questions (for the architect, step 03)

- UI toolkit for a custom Clipchamp-style look in Rust: GTK4 with custom CSS, Slint, iced, egui, or Tauri
  with a web frontend. Must work well on Wayland/Hyprland and stay light on an HD 520.
- Media backend: FFmpeg libraries (via Rust bindings) vs GStreamer / GStreamer Editing Services.
- How to embed video preview efficiently (GPU textures, VAAPI zero-copy) in the chosen toolkit.
- Project file format details (JSON vs RON), schema versioning, how persistent undo is stored.
- Proxy format and cache location inside the project folder.

## Change log

| Date | Change |
|---|---|
| 2026-12-01 | Initial answers from the 8 interview rounds |
