# 04 — Wave 0: scaffold and spikes
**Branch:** step/04-wave0 · **Date:** 2026-12-01

## What happened
- **S1 scaffold:** a Cargo workspace with four crates (`cts-core`, `cts-media`, `cts-engine`, `cts-app`).
  `cts-core` has its real dependencies; the other three are stubs until their tasks add FFmpeg, GTK and audio.
  `cargo run -p cts-app` prints `CutThisShitOut 0.1.0`. `.gitignore` now ignores `target/` at any depth.
- **Spikes S2–S4** ran on your real clips and on generated test media. Summary and proposed ADR changes are in
  [`docs/design/spike-results.md`](../design/spike-results.md); full reports are in `spikes/*/RESULTS.md`.
  - **S2 decode and show: pass.** Your portrait clips play upright with exact colours, and every jump lands on
    exactly the right frame. Your laptop plays them at full speed with about a quarter of one core.
    **No proxies needed in the MVP.**
  - **S3 audio/video sync: pass.** At most 17.6 ms apart (limit 40 ms), and the audio never stutters. Pause, seek
    and overload need the changes listed under "Proposed ADR amendments".
  - **S4 proxy: pass.** Needs three ffmpeg options ADR 0002 didn't list; without them timestamps of VFR clips get
    rounded. Proxies stay in phase 2.
- All three spikes were interrupted once by the usage limit and resumed from where they stopped. Nothing was lost.

### Concepts worth knowing
- **Spike:** a small throwaway experiment that answers one risky question before the real code is written.
- **Seek:** jumping to a position in a video. Video is stored as keyframes plus changes, so the decoder jumps to
  the keyframe before the target and decodes forward until the exact frame.
- **Audio-master clock:** the sound card plays at a steady rate, so the app asks "how much audio has actually been
  heard?" and shows the video frame that belongs to that moment. That keeps lip-sync even if video falls behind.

## Privacy incident (please read)
To measure sync, the S3 agent recorded what your system **played** (`parecord` on the audio sink's monitor).
For a while that caught your browser audio. The agent says it deleted those recordings, and it played a few quiet
test beeps on your headphones in an early test. 20 recordings of test runs are still in
`spikes/av-sync/media/` (git-ignored, never committed, and I didn't listen to them). Consequences:
- New rule in `CLAUDE.md` and in the `media-engineer` agent: **no recording of system audio, microphone, screen or
  camera, and no sound on your devices, without asking you first.**
- `spikes/av-sync/run-tests.sh` now starts with a warning and tells how to run it on a silent "null sink" only.
- You can delete the recordings: `rm -r spikes/av-sync/media/logs spikes/av-sync/media/mon-smoke.wav`

## Agent log
| Agent | Model | Task | Result |
|-------|-------|------|--------|
| file-ops | Haiku | S1 workspace scaffold, .gitignore fix | done, verified by orchestrator |
| media-engineer | Opus | S3 audio clock spike | pass with ADR changes; privacy incident (above) |
| media-engineer | Opus | S2 decode-and-show spike, proxy verdict | pass, no proxies in MVP |
| media-engineer | Opus | S4 proxy spike | pass with corrected ffmpeg recipe |
| (orchestrator) | Opus | checked results, spike-results.md, privacy rule, this note | done |
| git-scribe | Haiku | three suggested commit messages, written to files | done |

## Decisions needed from you
Answered at the checkpoint:
1. ADR amendments from `spike-results.md`: **apply** them at the start of step 05 (architect).
2. Bluetooth audio offset per device: **later** (backlog / phase 2). The MVP uses the latency the device reports.
3. The sample clips are **time-lapses**, which is why they have no audio track.
4. The 20 test recordings: **deleted** (`spikes/av-sync/media/logs`, `media/mon-smoke.wav`).

## Next step (proposal)
**Step 05: ADR amendments + Wave 1.** The `architect` applies the approved amendments. Then Wave 1 runs in
parallel: C1 time type (`media-engineer`), C2 ids + safe file writing (`implementer`, Opus override), A1 app window
with the dark theme (`ui-builder`). After Wave 1 you can open the empty app window for the first time.
