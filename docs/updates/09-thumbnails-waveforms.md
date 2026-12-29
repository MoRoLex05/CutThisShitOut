# 09 — Thumbnails and waveforms
**Branch:** step/09-thumbnails-waveforms (from `main` at 4bfea28) · **Date:** 2026-12-29

> **Status:** ready for your review. Bug review: no blockers left. `grumpy-senior`: **HAPPY** after two rounds.
> Full run: 689 passed, 0 failed, 29 opt-in tests ignored; clippy clean. Plan and details: `docs/design/step-09-thumbnails.md`.

## What happened
- Video clips on the timeline show a row of pictures, sound clips a waveform.
- The media browser shows cards with thumbnails (Ctrl+2) or the list as before (Ctrl+1), and remembers the choice. It
  now notices added, changed and removed files by itself.
- Pictures are made by a thread of its own at low priority (ADR 0003, amended). It pauses during playback, export and
  import. Without pictures everything works as before.
- They are kept in the project's `cache/` folder, and for the browser in `~/.cache/cutthisshitout/cards` (at most 200 MB;
  the clean-up only deletes files it recognises as its own). Both can be deleted at any time.

## Agent log
| Agent | Model | Task | Result |
|---|---|---|---|
| orchestrator | Opus | plan for the step | done |
| media-engineer | Opus | T1: making and storing pictures and waveforms | done; no dropped frames in playback while pictures are made; first picture after about 0.5 s, from the cache 1 ms |
| ui-builder | Sonnet | T2: connect to the app, draw on the timeline | done; redrawing 500 clips with pictures takes 0.3–1.4 ms on the UI side |
| ui-builder | Sonnet | T3: card view in the media browser | done; 5,000 files listed in about 0.4 s, longest block 28 ms; the folder is now watched for changes |
| reviewer (Opus override) | Opus | bug review of the whole step | no blockers; 2 should fix (clean-up could delete foreign files in the card cache folder, large desktop thumbnails could use about 1 GB), 8 nits |
| grumpy-senior | Opus | code quality of the whole step | round 1: NOT HAPPY, 7 should fix, 5 nits; round 2: HAPPY |
| implementer (Opus override) | Opus | fix the engine findings | done; the clean-up only deletes files it recognises as its own, index files are saved one at a time |
| implementer | Sonnet | fix the app findings | done; all 11 items, thumbnails from the desktop are scaled down, no file is missed while a folder loads |

## Known limits
- The waveform always shows a file's first sound track. The dragged box shows no pictures.
- The project's own media list has no small pictures.
- HDR videos probably look pale as thumbnails (not tested). Files dated before 1970 keep their icon.
- A view choice made in the last moment before quitting can be lost.
- Not tested: your own clips, real mouse and keyboard use, a hanging network drive, playback with sound meanwhile.

## Decisions needed from you
1. Two cards per row at the normal panel width: fine, or smaller cards so that three fit?
2. The waveform is fairly bright: fine, or quieter?
3. Still open from step 07: `Repeat::offset` in the file format without a version bump, and what Delete does with linked
   sound. Both were left as they are.

## Next step (proposal)
Speed, crop and rotate, and the 9:16 preset, on a new branch.
