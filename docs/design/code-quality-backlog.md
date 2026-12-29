# Code quality backlog

What is left after the `grumpy-senior` reviews of 2026-12-29. Second look: **HAPPY**. The other 16 of 20 findings are
done, see `docs/updates/08-code-quality.md`. Paths are relative to `crates/`; line numbers are from the first review.

## Open on purpose
| # | What | Where | Target | Score → who |
|---|---|---|---|---|
| 3 | Renderer, player and exporter depend on each other in a knot; the decoder pool holds the compositor's canvas | `cts-engine/src/render.rs`, `playback/{decoders,cache}.rs`, `export/source.rs` | `decoders` and `cache` move beside the renderer; a small `Renderer` owns `Decoders` + `Canvas`. One shared render function stays | 6 → Opus, `media-engineer`; first step of layering |
| 4 | Colour maths exists twice | `cts-engine/src/render.rs:458`, `colour.rs:78` | one `cts-engine/src/colour.rs`. The file moved there from `export/` in step 09; merging the maths is still open | 4, visible output → Opus, `media-engineer`; with 3 |

- 17. Name cleaning exists twice (`file/folder.rs:179`, `export/naming.rs:43`). Sonnet, low value.
- 19. Unused outside tests: `ActiveItem.{run, fade}`, `Clip::split_timing`, `Sequence::clips_in`,
  `FrameIndex::keyframe_before`. Decide after speed and fades.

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
