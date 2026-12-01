# 02 — Question catalog
**Branch:** step/02-question-catalog · **Date:** 2026-12-01

## What happened
- Interviewed you in 8 rounds (vision, footage and output, tech and look, editing model, text/effects/audio,
  automation, performance and files, export and basics). Your hardware was detected automatically instead of asked.
- All answers are in **`docs/QUESTION_CATALOG.md`**. That file is now the requirements document every agent reads first.
  It also contains a rough roadmap, the **backlog** (zip import, subtitles, color, smart features, …) and the
  open technical questions for the next step.
- Added the **GPL-3.0-or-later** license (`LICENSE`) and a license section in the README.
- **Branching note:** `main` doesn't contain step 01 yet, so this branch was created **on top of
  `step/01-agent-setup`**. If you merge step 01 first, a PR for this branch shows only the step 02 changes.

### The key decisions in one breath
A Rust, Linux-only, Clipchamp-style editor with no nested menus. Classic V/A tracks that are **not magnetic**
(gaps stay until you close them). Audio is linked to its clip and detaches in one click. Speed, crop/aspect,
fades, meme text and stickers. Auto proxies for your HD 520. A self-contained project folder with autosave and
persistent undo. Export presets for GIF, WebP and MP4 with a "fit under X MB" option. The MVP is a single-track cutter.

## Agent log
| Agent | Model | Task | Result |
|-------|-------|------|--------|
| (orchestrator) | Opus | ran the 8 interview rounds, wrote QUESTION_CATALOG.md and this note | done |
| file-ops | Haiku | copy GPL-3.0 text to LICENSE, add README license section | done, verified byte-identical to system copy |
| git-scribe | Haiku | draft suggested commit message | done |

## Decisions needed from you
- Read `docs/QUESTION_CATALOG.md` and check that each answer matches what you meant. Anything that's off can still
  be changed now, cheaply.

## Next step (proposal)
**Step 03: architecture.** The `architect` agent (Opus) answers the open technical questions: the UI toolkit for a
custom Clipchamp look in Rust, FFmpeg vs GStreamer, how the video preview is drawn, and the project file format.
Each decision gets an ADR in `docs/adr/`, written so you can follow the reasoning, plus a task breakdown for the
MVP. No app code yet. You review the decisions before anything gets built.
