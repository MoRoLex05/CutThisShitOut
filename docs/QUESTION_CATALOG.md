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

## 9. Follow-up decisions (step 03, after the architecture research)

| Question | Answer |
|---|---|
| Phone footage | **Standard 8-bit SDR.** HDR/10-bit goes to the backlog. |
| Does the MVP save? | **Yes**: project folder plus autosave. Undo that survives restarts comes in the next phase. |
| Import into the project folder | **Ask on import**: copy, or hard link (no extra disk space, same disk only). Asked in a small bar inside the media panel, not in a dialog. |
| Default export location | **Always `~/Videos`** |
| Dropping a clip onto another clip | **Overwrite** that part; nothing else moves |
| Timelines per project | **One for now** (several, e.g. a 9:16 version, possible later) |
| "Fit under X MB" | **Guaranteed**: re-encode until the file really is under the limit |
| File picking | **In-app file browser** in the left media panel (Home, Videos, Pictures, Downloads), drag from it to the timeline. No system file-chooser dialog. Drag & drop from the file manager still works. |

Defaults set by the orchestrator (change them if you disagree):
- New projects go to `~/Videos/CutThisShitOut/<name>/`.
- Scrubbing is silent in the MVP.
- Proxy vs original switches automatically, with a small toggle in the preview corner.
- When the laptop can't keep up, video frames get skipped and the audio stays smooth.
- "Delete gap" closes as much as fits if linked clips would collide, and shows a short notice.
- Timeline settings (size, fps) come from the first video added and can be changed in the right panel.
- Undo keeps 1000 steps.
- A "Duplicate project" action comes in phase 2.

---

## Rough roadmap

The detailed plan with tasks, agents and waves is [`design/mvp-plan.md`](design/mvp-plan.md). In short:

1. **MVP: single-track cutter.**
   - Editing: new project folder with autosave, the in-app browser for importing (asks Copy/Link), play and scrub,
     split, delete (the gap stays), delete gap / close all gaps, drag to move, trim edges, detach / mute audio,
     undo within a session.
   - Export: MP4 and GIF to `~/Videos` with presets and **"fit under X MB"**, running in the background.
2. **Core editor.** Persistent undo and crash recovery, multiple V/A tracks, moving clips between tracks, proxies
   (if needed), thumbnails and waveforms, speed tools, crop/rotate/aspect, fades and transitions, meme text, titles,
   stickers, music tracks, animated WebP/APNG, the 9:16 preset, the Ctrl+K command palette, "Duplicate project",
   browser grid with thumbnails, a per-device audio offset (for Bluetooth headphones; the MVP uses the latency
   the device reports).
3. **Polish.** Animation presets, photo-sequence time-lapse.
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
| HDR / 10-bit footage (software decode, tone mapping to SDR for H.264 export) | Step 03 |
| Audio while scrubbing | Step 03 |
| Several timelines per project (e.g. a 9:16 version of the same edit) | Step 03 |
| Cross-platform (Windows/macOS) | Round 2 (not planned) |

## Technical decisions (step 03)

The open technical questions from step 02 are answered in the ADRs (accepted when merged, marked "Accepted" on 2026-12-15):

| Topic | ADR |
|---|---|
| UI toolkit | [0001](adr/0001-ui-toolkit.md) |
| Media backend | [0002](adr/0002-media-backend.md) |
| Preview and playback | [0003](adr/0003-preview-and-playback.md) |
| Project folder and file format | [0004](adr/0004-project-folder-and-file-format.md) |
| Timeline data model | [0005](adr/0005-timeline-data-model.md) |
| Undo and autosave | [0006](adr/0006-undo-and-autosave.md) |

The MVP build plan is in [`design/mvp-plan.md`](design/mvp-plan.md).

## Change log

| Date | Change |
|---|---|
| 2026-12-01 | Initial answers from the 8 interview rounds |
| 2026-12-01 | Section 9 added: follow-up decisions from step 03 (MVP saves, ask on import, in-app file browser, exports to ~/Videos, overwrite on drop, guaranteed size target, HDR to backlog) |
| 2026-12-01 | MVP widened by the owner: drag to move, trim, and "fit under X MB" are in the MVP. Phone footage is mostly 1080p, so proxies are deferred. Overwriting linked audio on drop is OK. |
| 2026-12-02 | Wave 0 spike results applied to ADRs 0002/0003 and the MVP plan (owner-approved). The phone records H.264; the sample clips are time-lapses (no audio). Per-device audio offset for Bluetooth goes to phase 2. |
| 2026-12-15 | Step-05 checkpoint decisions: shortcuts N (snap), Ctrl+Shift+D (detach audio), Ctrl+E (export) accepted; the detach-audio icon becomes a custom "picture + sound offset" icon (video bar above a waveform bar, shifted apart) so it can't be confused with mute; greyed-out buttons stay visible until their wave; ADRs 0001–0006 marked Accepted; A/V sync for A7b is checked on the generated flash+beep clip (owner's clips are silent time-lapses, they are only checked for smooth playback); saving keeps the old file's permissions, and filesystems that can't flush folders don't fail a save. |
| 2026-12-29 | Priorities after the MVP: text and stickers; speed, crop and rotate; fades and transitions; thumbnails and waveforms; proxies. One feature at a time. The owner commits the MVP first. New agent `grumpy-senior` for strict code quality reviews, with fixes routed by difficulty. |
