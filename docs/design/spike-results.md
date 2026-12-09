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
