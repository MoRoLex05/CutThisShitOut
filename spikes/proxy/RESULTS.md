# Spike S4: proxies (results)

**Date:** 2026-12-01 · **Agent:** media-engineer (Opus) · **Contract:** ADR 0003 spike 3, reduced to
8-bit sources; ADR 0002 "Proxies"; S4 card in `docs/design/mvp-plan.md`.

**Short version.** The ADR 0002 proxy recipe works, but **only with three extra options** that the ADR
doesn't list yet: the encoder and the MP4 file must both use the source's time base, and B-frames must be
off. With them, both proxies (GPU and CPU) have exactly the same frames at exactly the same timestamps as
their sources, and they display upright. A GPU proxy costs about **4 s of work per minute of footage**;
the CPU fallback about **15–18 s** and uses the whole CPU. On *this* laptop and *this* footage (1080p
8-bit H.264), proxies buy almost nothing as long as the GPU decodes the original. They pay off only when
the original has to be decoded in software.

## 1. Setup

| | |
|---|---|
| Machine | Intel Core i5-6300U (2 cores / 4 threads), Intel HD 520, 15 GiB RAM, Arch Linux, kernel 7.3.6 |
| FFmpeg | n9.1 (Arch package), VAAPI through `/dev/dri/renderD128` |
| Clip A | `VID_20261125_192216973.mp4`: H.264 High, 1920x1080 stored, display matrix "rotate 90" (portrait), 201.73 s, 6020 frames, 20 Mbit/s, time base 1/90000, **no audio track** |
| Clip B | `VID_20261130_212515820.mp4`: same format, 135.80 s, 4052 frames, no audio track |
| Synthetic | `make_test_clip.sh`: 1920x1080 + rotate 90, 600 frames with **599 different frame intervals** (timestamps not on any frame-rate grid), B-frames, 60-frame GOP. Plus a 3 s 10-bit HEVC clip for the fallback test. |

The owner's clips are "VFR" in a mild way: every timestamp is a multiple of 1/30 s, and 32 (A) / 22 (B)
frames are missing (a 1/15 s gap). That hides timestamp-rounding bugs (see 4.1), so the synthetic clip
with truly irregular timestamps was used as well.

## 2. Files

All in `spikes/proxy/`. Generated media goes to `spikes/proxy/media/`, which is ignored by
`spikes/proxy/.gitignore` (checked with `git check-ignore -v`).

| File | What it does |
|---|---|
| `make_proxy.sh` | Builds one proxy. `--encoder auto` (GPU, then CPU fallback), `vaapi` or `x264`. Prints the exact ffmpeg command. |
| `verify_proxy.sh` | Checks one proxy against its source: packet and **decoded-frame** timestamps, rotation, size, keyframe spacing, SSIM of every frame pair, plus a side-by-side JPEG. |
| `ptstool.py` | Exact timestamp maths with Python `Fraction` (no floats): compare PTS lists, GOP length, random seek positions. |
| `gen_bench.sh` | Times generation (VAAPI vs libx264), writes `media/gen_bench.tsv`. |
| `seek_bench.sh` | Times "decode the frame at T" at 20 random frames, original vs proxy, and checks the landed frame. |
| `decode_bench.sh` | Times decoding a whole file (the CPU cost of playback). |
| `make_test_clip.sh` | Makes the synthetic VFR + rotation clip. |
| `naive_recipe_check.sh` | Negative controls: shows what breaks without the extra options. |
| `lib.sh` | Shared helpers, including the measurement-hygiene wait. |

Reproduce: `./make_test_clip.sh`, `./gen_bench.sh A.mp4 B.mp4`, then `./verify_proxy.sh SRC PROXY`,
`./seek_bench.sh SRC PROXY`, `./decode_bench.sh SRC PROXY`.

## 3. The ffmpeg commands

GPU path (what `make_proxy.sh` ran for clip A; `nice -n 19 ionice -c 3` in front):

```sh
ffmpeg -hide_banner -nostdin -y -loglevel error \
  -noautorotate \
  -hwaccel vaapi -hwaccel_device /dev/dri/renderD128 -hwaccel_output_format vaapi \
  -i VID_20261125_192216973.mp4 \
  -map 0:v:0 -an -sn -dn -map_chapters -1 \
  -fps_mode passthrough -enc_time_base:v demux -video_track_timescale 90000 \
  -g 15 -bf 0 \
  -vf scale_vaapi=w=960:h=540:format=nv12 \
  -c:v h264_vaapi -rc_mode CQP -qp 26 \
  out.partial.mp4            # renamed to out.mp4 only on success
```

CPU fallback (same options, different decode/scale/encode):

```sh
ffmpeg ... -noautorotate -i SRC \
  -map 0:v:0 -an -sn -dn -map_chapters -1 \
  -fps_mode passthrough -enc_time_base:v demux -video_track_timescale 90000 \
  -g 15 -bf 0 \
  -vf scale=960:540:flags=bicubic,format=yuv420p \
  -c:v libx264 -preset ultrafast -tune fastdecode -crf 23 out.partial.mp4
```

What each unusual option is for:

- `-fps_mode passthrough`: never drop or duplicate a frame; keep each frame's timestamp.
- `-enc_time_base:v demux`: the encoder counts time in the **source's** time base (1/90000 s). Without
  it, ffmpeg uses 1/(average frame rate), and every timestamp gets rounded to that grid.
- `-video_track_timescale 90000`: the MP4 track uses the same clock, so the proxy's PTS values are the
  *same integers* as the source's, not just the same times. The script reads the number from the source.
- `-bf 0`: `h264_vaapi` uses B-frames by default. Without them, decode order equals display order, there
  is no reorder delay, and a seek decodes fewer frames.
- `-noautorotate`: keep the picture in the source's stored orientation; ffmpeg then copies the rotation
  matrix into the proxy (see criterion 2). Note: in ffmpeg 9.1, `-autorotate 0` does **not** work. The
  option is a flag, and the `0` is read as an output file name. Use `-noautorotate`.
- Size: the shorter **stored** side becomes 540 and the other side keeps the aspect ratio, rounded to an even
  number (integer maths in the script). For 1920x1080 that is 960x540 stored, **540x960 displayed**.
- `-g 15`: a keyframe every 15 frames. Verified: max distance 15, every keyframe is an IDR frame.
- If VAAPI can't decode the source (the 10-bit HEVC test clip: "No support for codec hevc profile 2"),
  ffmpeg stops within about a second with an error, and `auto` falls back to libx264. Tested: the fallback
  proxy passes all checks.

## 4. Results per criterion

### Criterion 1: frame count and every timestamp equal: **PASS**

Method: `verify_proxy.sh` dumps the PTS of every packet (`ffprobe -show_packets`, sorted by PTS) **and**
of every decoded frame (`ffprobe -show_frames`, a full decode of both files). `ptstool.py compare` turns
each PTS into exact seconds (`pts × time_base` as a fraction) and compares them one by one.

| Source | Proxy | Frames source / proxy | Packet PTS | Decoded-frame PTS | PTS integers identical |
|---|---|---|---|---|---|
| Clip A | VAAPI | 6020 / 6020 | PASS | PASS | yes |
| Clip A | libx264 | 6020 / 6020 | PASS | PASS | yes |
| Clip B | VAAPI | 4052 / 4052 | PASS | PASS | yes |
| Clip B | libx264 | 4052 / 4052 | PASS | PASS | yes |
| Synthetic (599 distinct intervals, B-frames) | VAAPI | 600 / 600 | PASS | PASS | yes |
| Synthetic | libx264 | 600 / 600 | PASS | PASS | yes |
| 10-bit HEVC (fallback) | auto → libx264 | 90 / 90 | PASS | PASS | yes |

The 32 / 22 missing-frame gaps in clips A / B are preserved, and so is the synthetic clip's irregular spacing.
SSIM over every frame pair (criterion 2) also shows that frame N of the proxy *is* source frame N: a one-frame
shift would show up as a drop in the per-frame minimum.

#### 4.1 Negative control: `-fps_mode passthrough` alone is NOT enough

`naive_recipe_check.sh` runs the ADR 0002 recipe as written (passthrough, but no time-base options):

| Input | Proxy time base | Result |
|---|---|---|
| Synthetic irregular VFR | 1/27000000 (ffmpeg's choice, derived from the average frame rate) | **FAIL: 599 of 600 timestamps wrong**, e.g. frame 1 at 0.042344 s in the source, 0.033354 s in the proxy |
| First 10 s of clip B | 1/15360 (= 1/30 × 1/512) | passes, **by luck**: every source timestamp is a multiple of 1/30 s, which 1/15360 can represent |

This is probably why the earlier check recorded in ADR 0002 passed. A phone that writes timestamps off the
1/30 s grid (many do, especially when they record audio) would get a proxy whose frames are shifted
by up to half an average frame. That breaks "proxy frame N == source frame N" without any error message.

### Criterion 2: portrait proxy displays upright: **PASS**

**Chosen variant: carry the rotation metadata over** (stored pixels stay in sensor orientation, 960x540;
the proxy has the same display matrix, rotate 90, as its source). Verified for all proxies: rotation of
source and proxy are equal (90 = 90); seen the way a player sees it (ffmpeg applies each file's own matrix),
proxy and scaled source have the same size (540x960) and match frame by frame:

| Proxy | Mean SSIM (all frames) | Min SSIM |
|---|---|---|
| Clip A, VAAPI | 0.9772 | 0.9677 |
| Clip A, libx264 | 0.9762 | 0.9592 |
| Clip B, VAAPI | 0.9817 | 0.9689 |
| Clip B, libx264 | 0.9799 | 0.9523 |
| 10-bit HEVC → libx264 fallback | 0.9931 | 0.9925 |
| Synthetic, VAAPI / libx264 | 0.9776 / 0.9962 | 0.9744 / 0.9954 |

(An SSIM of 1.0 means identical; above about 0.95 means the same picture with mild compression loss. A sideways
proxy would have a different size and the comparison would not even run.) The side-by-side images
`media/*.compare.jpg` were also checked by eye: upright, same frame.

Why this variant and not "rotate the pixels, clear the metadata":

1. **One rule in the media layer, no special case.** ADR 0002 says rotation is read once per media item
   and applied, so frames always come out upright. The original *must* be rotated by our code anyway
   (the MVP plays originals). If the proxy carries the same rotation, the code that turns original frames
   upright turns proxy frames upright too. Rotation stays a property of the *media item*, not of
   whichever file happens to be decoded. With rotated pixels, the proxy would need a "rotation = 0, but
   the media item says 90" exception, and a mix-up double-rotates or doesn't rotate at all.
2. **The GPU path stays scale-only.** Rotating on the GPU needs `transpose_vaapi`. It works on this
   driver, but even then ffmpeg **kept** the rotate-90 matrix, so the result was double-rotated unless
   the matrix is cleared by hand. More options, more ways to get it wrong.
3. **ffmpeg's defaults are inconsistent here, so we must override them either way.** Found by
   experiment (`naive_recipe_check.sh` B and C): with default autorotate, the **software** path rotates
   the pixels and clears the matrix, but the **VAAPI** path silently does *neither* (it can't rotate
   GPU frames). Asking VAAPI for the "portrait" size 540x960 then squashes the landscape picture *and*
   keeps the rotate-90 matrix, so the result is sideways and distorted. `-noautorotate` in both paths
   gives the same result from GPU and CPU.
4. Every player still shows the proxy upright (they all honour the matrix), so a proxy opened by hand looks right.

Cost: playing the proxy needs a rotation at display time. That's free: the display does it on the GPU,
exactly like for the original.

### Criterion 3: generation speed and size: **PASS** (measured)

Method: `gen_bench.sh`. Each run waits until no heavy process runs and the CPU is ≥ 75 % idle
(`lib.sh wait_quiet`). The source is pre-read into the page cache, so this measures compute, not the SSD.
Each run is `nice -n 19 ionice -c 3`. Two rounds: round 1 at 02:53–02:55, round 2 at 12:31–12:34.
"CPU-s" = user + system CPU seconds; "cores" = CPU-s / wall time (4.0 = the whole machine).

| Clip (length) | Encoder | Wall s, round 1 / 2 | **Wall s per min of footage** | CPU-s per min | Avg cores | Proxy size | **MB per min** |
|---|---|---|---|---|---|---|---|
| A (3.36 min) | VAAPI | 13.02 / 12.89 | **3.87 / 3.83** | 2.27 / 2.29 | 0.6 | 70.0 MB | **20.8** |
| A | libx264 | 54.77 / 59.18 | **16.3 / 17.6** | 53.7 / 53.3 | 3.0–3.3 | 98.9 MB | **29.4** |
| B (2.26 min) | VAAPI | 8.73 / 8.92 | **3.86 / 3.94** | 2.28 / 2.32 | 0.6 | 41.4 MB | **18.3** |
| B | libx264 | 32.92 / 33.05 | **14.5 / 14.6** | 52.9 / 52.3 | 3.6 | 61.3 MB | **27.1** |

Load conditions: at the start of every run, CPU idle 89–96 % and no heavy process. The 1-minute load average
read 1.0–7.6 because the spikes running in parallel had finished jobs just before; idle % is the reliable
number. Round 2, clip A, libx264 waited 30 s for another agent's ffmpeg, and it is 8 % slower than round 1.
Its "after" sample was clean, but some overlap can't be ruled out.

In plain numbers: the GPU makes a proxy at about **15x real time (~465 frames/s)** and leaves the CPU
mostly free (0.6 of one thread). The libx264 fallback makes about **4x real time (~110 frames/s)** and
**takes the whole CPU** for that time. The original is 150 MB per minute (20 Mbit/s). A VAAPI proxy is
about 1/7 of that (2.8 Mbit/s), a libx264 ultrafast proxy about 1/5. One hour of phone footage would need
about 1.2 GB of VAAPI proxies.

### Criterion 4: seek cost, proxy vs original: **measured**

Method: `seek_bench.sh`. 20 random frames (seed 42), each fetched with
`ffmpeg -ss T -i FILE -frames:v 1 -f null -` (accurate seek: jump to the keyframe before T, decode forward).
Three rounds, interleaved, median per position. Each process also pays for starting ffmpeg and opening the file,
which the app pays only once. So a **baseline** (fetch the first frame at T = 0) is timed as well, and
**"extra" = seek − baseline** is close to what a seek costs inside the app. Correctness was checked
separately: **20/20 seeks landed on exactly the target frame, in the original and in the proxy, both clips.**

Frames decoded per seek (keyframe to target), mean: original A 18.2, B 14.6 (source GOP is 30 frames);
proxy 8.5–8.6 (GOP 15).

Extra time per seek in ms (median over the 20 positions; round 1 / round 2). In brackets: the 90th
percentile of the total time including process start.

| Mode | Clip A | Clip B |
|---|---|---|
| Original, software decoder, 4 threads | 112 / 100 (p90 349 / 336) | 92 / 85 (p90 331 / 313) |
| Original, software decoder, 1 thread | 276 / 250 (p90 595 / 571) | 188 / 182 (p90 532 / 510) |
| **Original, VAAPI decode + copy to RAM** (MVP path) | **27 / 22** (p90 191 / 179) | **22 / 15** (p90 181 / 173) |
| **Proxy (VAAPI-made), software, 4 threads** | **11 / 6** (p90 126 / 119) | **10 / 10** (p90 120 / 113) |
| Proxy, software, 1 thread | 9 / 11 | 14 / 14 |
| Proxy, VAAPI decode | 6 / 2 | 8 / 8 |
| Proxy made by libx264 (`fastdecode`), software, 4 / 1 threads | — | 2 / 2 |

Load: idle 87–97 % at the start of every run and no heavy process. Clip B round 1 ended with a busy CPU
(another job started), so it was re-run (round 2). The two rounds agree within a few ms.

Playback cost (`decode_bench.sh`, whole file decoded as fast as possible; CPU-seconds per minute of
footage, which is what real-time playback costs just for decoding):

| Mode | Clip A | Clip B |
|---|---|---|
| Original, VAAPI + copy to RAM | 6.3 CPU-s/min (11 % of one thread), 11.5x real time | 6.0 (10 %), 12.2x |
| Original, software | 36.9 (61 %), 6.1x | 35.8 (60 %), 6.3x |
| Proxy (VAAPI-made), software | 6.6 (11 %), 29x | 6.1 (10 %), 31x |
| Proxy, software, 1 thread | 4.7 (8 %) | 4.3 (7 %) |
| Proxy (libx264 `fastdecode`), software / 1 thread | — | 3.2 (5 %) / 2.3 (4 %) |

Idle 90–96 % before and after each run.

**What proxies buy on this laptop:**

- **While VAAPI decodes the original (this footage): almost nothing.** A seek on the original costs
  ~15–27 ms extra, on the proxy ~2–14 ms. Both fit within one frame at 30 fps (33 ms). Playback CPU is the
  same (~6 CPU-s per minute either way). The remaining benefits are smaller frames to copy and scale
  (0.8 MB vs 3.1 MB per NV12 frame) and less memory per cached frame.
- **When the original must be decoded in software, proxies matter a lot:** seeks drop from 85–276 ms (p90
  up to 0.6 s with one thread) to ~10 ms, and playback from 60 % of a thread to 5–11 %. On 2 cores, with
  the UI and audio running too, that is the difference between smooth and stuttering scrubbing.
- This matches ADR 0002's plan: proxies stay in phase 2, and are made **only when the GPU can't decode the
  source** (or it is above 1080p). 1080p 8-bit H.264/HEVC from the phone doesn't need them.

## 5. Surprises

1. **`-fps_mode passthrough` doesn't keep timestamps by itself** (4.1). The encoder's time base silently
   defaults to 1/(average frame rate). It only "worked" on the owner's clips because their timestamps sit on
   a 1/30 s grid.
2. **ffmpeg's autorotate behaves differently on GPU and CPU frames** (criterion 2, point 3). A naive VAAPI
   command produced a squashed, sideways proxy without any warning.
3. `-autorotate 0` is parsed as "flag, then output file named 0". Use `-noautorotate`.
4. `h264_vaapi` emits B-frames by default (`has_b_frames=1`); `-bf 0` turns them off.
5. **ffmpeg 9 writes the rotation into PNG files as EXIF orientation** when a frame still carries the
   matrix. A PNG made with `-noautorotate` looks upright in an image viewer even though its pixels are
   sideways. Don't trust PNG screenshots for orientation checks; the SSIM check above doesn't have this problem.
6. The GPU proxy is much faster than the ~190 frames/s noted in ADR 0002's earlier check: ~465 frames/s
   for H.264 1080p here.
7. **The owner's sample clips have no audio track** (one stream only). That's irrelevant for proxies
   (they have no audio anyway), but the A/V-sync work can't use these clips as audio test material.
8. A failed VAAPI attempt fails fast (decoder init, under ~1 s), so "try GPU, then CPU" costs almost nothing.

## 6. Recommendations

### For phase-2 task P2 (proxy generation in the app)

1. Use the command lines in section 3 as the template. Build them as an argument vector in Rust
   (`std::process::Command`), not as a shell string. Read the time base and size from our own probe
   (ADR 0002 per-media metadata), not by calling `ffprobe`.
2. **Required options:** `-noautorotate`, `-fps_mode passthrough`, `-enc_time_base:v demux`,
   `-video_track_timescale <source timescale>`, `-g 15`, `-bf 0`, `-an`. If the source time base isn't 1/N
   (not possible for MP4/MOV; MKV is 1/1000), skip the proxy and log why.
3. Write to `540p.partial.mp4`, rename on success, then write the `540p.json` sidecar (ADR 0004). Include
   the encoder used, time base, rotation, frame count and settings.
4. **Validate every proxy before using it, cheaply:** read the proxy's packet PTS list (demux only, no decode,
   well under a second) and compare it with the source's frame index, which the import job builds anyway.
   Also check that rotation and time base match the sidecar. On any mismatch, delete the proxy and use the
   original. A full decode check like `verify_proxy.sh` is too expensive to run every time, and with `-bf 0`
   the packet list *is* the frame list.
5. **The media layer applies the rotation of the media item** (read from the original) to frames from
   either file. On load, assert that proxy rotation == source rotation.
6. Fallback order: VAAPI (decode + `scale_vaapi` + `h264_vaapi`), then libx264. Possible later improvement,
   not measured: software decode + `hwupload` + `h264_vaapi` for sources the GPU can't decode but can
   encode the result of. That would cut the fallback's CPU use roughly in half. Measure before adding it.
7. **The libx264 fallback takes the whole CPU for ~15–18 s per minute of footage.** Run it with
   `nice -n 19` and `-threads 2`, and pause it during playback and export (the ADR already says one job at
   a time, paused during export). Prefer `ionice -c 2 -n 7` over `-c 3`: the idle I/O class can stall
   indefinitely while anything else reads the disk steadily (for example, playback).
8. Progress: `-progress pipe:1 -stats_period 0.5`, and compare the reported `frame=` with the frame count
   from the index (more accurate than time for VFR).
9. "Only when useful" rule, backed by numbers: make a proxy when the GPU can't decode the source (10-bit
   HEVC on the HD 520, AV1, VP9 profile 2, ProRes and so on) or when it is larger than 1080p. Skip it for
   8-bit H.264/HEVC ≤ 1080p.
10. Quality knobs (`-qp 26` VAAPI, `-crf 23` x264) are tunables. At 540p they give a mean SSIM of 0.976–0.996 against the scaled source (minimum per frame 0.95).

### Changes ADR 0002 needs (proposal, for the architect/owner)

The "Proxies" section should be amended:

- Replace "Timestamps passed through unchanged (`-fps_mode passthrough` …) … Verified above" with:
  timestamps are kept by `-fps_mode passthrough` **plus** `-enc_time_base:v demux` and
  `-video_track_timescale <source timescale>`. The earlier verification only held because the test clip
  was on a 1/30 s grid (evidence: section 4.1).
- Add "no B-frames (`-bf 0`)".
- Clarify rotation: "the proxy keeps the source's stored orientation and **the same rotation metadata**
  (`-noautorotate`); 540x960 is the *displayed* size of a portrait proxy, stored as 960x540 + rotate 90."
- Add: "a proxy is only used after its packet timestamps have been checked against the source's frame
  index."

None of this changes the architecture (still the ffmpeg CLI, still H.264/MP4/540p/GOP 15). It makes the
recipe precise.

## 7. Risks

- **Other phones/devices:** only one phone model (moto g54, H.264, 1/90000 time base) and synthetic clips
  were tested. Sources with edit lists (a non-zero start), negative timestamps or a 90/270 matrix *plus* a mirror flip
  weren't tested. The validation step in recommendation 4 is the safety net.
- **Driver dependence:** VAAPI results are for the Intel iHD driver on HD 520. A different driver may
  reject `-rc_mode CQP` or `-bf 0`; the CPU fallback covers that.
- **CLI timings include process start**, so "extra" seek time is an estimate. In-app numbers (persistent
  decoder, flushing on seek) may differ by a few ms. The relative picture (software original is 10–25x
  worse than proxy; VAAPI original is close to proxy) should hold.
- Measurements were taken with the page cache warm. A cold first read of a 150 MB/min file from the SSD adds
  I/O, but proxy generation reads at ~38 MB/s at most, which a laptop SSD handles easily.
