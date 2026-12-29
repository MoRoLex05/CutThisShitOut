# 08 — Code quality pass
**Branch:** step/08-code-quality (from the MVP commit a0465a4) · **Date:** 2026-12-29

> **Status:** ready for your review. `grumpy-senior` is **HAPPY** after two rounds.
> Full run: 646 passed, 0 failed, 24 opt-in tests ignored; clippy clean.

## What happened
- 16 of the 20 findings are done. The code answers basic questions ("where does this clip end?") in one place, the shared
  editing helpers have their own file, the app's flows are split by topic, and the demo modes are gone.
- You can feel one change: "Close all gaps" no longer freezes the window for about a second on a large timeline.
- Two rare errors at the very ends of the timeline are fixed (a sound landing off its snapped place, a refused trim).
- Everything else should behave as before. The project file format is unchanged.
- Left open on purpose, in `docs/design/code-quality-backlog.md`: 3 and 4 (untangling the renderer, one colour module) are
  the first step of the text and stickers work; 17 and 19 have little value now.

## Agent log
| Agent | Model | Task | Result |
|---|---|---|---|
| file-ops | Haiku | 9, 10, 12, 13, 14, 16, 18, 20: demo modes and small clean-ups | done; two of the `as_f64` places left alone, because rounding could change |
| implementer | Sonnet | 11, 15: closing gaps without repeated work, playback state as an enum | done; "Close all gaps" with 500 linked pairs and 80 gaps: 1.2 s before, 0.04–0.09 s after (busy machine, rough) |
| implementer | Sonnet | 2: shared basic questions in the core model | done; 11 helper functions and about 40 inline copies deleted |
| implementer | Sonnet | 5: shared editing helpers get their own file, twins merged | done; same results as before on 20,000 random projects; found an old snapping bug |
| test-engineer | Sonnet | 8: one builder for test projects, one runner for generated clips | done; about 185 lines fewer, no test lost |
| implementer (Opus override) | Opus | fix: a moved clip can land about 1 ms from where it snapped (random test, seed 18658) | done; only possible at the very ends of the timeline; a similar trim error there fixed too; 200,000 random projects pass |
| implementer | Sonnet | 6, 7: import split into plan and apply, app event files split by topic | done; 4 new tests for import planning; the test wait limit is now 60 s |
| reviewer | Sonnet | bug review of the whole refactor | no accidental change in behaviour; 3 documentation nits, fixed |
| grumpy-senior | Opus | second look, plus the files not read the first time | HAPPY; 3 nits, fixed by the orchestrator |

## Decisions needed from you
Still open from step 07:
1. `Repeat::offset` in the project file format without a version bump: OK? Best settled before you make real projects.
2. Delete on linked sound: today, deleting the sound keeps the video, deleting the video removes both.

## Next step (proposal)
Thumbnails on the timeline and in the media browser, and waveforms, on a new branch.
