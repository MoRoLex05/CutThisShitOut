# 07 — Finish the MVP (Waves 2–5)
**Branch:** step/06-wave2 (kept, because the tree already held uncommitted Wave 2 work) · **Date:** 2026-12-29

> **Status:** ready for your review. Full run on 2026-12-29: 633 passed, 0 failed, 24 opt-in tests ignored; clippy clean.

## What happened
All features of `docs/design/mvp-plan.md` were built in one run. The Rust-learning track was skipped at your request.
Nothing was committed.

## Agent log
| Agent | Model | Task | Result |
|---|---|---|---|
| implementer | Sonnet | C4 | done |
| media-engineer | Opus | C5 | done |
| implementer (Opus override) | Opus | C6, C7, C9 | done |
| implementer | Sonnet | C8, E1 | done |
| media-engineer | Opus | C10 | done; fixed off-grid cuts in `clear_range` and valid edits refused at odd speeds |
| media-engineer | Opus | E2, E3 | done; E2 fixed a packet memory leak and permanent loss of hardware decoding |
| media-engineer | Opus | X1–X4 | done |
| implementer (Opus override) | Opus | A4 | done; see the privacy note |
| ui-builder | Sonnet | A3, A5+A6, A8+A10, A9 | done |
| media-engineer | Opus | A7a+b | done |
| test-engineer | Sonnet | Q1, Q2 | done |
| test-engineer | Sonnet | Q3: end-to-end tests, acceptance checklist | done; 14 tests pass, no product bugs found |
| reviewer (Opus override) | Opus | review of core, media, engine | done; 1 real bug (files that don't start at time 0), 5 smaller findings |
| reviewer (Opus override) | Opus | review of the app | done; 7 small bugs reproduced, 7 nits |
| orchestrator | Opus | canvas limit of 16384 per side | done; core tests pass (322) |
| media-engineer | Opus | fix media and export findings | done: files not starting at time 0, leftover export folders, cancel, gray range |
| media-engineer | Opus | fix repeated/dropped frames in `.mkv` (found during the fixes) | done: a timestamp may be off by one tick of its time base (at most 1 ms), ADR 0002 |
| media-engineer | Opus | Q4 performance pass | done: numbers in `spike-results.md`; saved frame indexes are now reused (4.1 GB file: first picture after 0.11 s instead of 7.7 s) |
| reviewer (Opus override) | Opus | review of the late fixes, then of the "Keep mine" fix | 1 blocker: "Keep mine" could write backups without end and push out the real ones. Fixed by the orchestrator, checked again, approved |
| git-scribe | Haiku | commit messages | done |
| grumpy-senior | Opus | code quality review of the whole code base | NOT HAPPY: 10 should fix (1 small bug), 10 nits; list in `docs/design/code-quality-backlog.md` |
| implementer (Opus override) | Opus | fix app findings (1–10, 12, 14) | done; app tests pass (126), each fix has a regression test |

**Privacy note:** an early headless run by A4 used your desktop environment. A desktop portal started by itself, connected
to Hyprland/PipeWire and logged "screencopy init successful". There was no sign of a capture and nothing was left
running, but that run's log is gone, so this can't be confirmed independently. Later runs used an isolated environment.

## Decisions needed from you
1. `Repeat::offset` was added to the file format without a version bump (default 0, not written). Is that OK? ADR 0005 needs it.
2. Delete on linked audio removes only the audio; on video it removes both. ADR 0005 sections 5 and 6 conflict here.
3. Tight MP4 size limits: should the resolution drop earlier than ADR 0002 says?
4. BT.601 colours differ slightly between preview (converted) and export (not converted).
5. "Keep mine" overwrites only the version it has just backed up, and asks again if the file changed since. A tiny gap
   between the last check and the write remains.
6. Defaults taken: page-wise playhead follow; Ctrl+Plus/Minus and Page Up/Down zoom and scroll, no zoom-to-fit; Enter on
   a media item appends it at the end; closing a project keeps exports running, only quitting asks; undo cancels a
   running copy (no button); stills last 5 s; Space always plays/pauses.
7. ADR 0003 needs a note: a new audio ring buffer is made for each seek.
8. `docs/learn/06-rust-walkthrough.md` is left over from the learning track and in no suggested commit: keep or delete it.

## Known limits
- A hard kill leaves `cts-export-<pid>-<n>.tmp` in the output folder until the next export into that folder removes it.
  Folders left by older builds have no lock file and must be deleted by hand.
- Test projects saved before 2026-12-29 with `.ts`, late-starting `.mkv`/`.mp4` or MP3 files show those clips shifted by
  the file's start offset; import the files again.
- `.avi` files with H.264, or MPEG-4 with B-frames, are refused with a clear message (FFmpeg gives no timestamps there).
  Very low-bitrate `.mpg` files import, but can miss about one frame in eight.
- The first time the editor is drawn after installing (or after a graphics driver or GTK update), the window blocks for
  about 0.9 s, most likely while shaders are compiled. Everything else measured stayed under 100 ms.
- One damaged frame blocks an export.
- Hard cuts in loud sound can click.
- Software-decoded files scrub slowly until proxies exist (phase 2).
- The export queue is cramped at 720p.
- File lookups on the UI thread (import names, export job) can stall the window on a hanging network or USB drive, and
  the window can't be closed while saving hangs there.
- Quitting asks twice if the project folder was moved. In two rare cases (an outside change found only while closing) the
  app quits without saying that your version went to `backups/`; the backup is written.
- Not tested: real speakers or Bluetooth, a real display, real mouse/keyboard gestures, fractional scaling, your own
  clips.

## Next step (proposal)
1. You review and commit the MVP.
2. Code quality pass on a new branch: work through `docs/design/code-quality-backlog.md` until the verdict is HAPPY.
3. Your priorities, one feature at a time. Proposed order:
   1. Thumbnails on the timeline and in the browser, waveforms.
   2. Speed, crop, rotate and the 9:16 preset.
   3. An ADR for layering pictures and a second video track, then text and stickers.
   4. Fades and transitions (they use the same layering).
   5. Proxies for clips the graphics chip can't decode.
