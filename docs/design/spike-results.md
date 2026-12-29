# Spike results (Wave 0)

Three short experiments ("spikes") tested the riskiest assumptions of ADRs 0002 and 0003 on the owner's laptop
(i5-6300U, Intel HD 520, PipeWire) and the owner's real clips, before the real build starts. The full reports,
with every number and method, are in the spike folders:

- [`spikes/decode-show/RESULTS.md`](../../spikes/decode-show/RESULTS.md): S2, decode and show
- [`spikes/av-sync/RESULTS.md`](../../spikes/av-sync/RESULTS.md): S3, audio clock / A/V sync
- [`spikes/proxy/RESULTS.md`](../../spikes/proxy/RESULTS.md): S4, proxies

Spike code is throwaway reference code. The real crates port the parts named below.

## The owner's sample files

| File | What it is |
|---|---|
| `VID_20261125_192216973.mp4` | Phone, **H.264** High 1080p 8-bit, portrait (rotation 90), variable frame rate (avg 29.8 fps), 1 s GOP, no B-frames, **no audio track**, 202 s |
| `VID_20261130_212515820.mp4` | Same format, 136 s |
| `b72prj.gif`, `Holland_kickdown.gif` | 360×202, 20 fps |

The plan assumed HEVC; the phone records **H.264**, which is even easier for this laptop. HEVC was tested on a
generated clip.

## Verdicts

| Spike | Verdict |
|---|---|
| **S2 decode and show** | **PASS.** Portrait clips play upright with exact colours; 20 random seeks per file land on exactly the right frame (checked by timestamp *and* pixel checksum) for phone clips, HEVC, GIF and WebP, hardware and software. **Proxies needed in the MVP: NO.** |
| **S3 audio clock** | **PASS** for sync: worst A/V offset 17.6 ms over 60 s (limit ±40 ms), audio never stutters under heavy CPU load. Pause, seek and overload only pass **with changes to ADR 0003** (below). |
| **S4 proxy** | **PASS**: every frame and timestamp identical to the source, portrait stays upright. Needs **three ffmpeg options ADR 0002 didn't list**. Proxies buy almost nothing while the GPU can decode the original. |

## Key numbers

| Measurement | Result |
|---|---|
| Playing a phone clip at preview size, GPU decode (VAAPI) | 29.9 fps, 0 dropped, **≈ 25–28 % of one core** (≈ 7 % of the machine) |
| Same, forced software decode | 29.9 fps, 0 dropped, 70–86 % of one core |
| Time to show a frame after a jump (seek), GPU | median 37 ms, max 54 ms |
| Same, software | median 222 ms, max 434 ms |
| Building the frame index of the 505 MB clip | 1.2 s (first time), 0.5 s (cached) |
| A/V offset over 60 s (PipeWire, HDMI) | 9.3–10.1 ms, stable within ≈ 1 ms |
| Proxy generation (GPU / CPU fallback) | 3.9 s / 15–18 s of work per minute of footage |
| Proxy size | ≈ 20 MB per minute (source: 150 MB per minute) |

## Proxy decision

**Proxies stay in phase 2 (P2).** The escape hatch (over ~60 % CPU or under 24 fps) isn't close on the owner's
footage. When P2 comes, proxies are made only for files the GPU can't decode (10-bit HEVC, AV1, …), long-GOP
files, or sources above 1080p, using the corrected recipe from S4.

## ADR amendments (approved by the owner, applied on 2026-12-02)

Applied in place in [ADR 0002](../adr/0002-media-backend.md) and [ADR 0003](../adr/0003-preview-and-playback.md)
(each has an "Amendments (2026-12-02, after Wave 0 spikes)" section), and in [`mvp-plan.md`](mvp-plan.md) (C1,
M1, M2, A7a, A7b, E2, E3, P2, P8).

**ADR 0002 (media backend)**
1. Context: the owner's phone records H.264 (High, 1 s GOP, no B-frames), not HEVC.
2. Proxy recipe: `-fps_mode passthrough` alone is **not enough**. In a test it got 599 of 600 timestamps wrong on a
   real VFR clip. Required: `-noautorotate -fps_mode passthrough -enc_time_base:v demux
   -video_track_timescale <source> -g 15 -bf 0 -an`. Proxies keep the source's stored orientation plus its
   rotation metadata (stored 960×540 + "rotate 90", displayed 540×960).
3. Duplicate timestamps really occur. Tie-break for "largest PTS ≤ t": the last frame in decode order wins.
4. Animated WebP can't seek (reopen the file instead), and ffprobe misreports its pixel format.
5. Proxy trigger: files VAAPI can't decode, long GOPs, or above 1080p.

**ADR 0003 (preview and playback)**
1. Audio output: cpal's **PipeWire host first, ALSA as fallback**, with the clock anchored on cpal's callback
   timestamp. Measured jitter: ±0.04 ms vs up to 29 ms with ALSA, which also ran backwards. The PulseAudio host is unusable.
2. Pause: **fade out 5 ms, then stop the stream**. A plain `pause()` causes a click and repeats part of the sound.
3. Seek: fade out, discard old audio, **wait for 2 buffers of new audio**, then fade in. Audio-ring items carry the
   seek generation and media position.
4. Late frames: the **decoder** drops frames that would be late, not only the presenter. Otherwise video drifted
   16 s behind in 60 s under overload. Never skip frames during seek pre-roll.
5. Show the frame for GTK's **predicted presentation time**, not "now". Never time video by the wall clock; the
   audio device runs 9–13 ppm fast.
6. Colour: tag SDR preview textures with the **sRGB transfer** (keeping the file's primaries, matrix and range).
   Otherwise GTK brightens mid-tones (grey 125 shows as 137) and the preview wouldn't match exports in other players.
7. CPU budget: the GPU→RAM copy (7–9 ms) and downscaling (4.5 ms) cost more than decoding. Scaling and rotating on
   the GPU (`scale_vaapi`, `transpose_vaapi`) cuts CPU per frame about 5x. Optional, for M2 or Q4.

**Plan / code rules**
- C1: tick maths overflows i64 (ns × ticks/s at ≈ 45 ms). Use i128 for these products and enable `overflow-checks`
  for `cts-core`. This was a real bug in the spike.
- M1, M2, A7a, A7b, E2, E3: port the named spike parts (see each RESULTS.md, "Recommendations").

## Owner questions from the spikes (answered at the step-04 checkpoint)
- Bluetooth headphones add ≈ 200 ms of latency. Should there be a per-device audio offset setting?
  **Answer: later (phase 2, plan item P8).** The MVP uses the latency the device reports.
- The sample clips have no audio track. Are they time-lapses? **Answer: yes**, they are time-lapses, hence no
  audio. The A/V tests keep using generated media.

## Q4: performance pass (2026-12-29)

**Verdict: the UI never blocked for more than 100 ms, except once: the very first time the editor is drawn, for about
0.9 s.** Playback on the GPU costs about a third of one core and drops nothing. The proxy decision above stands.

**Conditions.** i5-6300U (2 cores, 4 threads), HD 520, 16 GB, SATA SSD with ext4, on mains power, governor
`powersave`. Release builds. The machine was **not idle**: other desktop programs kept roughly a third of the CPU busy, so an idle
machine should do a little better. All clips are generated (1080p, 30 fps, 8-bit, test picture with noise): H.264 at 20 Mbit/s with a
1 s GOP and no B-frames, HEVC at 15 Mbit/s with a 1 s GOP and 3 B-frames. The H.264 encoder ran in its fastest mode,
which makes software decoding easier than real phone clips do (S2 measured 70–86 % there).

### Playback, 10 s each

Engine alone, without a window. "CPU" is the whole process, as a share of one core.

| Clip | Decoder | Preview | On time / late / dropped | CPU |
|---|---|---|---|---|
| H.264 | GPU | 960×540 | 300 / 0 / 0 | 31 % |
| H.264 | GPU | 1920×1080 | 300 / 0 / 0 | 36 % |
| H.264 | software | 960×540 | 300 / 0 / 0 | 35 % |
| HEVC | GPU | 960×540 | 300 / 0 / 0 | 26 % |
| HEVC | software | 960×540 | 300 / 0 / 0 | 103 % |

### Random seeks in a 5 minute clip

From the command to the exact frame. 150 seeks each on the GPU, 50 in software.

| Clip | Decoder | Preview | Median | 95 % | Max |
|---|---|---|---|---|---|
| H.264 | GPU | 960×540 | 27 ms | 45 ms | 65 ms |
| H.264 | GPU | 1920×1080 | 31 ms | 52 ms | 69 ms |
| H.264 | software | 960×540 | 123 ms | 181 ms | 214 ms |
| HEVC | GPU | 960×540 | 51 ms | 85 ms | 98 ms |
| HEVC | GPU | 1920×1080 | 58 ms | 92 ms | 101 ms |
| HEVC | software | 960×540 | 512 ms | 765 ms | 807 ms |

Dragging the playhead over the whole HEVC clip in 3 s: 60 frames shown on the GPU, 6 in software. The last frame came 86 ms
(GPU) and 537 ms (software) after letting go.

### Opening a long file (HEVC, 35 min, 4.1 GB)

The file was dropped from the page cache before each run, except where it says "cached". Two runs each gave the same to within 0.1 s.

| Step | Time |
|---|---|
| Import (facts and frame index) | 7.7 s |
| First picture, without a saved index: the old behaviour on **every** start of the app | 7.7 s (6.5 s cached) |
| First picture, with the saved index | **0.11 s** |

This was the worst offender: imports saved the frame index, but nothing read it. The engine now uses it if the file still
has the fingerprint from the import and the index fits (version, stream, size, start). Otherwise it builds a new one and
saves it in the background.

### UI thread with a 500-clip project

The real window, 1280×720, playing through the real audio engine into nothing. The compositor is **headless** (weston, GL on the same GPU,
60 Hz): not a real display, and the drags are the real drag code fed with pointer positions, not a real mouse.
"Work" is the time per window frame on the UI thread, "blocked" how long the main loop kept an urgent event waiting.

| Scenario | Work: median / 99 % / max | Blocked: max |
|---|---|---|
| Opening the project, first time in the process | 0.8 / 20 / 74 ms | 72 ms |
| Idle, 5 s | no frames drawn | 0.9 ms |
| Moving a clip, default zoom | 0.9 / 2.4 / 3.4 ms | 6.5 ms |
| Moving a clip, all 500 visible | 2.0 / 3.6 / 4.7 ms | 3.9 ms |
| Trimming with preview | 0.7 / 4.0 / 5.3 ms | 5.2 ms |
| Playing | 1.1 / 3.6 / 5.1 ms | 4.3 ms |
| Moving a clip during an export | 1.3 / 5.2 / 9.4 ms | 5.6 ms |
| Playing during an export | 1.8 / 10.2 / 13.3 ms | 12.3 ms |
| Moving clips while a 4.1 GB file is imported and copied (23 s) | 2.7 / 7.8 / 13.0 ms | 12.2 ms |
| Closing the project | 0 / 0 / 3.1 ms | 3.0 ms |

**The exception:** with an empty shader cache, opening the first project blocked the window for 880–920 ms, and the next frame took another
310–350 ms. With the cache filled it is 70 ms, so this is almost certainly the graphics driver compiling GTK's
shaders. It should happen once per user, and again after a driver or GTK update.

### Memory

Each round opens the 500-clip project, does 60 edits with undo and seek, plays 1 s and closes it again. Private memory (`RssAnon`) after closing: 138 MiB
after round 1, 168 MiB after round 16, 169 MiB after round 34 (about 2000 edits). It levels off. Opening and closing alone,
60 times, stays at 86 MiB from round 2 on (with one malloc arena).
**This is a loop of under two minutes, not the hour of editing in the plan.**

### Follow-ups
- First start: draw the editor once behind the start view, so the shaders are compiled before a project is opened.
- Not measured: real clips, a real display and mouse, a real sound device, an hour of editing, a slow or network drive.

### Repeat it
- Engine: `cargo test --release -p cts-engine --test playback -- --ignored --nocapture --test-threads 1 measure_playback`
  (or `measure_seeks`, `measure_dragging`, `measure_opening_a_long_file`; the last needs `CTS_LONG_FILE` and `CTS_STEP`).
- UI and memory: `crates/cts-app/src/preview/perf_tests.rs`, see the comment at its top.
