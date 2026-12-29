# 06 — Wave 2: model, reading media, file browser
**Branch:** step/06-wave2 · **Date:** 2026-12-15

## What happened
- **Step-05 decisions applied.** ADRs 0001–0006 are marked "Accepted". The catalog's change log records the
  shortcuts (N, Ctrl+Shift+D, Ctrl+E), the new detach-audio icon, the greyed-out buttons staying visible, the A7b
  sync check on the generated flash+beep clip, and the two save behaviours. A7b's done-criterion in
  `mvp-plan.md` is updated to match.
- **C3 model types** (`crates/cts-core/src/model/`). These types *are* the project file `project.ctso.json`
  (ADRs 0004/0005):
  - The output is deterministic: clips are sorted by track, start and id, and media by path.
  - Unknown fields are refused with a line number, and so are duplicate ids.
  - **Nothing can be saved that can't be loaded again:** speed ≤ 0, bad time bases and too-large or non-finite
    numbers are refused on write *and* on read.
  - The example in ADR 0004 now loads exactly as written. A test reads it straight from the ADR file, so the
    docs can't drift from the code.
- **M1 probe, timestamps, frame index** (`crates/cts-media/`, adds `ffmpeg-next` 9.1):
  - `pts_to_time` is the one timestamp conversion in the workspace.
  - On every generated clip, `FrameIndex` matches `ffprobe -show_frames` exactly. This covers variable frame
    rate, B-frames, MP4 edit lists, duplicate timestamps, GIF, WebP and APNG.
  - A probe takes about 10 ms.
  - Rotation follows the model's convention (clockwise). Your phone's `rotation=90` comes out as 270.
- **M2 video decoder:** `VideoDecoder::seek_to` returns exactly ffmpeg's frame, byte for byte, in software and
  with VAAPI. Frames come out upright and scaled. If the GPU can't do a stream, or opening it fails, the decoder
  falls back to software.
  - On this laptop's HD 520, a random seek takes about 30 ms on the GPU and about 100 ms in software.
  - Compared with the spike, a seek in MP4 no longer decodes an extra GOP.
- **M3 audio decoder:** `AudioDecoder` returns 48 kHz stereo f32. After a seek, the audio matches decoding from
  the start bit for bit (Opus within 1.3e-6), with no click. Totals are sample-exact for WAV, AAC, MP3, Opus and
  Vorbis.
- **A2 file browser** in the media panel:
  - Places, a breadcrumb, and an async list (2000 files without freezing).
  - Files can be dragged out as a `gdk::FileList`, and double click or Enter sends an import request that A6 will
    wire up.
  - New **detach-audio icon**: a video bar and a waveform, shifted apart.
- **Rust learning track** (new):
  - `docs/learn/06-rust-walkthrough.md` is a guided tour through the code: newtype, `Result`/`?`, serde enums,
    traits and generics, `From`, slices, `Rc`/`Weak`/`RefCell`, `unsafe`/`Drop`.
  - **Your exercise:** `crates/cts-app/src/browser/kind.rs`. Until it is solved, 13 tests fail, clippy reports
    dead `FileKind` variants, and the app crashes when the browser lists a folder. All of that is intentional.
- **Review:** the reviewer found no blocker. Fixed afterwards:
  - write/read asymmetries in the project format, plus one divide-by-zero panic found while fixing them;
  - the VAAPI open fallback;
  - the decoder state after a failed seek;
  - the browser no longer jumps while loading. The first fix for this caused a regression, which the
    orchestrator caught on a screenshot; the second fix resolved it;
  - sort ties in the browser.

![File browser and new icon](img/06-browser.png)

Checks:
- `cargo test --workspace --no-fail-fast`: 168 pass, 2 ignored (opt-in), 13 fail (the open exercise).
- `cargo clippy -p cts-core -p cts-media -p cts-engine --all-targets -- -D warnings` is clean. `cts-app` is clean
  once the exercise is solved; checked with the reference solution swapped in.
- `cargo fmt --all -- --check` is clean.

## Agent log
| Agent | Model | Task | Result |
|-------|-------|------|--------|
| doc-writer | Haiku | ADRs → Accepted, catalog change log, A7b criterion | done; it missed one stale sentence, which the orchestrator fixed |
| implementer (Opus override) | Opus | C3 model types and serde layout | done, 24 tests |
| media-engineer | Opus | M1 probe, `pts_to_time`, frame index | done, 41 tests |
| ui-builder | Sonnet | A2 file browser, detach-audio icon, exercise scaffold | done, 15 tests |
| (orchestrator) | Opus | Rotation convention C3 ↔ M1, model doc fix, E1 plan text; exercise bodies → `todo!()` | done |
| media-engineer | Opus | M2 video decoder | done, 14 new tests |
| media-engineer | Opus | M3 audio decoder | done, 19 tests |
| (orchestrator) | Opus | `docs/learn/06-rust-walkthrough.md` | done |
| reviewer | Sonnet | Review the whole step's diff | 2 should-fix, 7 nits, 1 doc error |
| implementer (Opus override) | Opus | Fix write/read asymmetries, ADR 0004 example | done, +6 tests |
| media-engineer | Opus | Fix VAAPI open fallback, state after a failed seek | done, +1 test |
| ui-builder | Sonnet | Fix scroll jump and sort ties | the first fix caused a regression (list not at top) |
| ui-builder | Sonnet | Fix the regression (stop only after user input) | done, checked on a screenshot |
| git-scribe | Haiku | Suggested commit messages | see chat |

## Decisions needed from you
1. **File browser behaviour** (the agent's choices, not in the catalog):
   - Double click or Enter imports **one** file. Selecting several files is not possible yet.
   - Backspace or Alt+↑ goes to the parent folder.
   - Places also show folders that don't exist; clicking one says "Cannot open this folder".

   Proposal: keep all three; add multi-select at A6 if you want it.
2. **MP3 start:** FFmpeg puts the first MP3 sample 25 ms after 0. Proposal: an imported audio clip starts at the
   stream's real start (`AudioDecoder::start()`), not at 0, so there's no silent gap. This goes into C5/E2.
3. **Audio levels:**
   - Mono plays at full level on both sides; the library default would be 3 dB quieter.
   - A 5.1 downmix isn't scaled down, so the mixer has to clamp it.

   Proposal: keep both, and clamp in E3.
4. **`unsafe` file name:** the plan says "all unsafe in `vaapi.rs`", but that file now also holds `unsafe` that
   has nothing to do with VAAPI (seeking, the swscale `Send` wrapper). Proposal: rename it to `ffi.rs` in a
   later step.
5. **Seeking before the first frame** returns the first frame, not an error. Proposal: keep.

## Open checks on your clips
`~/Videos/cts-samples/` doesn't exist yet. Once 3–5 clips are there (a phone clip, a GIF, a WebP):
```sh
cargo run -q --release -p cts-media --example probe -- ~/Videos/cts-samples/<clip>.mp4    # expect rotation 270
diff <(cargo run -q --release -p cts-media --example probe -- --frames ~/Videos/cts-samples/<clip>.mp4) \
     <(ffprobe -v error -select_streams v:0 -show_entries frame=pts -of csv=p=0 ~/Videos/cts-samples/<clip>.mp4) && echo identical
CTS_SAMPLE=~/Videos/cts-samples/<clip>.mp4 cargo test --release -p cts-media --test media video_real_clip -- --ignored --nocapture
```

## Known limits (for later tasks)
- **Frame index cache:** it checks only the file size. A stale index gives seek errors, not wrong frames. The
  import task should store the fingerprint hash in the index.
- **Video copies:** no GPU scaling yet; full 1080p frames are copied to RAM (Q4).
- **Model checks for C4:**
  - rotation must be 0, 90, 180 or 270;
  - map keys must equal the ids inside the values;
  - `Speed`'s `==` can still panic on a fraction with denominator 0, so commands must never build one.
- `AudioDecoder::read` decodes on the calling thread, so E3 needs a worker thread and a ring buffer.

## Next step (proposal)
**Step 07: Wave 3, core behaviour and background jobs.**
- C4 validation and gaps, and C5 source mapping and render queries: `implementer`, Sonnet; C4 might suit you as a
  bigger exercise.
- C6 project folder and file I/O: `implementer` (Opus override), because of data-loss risk.
- C7 session undo: `implementer`.
- E1 job runner, after C6: `media-engineer`.
- Q1 fixtures and round-trip tests: `test-engineer`.

After Wave 3 the plan has an owner checkpoint: the core works headless.
