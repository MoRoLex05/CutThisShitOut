# Spike S2: decode and show (and: do we need proxies in the MVP?)

**Date:** 2026-12-01 · **Agent:** media-engineer · **Branch:** step/04-wave0
**Code:** this folder (standalone Cargo package, not a workspace member).

## Verdict

**Proxies needed in the MVP: NO.**

| Escape-hatch rule (mvp-plan.md) | Owner's real clips, VAAPI (the normal path) | Same clips, forced software decode |
|---|---|---|
| more than ~60 % CPU at preview size? | **25–28 % of one core = 6–7 % of the machine** (+ ~14 % of one core in the compositor) | 70–86 % of one core = 18–22 % of the machine |
| can't hold 24 fps? | **29.9 fps shown, 0 late frames** in 30 s | 29.9 fps, 0 late frames |

"The machine" means all 4 hardware threads (2 cores × 2). Whichever way "60 % of the CPU" is read, the
VAAPI path is far below it, with 0 dropped frames. Even the software fallback holds 30 fps; it only exceeds the
limit if the limit means "60 % of a single core". Phase-2 proxies stay phase 2. The real trigger for them is
footage the GPU can't decode (10-bit HEVC, AV1) or files with very long keyframe intervals (software HEVC seeks
took 0.7–1.8 s; see below).

## Pass/fail per done-criterion

| # | Criterion | Result |
|---|---|---|
| 1 | Portrait VFR clip plays **upright** with **correct colours** | **PASS.** Rotation: our upright preview frame of both phone clips is bit-identical to `ffmpeg`'s autorotate output (PSNR 99 dB = zero error; turned-180° / mirrored controls: 11–14 dB). Synthetic 6-patch pattern with the phone's exact display matrix lands every patch in the right corner (VAAPI and software, H.264 and HEVC). Colours: rendered through GTK's Vulkan renderer and read back, all 6 patches match the BT.709 limited-range reference **exactly** (0 levels off), on the GPU path and the CPU path. A control with a wrong matrix/range fails 6/6, so the check is sensitive. **One required fix:** see "Surprises" 1 (transfer-function tag). |
| 2 | 20 random seeks return exactly the frames `ffprobe -show_frames` lists ("largest PTS ≤ target", frame index from a packet scan) | **PASS.** Every file, every decoder: 20 random seeks + 2–4 edge cases (first frame, last frame, 1 tick before / exactly on the 2nd keyframe). Checked twice: the PTS must equal ffprobe's answer, **and** the decoded pixels' MD5 must equal `ffmpeg -f framemd5` for that frame. Phone clips 24/24 (VAAPI) and 24/24 (software); HEVC 24/24 + 24/24; GIFs 22/22 + 22/22; WebP 22/22 + 22/22. The packet-scan index has exactly the same frame count and PTS list as ffprobe for all 6 files. **Frame index for the 505 MB clip: 1.17–1.28 s cold (from disk), 0.43–0.62 s warm.** |
| 3 | Per file: decode fps (VAAPI and software), CPU % while playing at preview size, dropped frames, time to first frame after a seek | **Done**, tables below. |
| 4 | Clear proxy verdict with numbers | **No proxies in the MVP** (above). |

## Setup

- Laptop: Intel HD 520 (iHD VAAPI driver), 2 cores / 4 threads, Hyprland, laptop panel at 60 Hz, scale 1.25.
- FFmpeg 9.1 (libavcodec 63), `ffmpeg-next` 9.1.0 / `ffmpeg-sys-next` 9.1.1, GTK 4.24.2 via `gtk4` 0.11.5
  (feature `v4_20`), Rust 1.92. GTK picked **`GskVulkanRenderer`**.
- Files (the owner's clips are only read, never copied):

| File | What it is |
|---|---|
| `VID_20261125_192216973.mp4` ("clip A") | owner's phone: H.264 High 1920×1080 yuv420p, BT.709 limited, display matrix rotation 90, VFR (avg 29.84 fps), ~20 Mbit/s, 201.7 s, 505 MB, 6020 frames, keyframe every 1 s (201), **no B-frames** |
| `VID_20261130_212515820.mp4` ("clip B") | same format, 135.8 s, 340 MB, 4052 frames, 136 keyframes |
| `b72prj.gif`, `Holland_kickdown.gif` | owner's GIFs, 360×202, 20 fps, 93 and 46 frames |
| `media/portrait-vfr-hevc.mp4` (generated) | 8-bit HEVC (libx265), stored 1920×1080 + rotation 90, **VFR** (frame gaps 46.7 / 46.7 / 6.7 ms repeating), **B-frames, open GOP**, keyframe every 60 frames, 10 s, 300 frames |
| `media/colour-portrait-h264.mp4` (generated) | 6 known colour patches, upright 1080×1920, stored like the phone (landscape + rotation 90), BT.709 limited |
| `media/b72prj.webp` (generated) | animated WebP made from `b72prj.gif` with `libwebp_anim` |

`gen-media.sh` makes the generated files; `gen-expected.sh` writes ffprobe's frame list and ffmpeg's framemd5
for every file. Everything goes to `media/`, which is git-ignored (`git check-ignore` confirms it).

## Method

- **Frame index** (`src/index.rs`): read every packet of the video stream (`av_read_frame`, no decoding;
  other streams are set to "discard"), keep PTS, DTS and the keyframe flag, skip packets the container marks
  "discard" (edit lists), sort by PTS. Lookup = binary search for the largest PTS ≤ t, with every timestamp
  converted by **one** function `pts_to_ticks` (i128 maths, ADR 0005 ticks; exact for 1/90000, 1/1000, 1/100).
- **Seek** (`decode_frame_at` in `src/seektest.rs`): index → keyframe at or before the target →
  `av_seek_frame(stream, keyframe DTS, BACKWARD)` → flush the decoder → decode forward. Frames before the target
  are dropped **while still on the GPU**; only the target is copied to RAM. Safety nets: if the target is
  overshot, start one keyframe earlier (never needed in the tests); if the demuxer can't really seek, reopen the
  file (needed for animated WebP, see Surprises).
- **Decode** (`src/decoder.rs`, `src/vaapi.rs`): VAAPI through `hw_device_ctx` + a `get_format` callback (the
  pattern from FFmpeg's `hw_decode.c`), then `av_hwframe_transfer_data` → NV12 in RAM. If VAAPI isn't
  available or isn't offered for a stream, FFmpeg falls back to software by itself. Software: 2 frame threads
  (ADR 0003 cap) unless stated otherwise.
- **Preview frame** (`src/convert.rs`): swscale to ≤ 960 px on the long *displayed* side (1920×1080 → 960×540),
  then turned upright on the CPU (block-wise copy) into one packed buffer: NV12 for 4:2:0 video, RGBA for GIF
  and WebP. Result for the phone clips: 540×960 NV12.
- **Display** (`src/ui.rs`): `gdk::MemoryTextureBuilder` with `G8B8r8420` (NV12), per-plane strides/offset and a
  CICP colour state; the `Vec` is moved into `glib::Bytes` (no copy). A decode thread feeds a bounded channel of
  4 frames; a GTK tick callback shows the newest frame whose time ≤ the clock (frame-clock µs × 254,016 = ticks,
  exact). No audio here (spike S3 covers the audio clock).
- **Colour check** (`colour-check`): render the texture with the window's GPU renderer
  (`gsk::Renderer::render_texture`), download it as 8-bit sRGB, compare 6 patch centres with the colour a
  standard player shows (BT.709 limited → R'G'B', computed from the decoded YUV values).
- **Rotation check on real footage** (`frame` command): our upright 540×960 frame at 50 s vs
  `ffmpeg -vf scale=540:960` (which autorotates), compared by PSNR. Nobody had to look at the owner's video.
- **CPU**: `getrusage` (all threads of our process), `/proc/stat` (whole machine), `/proc/<pid>/stat` of
  Hyprland (compositor).
- **Measurement hygiene**: `measure.sh` runs every step only after (a) no cargo/rustc/ffmpeg/other-spike process
  uses more than 25 % of a core and (b) the whole machine was < 35 % busy for 5 s. It logs the conditions
  before each step and flags a step "DISTURBED" if a heavy job appeared during it; disturbed play runs were
  repeated. **Background during all numbers:** Firefox was decoding media (its "RDD Process"), so the machine
  was already **20–34 % busy before every step**. The two other spikes ran stress tests now and then; affected
  numbers are marked.

## Numbers

"ms CPU/frame" = CPU time of our process ÷ frames; at 30 fps, 10 ms/frame = 30 % of one core.

### Clip A: `VID_20261125_192216973.mp4` (505 MB)

| Measurement | Result | Conditions |
|---|---|---|
| Frame index, packet scan | **1169 / 1275 ms cold**, 431 / 619 ms warm | quiet / busy 27–31 % before |
| Frame index from the MP4's own index (moov) | 28–37 ms, **identical list** to the packet scan | |
| VAAPI decode only (frames stay on GPU) | 849–990 fps, 0.3–0.6 ms CPU/frame | see Surprises 4: this is the *submission* rate |
| VAAPI + copy to RAM | 93–147 fps, **6.9–9.3 ms CPU/frame** | 5 runs, ±20 % noise; one run lightly disturbed |
| VAAPI, full preview pipeline (copy + scale + rotate) | 67–71 fps, **12.3–13.3 ms CPU/frame**; scale+rotate 4.6–5.1 ms | busy 29–31 % before |
| … same without rotation (same pixel count) | 79.6 fps, 10.7 ms/frame; scale 4.5 ms → **rotation costs ~0.6 ms** | |
| Software (2 threads), full preview pipeline | 59.0 fps, 30.2 ms CPU/frame | busy 25 % |
| Software (4 threads), full preview pipeline | 78.4 fps, 34.3 ms CPU/frame | DISTURBED (cargo build) |
| **Play 30 s, VAAPI, 540×960** | **29.9 fps, 0 late drops, 0 skips, max lateness 8.2 ms; 28 % of one core = 7 % of machine**; compositor 14 % of one core | busy 29 % before, 43 % during (incl. Firefox) |
| **Play 30 s, software 2 threads** | **29.9 fps, 0 late drops; 86 % of one core = 22 % of machine**; compositor 14 % | busy 29 % before, 54 % during |
| Seek → preview frame ready, VAAPI | 24/24 exact; **p50 36.8 ms, p90 46.0, max 54.1** | busy 25 % |
| Seek → preview frame ready, software | 24/24 exact; p50 221.9 ms, p90 340.6, max 433.6 | busy 25 % |

The first pass of both play runs was disturbed (another spike's `--load 8` stress test and rustc builds,
machine 71–100 % busy): 26.8–27.4 fps shown, frames up to 3.6 s late. The table shows the clean repeat. That
first pass is still useful: it shows what happens when the laptop is overloaded (see A7b recommendations).

### Clip B: `VID_20261130_212515820.mp4` (340 MB)

| Measurement | Result | Conditions |
|---|---|---|
| Frame index, packet scan | 902 ms cold, 492 ms warm; moov index 30–34 ms, identical | busy 25–31 % |
| VAAPI decode only | 822 fps | |
| VAAPI + copy to RAM | 100 fps, 8.3 ms CPU/frame | busy 30 % |
| VAAPI, full preview pipeline | 77.4 fps, 11.0 ms CPU/frame | busy 33 % |
| Software 2 threads / 4 threads, preview pipeline | 43.8 fps (30.2 ms/frame) / 93.6 fps (29.9 ms/frame) | busy 26 % / 23 % |
| **Play 30 s, VAAPI** | **29.9 fps, 0 late drops; 25 % of one core = 6 % of machine**; compositor 14 % | busy 26 % before, 33 % during |
| **Play 30 s, software 2 threads** | **29.9 fps, 0 late drops; 70 % of one core = 18 %**; compositor 13 % | busy 20 % before, 45 % during |
| Seek, VAAPI | 24/24 exact; p50 37.9 ms, p90 48.4, max 54.7 | |
| Seek, software | 24/24 exact; p50 222.8 ms, p90 342.9, max 437.2 | |

### Synthetic portrait VFR HEVC (B-frames, open GOP, 60-frame GOP)

| Measurement | Result |
|---|---|
| Frame index | 13 ms, 300 frames = ffprobe |
| VAAPI preview pipeline / software 2 threads | 104 fps, 7.9 ms CPU/frame / 65.5 fps, 24.5 ms CPU/frame |
| Play, VAAPI | all 300 frames handled in 10 s: 280 shown, **20 "refresh skips"** (frames only 6.7 ms apart, two due in one 16.7 ms display refresh; can't both be shown on a 60 Hz screen), 0 late; 30 % of one core; compositor 15 % |
| Seek, VAAPI | 24/24 exact (**VAAPI pixels = software pixels**, MD5); p50 129 ms, p90 219, max 246 |
| Seek, software | 24/24 exact; **p50 734 ms, p90 1387, max 1817** |

### GIF and WebP (all software; VAAPI doesn't apply)

| File | Decode + preview | Play | Seek (decodes from the first frame every time) |
|---|---|---|---|
| `b72prj.gif` (93 frames) | ~990 fps, 0.1 ms/frame | 19.9 fps, 0 late; 8 % of one core | 22/22 exact; p50 73 ms, max 141 |
| `Holland_kickdown.gif` (46) | ~830–1045 fps | 20.6 fps, 0 late; 8 % | 22/22 exact; p50 29–35 ms, max 85 |
| `b72prj.webp` (93) | 580–627 fps | 20.2 fps, 0 late; 8 % | 22/22 exact **via reopen**; p50 98–115 ms, max 214 |

### Where the CPU goes after VAAPI decode (ffmpeg CLI, clip A, 900 frames, busy 37 % before)

| Pipeline after the GPU decoded the frame | CPU per frame |
|---|---|
| copy full 1080p NV12 to RAM (`hwdownload`) | 5.2 ms |
| copy to RAM, then scale to 960×540 on the CPU | 10.0 ms |
| **scale to 960×540 on the GPU (`scale_vaapi`), then copy** | **2.3 ms** |
| **scale + rotate on the GPU (`scale_vaapi,transpose_vaapi`), then copy** | **2.5 ms** |

Our own code needs ~7–9 ms for the plain copy where the ffmpeg CLI needs 5.2 ms. Reusing the destination
frame instead of allocating a new one made no measurable difference (`--stage download-reuse`), so the gap is
still unexplained. Worth a `perf` look in M2/Q4, not a blocker.

## Surprises

1. **GTK colour-manages the BT.709 transfer function, which lifts mid-tones.** With the file's own CICP tag
   (1/1/1, limited), GTK converts as if it were camera ("scene") light: mid-grey 125 becomes 137. Red, green,
   blue, black and white stay correct, which is why it is easy to miss. ffmpeg, mpv, browsers and phones show
   SDR BT.709/601 values as they are. **Fix used in the spike:** tag SDR textures with the **sRGB transfer
   (CICP 13)** and keep primaries, matrix and range from the file. Then GTK's output matches the reference
   exactly, so the preview matches how exports look elsewhere. (`display_colour()` in `src/ui.rs`.)
2. **The owner's phone records H.264, not HEVC**, without B-frames and with a 1-second keyframe interval. That
   is the easiest possible case for seeking: at most 29 frames to decode forward, ~37 ms on VAAPI.
3. **Animated WebP can't seek.** In FFmpeg 9.1, `av_seek_frame` returns "success" but no frame comes out
   afterwards. Reopening the file works and is cheap for small animations. Also, **ffprobe reports the WebP
   stream as `argb`, but the decoder outputs `yuva420p`** (BT.601). Take pixel formats from the first decoded
   frame, not from the probe.
4. **"VAAPI decode-only" speed is misleading.** 850–990 fps only measures how fast frames are *handed* to the
   GPU (the work is asynchronous). Real GPU decode speed shows in the seeks: ~2.5 ms/frame for the phone's
   H.264, ~4 ms/frame for 1080p HEVC.
5. **Copying 1080p frames from the GPU costs more CPU than decoding them**, and CPU scaling with swscale (4.5 ms
   for 1920×1080 → 960×540) is the second-biggest cost. Rotation is cheap (0.6 ms). Scaling on the GPU before
   the copy cuts the preview pipeline from ~12 ms to ~2.5 ms CPU per frame (table above).
6. **Downloading every frame while seeking was a 30× mistake**: the first version copied each decoded frame to
   RAM, including the ones it drops on the way to the target, and seeks took ~1 s. Copying only the target
   frame: 37 ms.
7. **Duplicate timestamps exist in the wild.** My first HEVC test encode (coarse encoder time base) produced two
   frames with the same PTS. Then "the frame with the largest PTS ≤ t" is ambiguous. The index counts them
   (0 in all final files); the rule needs a tie-breaker (see ADR notes).
8. **The compositor costs ~14 % of one core** while a 60 Hz video plays. That is outside our process but part of
   the real budget.
9. **When the laptop is overloaded, this simple presenter shows stale frames instead of catching up.** Under
   100 % machine load (another spike's stress test) frames were shown up to 3.6 s late. The tick rule only
   drops a frame when a newer one is already queued, and a slow decoder never queues one.

## Recommendations

### M1 (probe, timestamp conversion, frame index)
- Port `src/index.rs` nearly as is: packet scan with other streams discarded, skip `AV_PKT_FLAG_DISCARD`, keep
  **PTS for lookup and DTS for seeking**, sort by PTS, `partition_point` for "largest PTS ≤ t".
  ~1.2 s per 500 MB cold is fine as a background light job, cached on disk (ADR 0004).
- Fast path (optional): the MP4 `moov` index gave an identical list in ~30 ms for both phone clips. But its
  timestamps are **DTS**, equal to PTS only without frame reordering. Use it only when the stream has no
  reordering, and verify that in a test; otherwise scan.
- `pts_to_ticks` with i128 and `div_euclid` (spike version) is exact for 1/90000, 1/1000 and 1/100.
- Rotation: `av_packet_side_data_get(codecpar.coded_side_data, AV_PKT_DATA_DISPLAYMATRIX)` +
  `av_display_rotation_get`; **clockwise turn = −angle**. The phone's "90" means turn 90° counter-clockwise.
  Store a `mirrored` flag too (det < 0); the spike doesn't handle mirroring.
- `MediaInfo` should record colour (primaries/transfer/matrix/range), GOP length (max frames between
  keyframes), and the duplicate-PTS count. Don't trust probed pixel formats (WebP).
- The done-criterion "index equals ffprobe" is easy to automate with `gen-expected.sh`.

### M2 (video decoder)
- Seek exactly like `decode_frame_at`: keyframe DTS → `av_seek_frame(BACKWARD)` → flush → decode forward,
  **dropping frames on the GPU, copying only the target**. Keep both safety nets: one keyframe earlier on
  overshoot; reopen when the demuxer can't seek (WebP).
- VAAPI setup as in `src/vaapi.rs` (≈60 lines of commented `unsafe`). VAAPI output was **bit-identical to
  software** for H.264 and HEVC, so tests can compare hardware and software MD5s directly.
- **Scale (and rotate) on the GPU** before copying: an FFmpeg filter graph `scale_vaapi=w:h:format=nv12`
  (+ `transpose_vaapi` for portrait) fed with VAAPI frames needs `av_buffersrc_parameters_set` with the
  decoder's `hw_frames_ctx` (more `unsafe`, in `vaapi.rs`). That cuts preview CPU ~5×. Not required for the MVP
  (the current path already holds 30 fps at ~28 % of one core), so do it in M2 if time allows, otherwise in Q4.
  Software frames keep the swscale + CPU-rotate path (rotation is only 0.6 ms).
- Decode small animations (GIF/WebP: < 0.1 s for the whole file) completely and keep all frames in the frame
  cache, instead of re-decoding from frame 0 on every seek (30–140 ms each).
- Report whether a frame came from VAAPI (`was_hw`) so the UI and logs can show silent software fallbacks.

### A7a / A7b (preview widget, presentation)
- A7a: `gtk::Picture` with `ContentFit::Contain` and `can_shrink(true)` works; GTK scales the 540×960 texture to
  whatever size Hyprland gives the widget.
- A7b: texture building as in `texture()` (`G8B8r8420`, stride per plane, plane-1 offset, `Bytes::from_owned`).
  **Use the sRGB transfer tag for SDR video** (Surprises 1); cache `ColorState`s.
- Presentation rule from `Player::tick` works: bounded channel, `try_recv` only, newest due frame wins,
  µs × 254,016 = ticks. Count "refresh skips" (VFR bursts, normal) separately from real drops.
- **Must add a catch-up rule** (Surprises 9): if the frame in hand is more than ~1 frame behind the clock and no
  newer frame is queued, drop it without showing and let the engine skip ahead (E2: decode-and-discard or
  re-seek to the clock). Otherwise an overloaded laptop shows video seconds behind the audio.

### Changes for ADR 0002 / 0003 (to propose to the owner; not made here)
1. **ADR 0002 context, ADR 0003 spike text:** the owner's phone records **H.264** High 1080p, ~20 Mbit/s, 1 s
   GOP, no B-frames, VFR, rotation 90. H.264 is the main path; 8-bit HEVC is verified too (VAAPI, bit-exact).
2. **ADR 0003, new colour rule (decision needed):** NV12 textures carry the file's primaries, matrix and range,
   but **transfer = sRGB (13) for SDR content**, so the preview matches ffmpeg/players/exports. The owner should
   confirm "match how the export looks in other players" as the goal; that is the WYSIWYG promise of ADR 0003.
3. **ADR 0003 benchmark figure** "VAAPI + copy to RAM ~200 frames/s, 1.6 CPU-s per 300 frames" is optimistic for
   real 20 Mbit/s phone footage: measured 7–9 ms CPU/frame for the copy plus 4.5 ms for CPU scaling. Add the
   GPU-scaling numbers and name `scale_vaapi`/`transpose_vaapi` as the planned optimisation, before zero-copy.
4. **ADR 0002 frame index:** the container index gives DTS, not PTS; the packet scan is the reference. Add a
   **tie-breaker for duplicate PTS** (proposal: frames with equal PTS keep decode order, and the *last* one is
   "the frame at t", which is what `partition_point` returns), plus "skip discard-flagged packets".
5. **ADR 0002 inputs:** animated WebP demuxer can't seek (reopen instead); its probed pixel format is wrong.
6. **Proxies (ADR 0002 "When", mvp-plan "Proxies: deferred"):** confirmed deferred, with the numbers above.
   Suggested phase-2 trigger: codec/profile not decodable by VAAPI **or** a long GOP (for example > 2 s), since
   that is where software seeks reach 0.7–1.8 s.

## Risks and limits of these numbers
- Every number was taken with Firefox decoding media in the background (20–34 % machine busy) and other
  spikes running now and then. Real-world playback with a quiet machine should be slightly better, not worse.
- Not measured: playback **while an export or proxy job runs** (both share the 2 cores and the GPU video
  engine), audio decoding (spike S3), the zero-copy path, the external 120 Hz monitor (all runs were on the
  60 Hz panel), and long-GOP downloaded clips.
- Mirrored display matrices (front cameras on some phones) are detected but not handled.
- The run-to-run spread of CPU numbers was about ±20 %; the verdict has a wide margin either way.

## How to run it

```sh
cd /home/moritz/projects/CutThisShitOut/spikes/decode-show
cargo build --release
# Watch a clip play (VAAPI; add --sw for software, --start 60 to start at 60 s, --seconds 20 to stop early):
cargo run --release -- play /home/moritz/Videos/VID_20261125_192216973.mp4
./gen-media.sh                                  # synthetic test media into media/
./gen-expected.sh media/portrait-vfr-hevc.mp4   # ffprobe frame list + framemd5 (needed by seek-test)
target/release/decode-show-spike seek-test media/portrait-vfr-hevc.mp4 --expected media/portrait-vfr-hevc.mp4
target/release/decode-show-spike colour-check media/colour-portrait-h264.mp4
./measure.sh          # all measurements -> media/measure.log (waits for a quiet machine)
```

Other commands: `probe`, `index [--drop-cache]`, `bench [--stage decode|download|download-reuse|preview]
[--sw] [--threads N] [--frames N] [--no-rotate]`, `frame --at <s> --out <file.nv12>`. The play command prints its
statistics when the clip ends or `--seconds` is reached; closing the window just quits.

Files: `src/main.rs` (commands), `probe.rs` (rotation), `index.rs` (frame index, `pts_to_ticks`), `decoder.rs`,
`vaapi.rs` (all VAAPI `unsafe`), `convert.rs` (scale, rotate, MD5), `seektest.rs`, `bench.rs`, `ui.rs` (GTK
window, textures, colour check), `stats.rs` (CPU time).
