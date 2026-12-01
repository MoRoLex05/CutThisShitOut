# 03 — Architecture
**Branch:** step/03-architecture · **Date:** 2026-12-01

## What happened
Two `architect` agents (Opus) researched in parallel. One covered the tech stack, the other the data side.
Their results were checked against each other, then against your answers. A `reviewer` went over everything,
and all findings were fixed. No app code yet: this step is only decisions and the build plan.

Six decision records (ADRs) are in `docs/adr/`, all with status **Proposed**. Merging this step accepts them.

| ADR | Decision in one line |
|---|---|
| [0001 UI toolkit](../adr/0001-ui-toolkit.md) | **GTK 4** via `gtk4-rs`, with our own dark CSS theme (no libadwaita look). Chosen because the alternatives (Slint, iced, egui) still can't receive files dragged from the file manager on Wayland, and GTK can show video frames efficiently. |
| [0002 Media backend](../adr/0002-media-backend.md) | **FFmpeg**: the `ffmpeg-next` library inside the app for reading and decoding (with VAAPI on your Intel GPU), and the `ffmpeg` program in the background for exports. Not GStreamer: it has no H.264/HEVC decoder installed on your machine. |
| [0003 Preview & playback](../adr/0003-preview-and-playback.md) | Decoding, audio and exports run on worker threads that talk to the UI by messages, so the UI never freezes. Audio is the master clock; late video frames are skipped. Preview and export use one shared render function, so what you see is what you export. |
| [0004 Project folder & file](../adr/0004-project-folder-and-file-format.md) | Project = folder in `~/Videos/CutThisShitOut/<name>/`, holding `project.ctso.json` (readable JSON) plus `media/`, `backups/`, `cache/`. Saved atomically, so a crash mid-save can't corrupt it. |
| [0005 Timeline data model](../adr/0005-timeline-data-model.md) | Time is an exact integer count of "ticks" (254,016,000,000 per second), which fits every common frame rate exactly, so no rounding drift. Gaps are just empty space. Video and its audio are two clips sharing a link. |
| [0006 Undo & autosave](../adr/0006-undo-and-autosave.md) | Every edit is a "command"; undo stores before/after of what changed. Always saved: 1 s after a change. MVP: undo within a session. Phase 2: undo history that survives restarts. |

The build plan is [`docs/design/mvp-plan.md`](../design/mvp-plan.md). It splits the work into 8 waves of tasks.
Each task names its agent and model, the files it touches, its contract and when it counts as done. Each wave
has an "Owner can try" line saying what you'll be able to see after that wave.

### Concepts worth knowing (for reading the ADRs)
- **ADR** (Architecture Decision Record): a short document per decision: the options, the trade-offs, and why
  one was picked. If something gets changed later, the reasoning is still there.
- **VAAPI**: the Linux interface for using the GPU's video hardware. Your HD 520 decodes 1080p H.264/HEVC at
  about 500 frames per second this way, almost without CPU (measured by the architect on your machine).
- **Proxy**: a small, easy-to-decode copy of a heavy video, used only for editing. Deferred, because your 1080p
  phone footage doesn't need it.
- **Crates**: Rust's packages. The app is split into four: `cts-core` (the timeline and editing, with no UI
  and no video code, so it's easy to test), `cts-media` (FFmpeg), `cts-engine` (playback, export), `cts-app` (GTK UI).

### Your decisions in this step
- **MVP scope:**
  - The MVP saves projects (folder plus autosave).
  - **Drag to move**, **trim** and **"fit under X MB"** (guaranteed, for MP4 and GIF) are in the MVP.
  - WebP stickers and proxies come in phase 2.
- **Import:**
  - Import asks **Copy or Link**, in a small bar inside the media panel.
  - Files are picked in an **in-app file browser**; there's no system file dialog.
- **Exports** always go to `~/Videos`.
- **Editing behaviour:**
  - Dropping onto a clip **overwrites** it, linked audio included.
  - **One timeline** per project.
- **Footage:** your phone records mostly 1080p, standard SDR. HDR/10-bit is in the backlog.

## Agent log
| Agent | Model | Task | Result |
|-------|-------|------|--------|
| architect (A) | Opus | ADRs 0001–0003: UI toolkit, media backend, preview; benchmarks on your laptop | done |
| architect (B) | Opus | ADRs 0004–0006: project file, data model, undo; then the MVP plan | done |
| (orchestrator) | Opus | aligned A and B (edit points, crate deps, job lanes, file naming), ran owner Q&A, catalog updates, new routing rule | done |
| architect (A + B) | Opus | worked in your answers and the review findings | done |
| reviewer | Sonnet | consistency review of all docs: 0 blockers, 8 should-fix, 11 nits | all fixed |
| reviewer | Sonnet | second pass on the rewritten MVP plan: 0 blockers, 7 should-fix, 8 nits | all fixed |
| architect (B) | Opus | applied the second-pass fixes | done |
| git-scribe | Haiku | suggested commit message | see checkpoint report |

**Routing lessons** (both now in `CLAUDE.md`):
- Risky code outside media/architecture (e.g. saving your project) had no Opus agent. It now goes to
  `implementer` with Opus as the model.
- "Borderline goes one tier up" was too vague, so agents applied it differently. Now exact: a score of 2 or 5
  moves up only if the risk is high (data loss, corrupt output) or it's media work.

## Decisions needed from you
Defaults the architects set, so confirm or change them:
1. **Trimming** stops at the neighbouring clip instead of overwriting it.
2. **Snapping** to clip edges and the playhead is **on by default** and can be switched off with a toolbar
   toggle "Snap to clip edges". It only affects dragging and never closes gaps. (A modifier key was avoided
   because Hyprland may grab modifier-drags.)
3. **"Fit under X MB" field** starts empty and is remembered per project. Want quick-pick buttons (e.g. 8 / 10 / 25 MB)?
4. Size-target order: lower quality/colours first, then frame rate, then resolution. Here 1 MB = 1,000,000 bytes.
5. The in-app browser shows Home, Videos, Pictures, Downloads and the project. Other drives only via drag & drop.

Before step 04 (the first code):
- `sudo pacman -S clang` (needed to build the FFmpeg bindings)
- Put 3–5 typical files in `~/Videos/cts-samples/` for the first tests: phone clips plus one GIF and one WebP

## Next step (proposal)
**Step 04: Wave 0.** The workspace scaffold (`file-ops`, Haiku), plus three short experiments by `media-engineer`
(Opus): decode and show a frame of your real phone clips, keep audio and video in sync, and generate a proxy.
The experiments check the riskiest assumptions before the real build starts.
