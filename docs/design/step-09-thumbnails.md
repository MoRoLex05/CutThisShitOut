# Step 09: thumbnails and waveforms

Phase 2 items P3 and P4. Pictures of the clip and its sound on the timeline, and a card view with thumbnails in the
media browser. Built one after the other: T1 → T2 → T3.

## Rules for all three
- Pictures are a help, never a condition: without them (still loading, damaged file, cache deleted, disk full) the app
  looks and works as it does today. No error message for a missing thumbnail.
- **They never slow down editing.** The UI thread only draws finished textures and arrays. Making them runs at low
  priority, on one thread, in software with few threads, and pauses during playback, an export and an import's probe.
- The cache is keyed by media, never by clip. Trimming, splitting, moving, zooming and scrolling need no new work for
  pictures that exist.
- Nothing here changes the project, its file format, undo or export.

## T1. Making and storing them (`cts-engine`, `media-engineer`, Opus)
**Decision (differs from ADR 0003, which puts them on the light-job thread):** a service of its own with one thread.
Jobs are a queue in which everything gets done; pictures follow what is visible, so a new request *replaces* the old
one. In the light lane a long file would also hold up imports. ADR 0003 gets an amendment.

- `Pictures::new(..)` starts the thread and returns an event receiver, like `JobRunner`.
- `want(Vec<Wanted>)` replaces everything not yet started, most important first. Never blocks. What is wanted again and
  already running goes on; what isn't wanted any more is cancelled soon.
- `Wanted` covers: a timeline picture (media, path, fingerprint, project cache folder, time slot), a waveform (same, for
  the sound), and a card picture for any file outside a project (path, app cache folder).
- `pause(bool)` for playback, export and probing.
- Events carry finished pixels or peaks, ready for a texture; plus "not possible" once per item, so it isn't asked
  again forever.
- **Timeline pictures:** a fixed grid of time slots per media, with steps that double (1 s, 2 s, 4 s, …), so zoom levels
  share pictures. Small (about 90 px high, times 2 for sharp displays), rotated and with the right shape. Stills and
  animations have one slot. Seeking to the nearest keyframe is fine if it is clearly faster and stays inside the slot.
- **Waveforms:** min/max peaks of the whole file with a few zoom levels, computed in one pass with partial results, so a
  long file shows something early. A pure function gives the peaks for a source range and a number of columns.
- **Files:** `cache/thumbs/<media-id>/…` and `cache/waveforms/<media-id>.peaks` (ADR 0004), written atomically, checked
  against the source fingerprint and a format version, bounds-checked when read. Card pictures go to the app cache, keyed
  by path, size and modification time, with a size limit that drops the oldest.
- **Done when:** tests with generated clips cover right picture for a slot (also `.ts` with a late start, rotation, a
  still, a GIF), peaks of a known sound, replacing and cancelling, pause, reuse after a restart, a damaged or outdated
  cache file, a damaged media file; and the cost is measured (first pictures of a long 1080p file, waveform of an hour of
  sound, playback without drops while pictures are wanted).

### T1 as built (2026-12-29)
`cts_engine::pictures`; the module's documentation is the API.
- **Slots** are whole seconds; `slot()` picks them from a grid of 1, 2, 4, ... s. A picture shows its second, or the
  first keyframe less than a second later. Pictures fit into 320×180.
- **Files:** a 32-byte checksum over format version, source key and content, then the content.
  `cache/thumbs/<media-id>/<second>.jpg` (JPEG by the FFmpeg we link, about 5 KB for the test clips, so about 17 MB if
  every second of an hour is looked at), `cache/waveforms/<media-id>.peaks` (min and max as one byte each per 256
  samples at 48 kHz, 1.35 MB per hour; coarser levels are computed when loading). Cards: `<hash of path, size and time>.jpg` in the folder the
  app names, at most 200 MB. `Wanted::Card` carries that path, size and time; nothing is made if the file is
  different by then.
- **Closing a project:** call `clear()` and run the function it returns on the thread that closes the project, before
  the lock is released (count it in `folder_users`). After that nothing is written into the folder.

Measured on the laptop (i5-6300U, release build; generated 1080p H.264 with sound, 6 Mbit/s, 30 min):

| What | Keyframe every 1 s | every 8.3 s |
|---|---|---|
| First picture after opening the file | 460 ms | 460 ms |
| 28 pictures over the whole file, each | 69 ms | 328 ms |
| 20 neighbouring seconds, each | 61 ms | 116 ms |
| From the cache files, each | 1 ms | 1 ms |
| Card picture | 410 ms | 830 ms |

- Waveform of an hour of AAC: first part after 0.56 s, all of it after 5.1 s; from the cache file 6 ms. Sound of the
  30 min video: 2.9 s. Peaks for 2,000 pixel columns (one `range` call each): 0.25 to 0.8 ms with other
  builds running.
- 1080p playback while 300 pictures of an HEVC file are wanted: 300 of 300 frames on time, with hardware and with
  software decoding, paused and even without `pause` (then 1.6 cores are busy instead of 0.3).

## T2. On the timeline (`cts-app/src/timeline`, `ui-builder`, Sonnet)
- Video clips show a row of pictures, sound clips a waveform. Name, badges, selection and handles stay readable on top.
- Follows trim, split, move, speed and repeat through the clip's timing: every picture sits where its frame plays.
- Only visible clips are asked for, again after scrolling has calmed down. A bounded texture cache.
- Missing pictures: the plain clip as today, or the nearest picture that exists. No flicker while zooming.
- **Done when:** 500 clips with pictures redraw within the 4 ms of plan task A3; the drag ghost still works; headless
  renders look right.

### T2 as built (2026-12-29)
`cts-app`: `app/pictures.rs` (owner of the service: the two wish lists, `NotPossible`, pausing, closing),
`timeline/pictures.rs` (placement maths, texture store, wish list), drawing in `timeline/draw.rs`.
- A row of pictures starts at the clip's start; each shows what plays at its left edge. Waveforms have one line per
  pixel column.
- A waveform column that covers a full pass of a repeat shows the whole repeated part.
- Twice as many textures are kept as there are different pictures on screen, at least 384 (88 MB); the least
  recently drawn are dropped. Asked for 150 ms after the last change, clips
  up to 200 px outside the view included; clips narrower than 24 px get neither pictures nor a waveform.
- 500 clips with pictures (release build, GL renderer, 1280 px, laptop under load): rebuilding the content takes at
  most 1.4 ms (0.5 ms without pictures), a playhead-only frame 0.05 ms.

## T3. In the browser (`cts-app/src/browser`, `ui-builder`, Sonnet)
- A switch between list and cards (`gtk::GridView`), remembered between starts. Sorting, filters, keyboard, drag and
  double click as in the list (same list model, ADR 0001).
- Thumbnails only for visible cards. A desktop thumbnail that GIO reports is used first.
- The project's media list shows small pictures as well, if that is cheap.
- **Done when:** a folder with 5,000 files scrolls without blocking; leaving a folder cancels its requests.

### T3 as built (2026-12-29)
`cts-app`: `browser/thumbs.rs` (bookkeeping and widgets of the card pictures), `browser/view.rs` (the remembered
view), rows and cards from one factory in `browser/listing.rs`.
- Two buttons at the end of the path row, or Ctrl+1 (list) and Ctrl+2 (cards). Default: cards, remembered in
  `state_dir()/browser-view`. Only the view on screen has the model.
- Pictures for video and picture files whose card is in sight, asked for 150 ms after the last change. An up-to-date
  desktop thumbnail (`thumbnail::is-valid`) is loaded on a worker thread instead and scaled down to 320×180. At
  most 256 textures.
- A file is only given to the picture service once it has not changed for 3 s.
- A file without a picture is remembered by path, size and modification time, by the browser; the picture service's
  owner no longer remembers cards.
- The folder is now monitored, as ADR 0001 says; before this step it was read once. The
  watching starts before the reading.
- 5,000 files (release build, headless, GL, laptop under load): listed after 0.42 s (list view 0.5 s); longest block
  while listing 28 ms (list 37 ms); while scrolling 9 ms (list 15 ms) in two runs, one earlier run had 50 ms.
- The project's media list has no pictures: it would need a third wish list and its own textures.
