# Code quality backlog

From the first `grumpy-senior` review of the whole code base (2026-12-29, reading only, speed claims unmeasured).
Verdict: **NOT HAPPY**, but no must fix. The work starts once the MVP is committed. Paths are relative to `crates/`.

## Should fix
| # | What | Where | Target | Score → who |
|---|---|---|---|---|
| 1 | BUG: `CTS_DISABLE_VAAPI=0` turns off GPU encoding | `cts-engine/src/export/mp4.rs:58` | use `vaapi_disabled_by_environment()` | fixed with the MVP |
| 2 | "Where does this clip end", "is it audio", "which media" are written again in every crate | `cts-core/src/{query,snap,validate}.rs`, `model/{timing,sequence}.rs`, `edit/*`; engine `playback/mod.rs`, `export/source.rs`; app `timeline/{drag,hit}.rs`, `app/{state,imports}.rs`, `actions/mod.rs`, `panels/right/clip.rs` | `Clip::{range, end}`, `ClipContent::{is_audio, media}`, `Project::sequence[_mut]`, `Sequence::{tracks, end}`; delete the copies. `validate.rs` keeps its checked addition; the export end counts only enabled tracks | 4 → Sonnet, `implementer` |
| 3 | Renderer, player and exporter depend on each other in a knot; the decoder pool holds the compositor's canvas | `cts-engine/src/render.rs`, `playback/{decoders,cache}.rs`, `export/source.rs` | `decoders` and `cache` move beside the renderer; a small `Renderer` owns `Decoders` + `Canvas`. One shared render function stays | 6 → Opus, `media-engineer`; first step of layering |
| 4 | Colour maths exists twice | `cts-engine/src/render.rs:458`, `export/colour.rs:78` | one `cts-engine/src/colour.rs` | 4, visible output → Opus, `media-engineer`; with 3 |
| 5 | `edit/place.rs` is a command and everyone's toolbox, with twin helpers around it | `cts-core/src/edit/{place,move_clip,settings}.rs`, `snap.rs` | `edit/tools.rs`; one reshape function that says whether fades are clamped | 4 → Sonnet, `implementer`; after 2 |
| 6 | `add_to_project` does six jobs | `cts-app/src/app/imports.rs:157` | `plan() -> ImportPlan` without side effects, then `apply()` | 4 → Sonnet, `implementer` |
| 7 | One flow is spread over two files | `cts-app/src/app/{dispatch,events}.rs` | pure moves to `lifecycle.rs`, `playback.rs`, `exports.rs`; own commit | 3 → Sonnet, `implementer` |
| 8 | Test builders and the ffmpeg fixture runner are copied around | tests in all crates | one builder in `cts-core` behind a `test-support` feature, one runner in `gen_fixtures.rs`; leave `cts-core/tests/model.rs` | 3 → Sonnet, `test-engineer` |
| 9 | Demo modes still ship | `cts-app/src/main.rs`, `window.rs`, `timeline/mod.rs` | delete, and update `mvp-plan.md`; keep `--render-png`, `--browse-dir`, `--no-audio` | 1 → Haiku, `file-ops` |
| 10 | A unit test fails on a busy machine | `cts-app/src/timeline/drag.rs:681` | `#[ignore]` like the other measurements | 0 → Haiku, `file-ops` |

## Nits
11. `cts-core/src/edit/gaps.rs:85`: list each track's clips once per call, not per moved clip. Sonnet; measure first.
12. `timeline/hit.rs:176`: `clip.link.is_some()` instead of scanning all clips. Haiku.
13. `timeline/hit.rs:230`: use the core `Edge`. Haiku.
14. `timeline/ghost.rs`: `install` does nothing; `alpha`/`fill` repeat `draw.rs`. Haiku.
15. `cts-engine/src/playback/mod.rs:196`: an enum in a `Cell` instead of `u8` constants in an `AtomicU8`. Sonnet.
16. `export/ffmpeg_cli.rs`: `RunError::TimedOut` instead of `TooBig` for a timeout. Haiku.
17. Name cleaning exists twice (`file/folder.rs:179`, `export/naming.rs:43`). Sonnet, low value.
18. `FrameRate::as_f64` for display and estimates (6 places). Haiku.
19. Unused outside tests: `ActiveItem.{run, fade}`, `Clip::split_timing`, `Sequence::clips_in`,
    `FrameIndex::keyframe_before`. Decide after speed and fades.
20. `Timeline::empty()` for two copies. Haiku.

Order: 9, 10, 12 → 2 → 5 → 8. 6 and 7 any time. 3 and 4 as the first step of layering.

## Where the next features will hit today's code
- **Fades and a second video track:** one decoder per media file, so two halves of a split clip fading into each other
  would seek on every frame. `render()` draws only the topmost picture and returns NV12 or RGBA; blending needs one
  format. Design this first.
- **Second track in the UI:** add, move and drag name no target track.
- **Thumbnails and waveforms:** the timeline content is rebuilt on every scroll; key the caches by media, not by clip.
- **New background jobs:** `handle_job` asks each list in turn; use a `JobId → owner` map with the first new kind.
- **Proxies:** `Timeline.media_paths` has one path per media for preview and export, but export needs the originals.
- **Speed:** `audio/mix.rs` does an exact time lookup per sample. Measure before touching it.

## Good as it is; don't "simplify"
Saving and autosave, integer ticks, edits on a copy with validation and diff, the single writer for app state, the shared
render function, `video.rs` and its GPU workarounds, the index format, the audio clock and lock-free feed, the job runner.

## Not read in this review
`cts-media/src/{audio,probe,vaapi}.rs`, `cts-engine/src/audio/output.rs`, `cts-core/src/{time,id,fs}.rs`, and in the app
the browser, import view, bars, start view, widgets, export and project pages and parts of the preview. Tests by sample.
