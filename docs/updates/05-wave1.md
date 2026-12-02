# 05 — ADR amendments + Wave 1: foundations
**Branch:** step/05-wave1 · **Date:** 2026-12-02

## What happened
- **ADR amendments (approved at step 04) applied.** ADR 0002 (media backend) and ADR 0003 (preview and
  playback) now say what the spikes proved: H.264 phone clips, the corrected proxy recipe, the duplicate-timestamp
  tie-break, the PipeWire audio host, the pause/seek fade sequences, decoder-side frame dropping, the sRGB colour
  tag and the real CPU costs. `mvp-plan.md` points each later task (M1, M2, A7a, A7b, E2, E3) at the spike code it
  should port. The Bluetooth offset is recorded as phase 2 (new plan item P8). Each ADR ends with a dated
  "Amendments" section, so you can see what changed.
- **C1 time maths** (`crates/cts-core/src/time.rs`, a good first file to read). Times are whole "ticks"
  (254,016,000,000 per second), so every common frame rate and sample rate is exact. All risky products use
  128-bit maths, and overflow is an error, never a crash. Release builds of `cts-core` also keep overflow checks
  switched on. Times are written to the project file as readable seconds (`"2.5"`, `"1001/30000"`). 30 tests,
  including a million-frame round trip at 29.97 fps.
- **C2 ids and safe saving** (`id.rs`, `fs.rs`). Every clip, track etc. gets a 16-hex-digit id. `atomic_write`
  is the one helper every saved file goes through: write a temporary copy, flush it to disk, swap it in, flush the
  folder. If anything fails, the old file is untouched and no temporary file is left behind. 29 tests.
- **A1 the app window** (`crates/cts-app`). `cargo run -p cts-app` now opens the dark window: icon bar (only
  Media active), media panel, preview area, right panel, toolbar, timeline area. Snap is on by default with its own
  snap icon (not a magnet). Editing buttons are greyed out until wave 6 wires them. `--ui-demo` shows the in-window
  message bar used later for the Copy/Link question and other notices.

![Main window](img/05-main-window.png)
![Message bar demo](img/05-ui-demo.png)

The pictures were drawn by the app itself (`--render-png <file>`), not by screen capture.

### Review fixes
The reviewer found one real problem and two stale docs. All fixed by the orchestrator:
- `atomic_write` briefly gave the temporary copy default permissions (usually readable by everyone) before copying
  the old file's permissions. Now the permissions are set **before** any content is written.
- The CSS loads at GTK's USER priority, not APPLICATION as ADR 0001 said, because your own
  `~/.config/gtk-4.0/gtk.css` overrode our accent colour at APPLICATION priority. ADR 0001 now records this.
- ADR 0005 now states the tie rule C1 chose: an exact half rounds to the later tick or frame.
- Small: `--render-png` without a path now errors; disabled XDG folders (pointing at your home folder) fall back
  to `~/Videos` etc.

### Concepts worth knowing
- **Atomic write:** saving by writing a complete new copy and then swapping it in with one rename. A crash or power
  cut leaves either the old file or the new one, never half of each.
- **fsync:** asks the system to really put data on the disk, not just in memory. Done for the file and for its
  folder (the folder holds the name, so the rename itself must be flushed too).
- **CSS priority:** GTK combines styles from several sources; the highest priority wins. Ours must beat your
  desktop theme so the app always looks the same.

## Agent log
| Agent | Model | Task | Result |
|-------|-------|------|--------|
| architect | Opus | Apply approved ADR 0002/0003 amendments, plan pointers, catalog change log | done |
| media-engineer | Opus | C1 time and rationals, overflow-checks profile | done, 30 tests |
| implementer (Opus override) | Opus | C2 ids and `atomic_write` | done, 29 tests |
| ui-builder | Sonnet | A1 app shell, theme, paths, InlineBar, `--render-png` | done, no GTK warnings |
| reviewer | Sonnet | Review the whole step's diff | 1 real issue, 2 stale docs, nits |
| (orchestrator) | Opus | Review fixes, workspace checks, this note | done |
| git-scribe | Haiku | Suggested commit messages | done |

Checks: `cargo test --workspace` (61 tests) and `cargo clippy --workspace --all-targets -- -D warnings` pass;
`cargo fmt --all -- --check` is clean; `cts-core` depends on no GTK, FFmpeg or audio crate.

## Decisions needed from you
1. **Shortcuts the UI agent picked** (not in the catalog): N toggles Snap, Ctrl+Shift+D Detach audio, Ctrl+E
   Export. S, Delete, Ctrl+Z, Ctrl+Shift+Z are from the catalog. OK?
2. **Detach audio icon** is a crossed-out speaker, which will look like "Mute" once M (mute) exists in wave 6.
   Change it to a different icon now? (Proposal: yes, a "split apart" style icon.)
3. **Greyed-out editing buttons** until wave 6: keep them visible (current) or hide them?
4. **ADR statuses** still say "Proposed" although merging accepted them (PR #3). Switch ADRs 0001–0006 to
   "Accepted"? (Proposal: yes, one doc-writer task at the start of step 06.)
5. **A7b's done-criterion** says "Space plays your phone clip with audio in sync", but your clips are silent
   time-lapses. Proposal: check sync on the generated flash+beep clip instead, and only check smooth playback
   on your clip.
6. Two small choices made by agents, kept unless you object: a save keeps the old file's permissions; on
   filesystems that can't flush folders, saving still succeeds.

## Next step (proposal)
**Step 06: Wave 2 — model, reading media, file browser.** C3 model types (`implementer`, Sonnet; data model
decisions are already in ADR 0005), M1 probe + frame index (`media-engineer`, adds `ffmpeg-next`), then M2 video
decoder and M3 audio decoder after M1 (`media-engineer`), and A2 in-app file browser (`ui-builder`) in parallel.
