# Spike S3: audio clock: results

**Task:** S3 in `docs/design/mvp-plan.md` (ADR 0003, follow-up "spike 2").
**Date:** 2026-12-01 · **Agent:** media-engineer (Opus) · **Code:** this folder (throwaway, kept for reference).

## Verdict in short

| Done-criterion | Result |
|---|---|
| Flash+beep clip stays within ±40 ms for 60 s | **PASS.** Worst offset **17.6 ms** over all 60 s runs (HDMI and Bluetooth, both audio hosts, with and without CPU load). With the recommended setup (PipeWire host, "stream" anchor) the offset sits in a band about **1 ms** wide (9.3–10.1 ms on HDMI, 8.4–8.7 ms on Bluetooth). |
| Pause doesn't glitch | **PASS with "fade out, then stop the stream"** (no clicks, no repeated or stale audio). **FAIL with a plain `stream.pause()`**, which is what ADR 0003 literally says: on resume a part of a beep was heard twice, and a 3.5 ms stale fragment came out with a click. |
| Seek doesn't glitch | **PASS** after one fix found by this spike: wait until enough new audio is queued before starting it. |
| Under CPU load, video skips and audio stays smooth | **PASS for audio**: no underrun, no click, every beep exactly 1000 ms apart in every run, even with 8 busy threads. **Video stays in sync only if the decoder also drops late frames.** With the ADR's presenter-only skipping, video was 16 s behind after 60 s when decoding couldn't keep up. With decoder-side dropping it stays bounded (median 40 ms behind in a deliberately overloaded case). |

The audio-master clock design of ADR 0003 works. The spike found five places where the ADR should say
something different or more precise (section "Proposed changes to ADR 0003").

## Setup

- Laptop: i5-6300U (2 cores / 4 threads), Intel HD 520, Arch Linux, kernel 7.3.6, PipeWire 1.6.12.
- Rust 1.92, `cpal` 0.18.2, `rtrb` 0.4.1, `ffmpeg-next` 9.1.0 (`ffmpeg-sys-next` 9.1.1) on FFmpeg n9.1.
- **No system package was missing.** ALSA headers (`alsa-lib`), PipeWire headers (`pipewire`) and clang were
  already installed, so cpal's optional `pipewire` feature builds too.
- Output devices: the **HDMI** sink (a monitor on HDMI-A-2) for everything that is recorded and audible, and the
  owner's **Bluetooth headphones** (CMF Headphone Pro) for two runs at **volume 0**. Volume 0 means the stream
  sends only zeros, so nothing extra is heard, but the timing is exactly the same. The owner was using the
  headphones, so no audible test ran on them.
- Test clip `media/flashbeep.mp4` from `gen-media.sh`: 60 s, 1280×720, 30 fps H.264 with B-frames, keyframe every
  2 s; AAC 48 kHz stereo. Black video with **one white frame at every whole second**; silence with a
  **100 ms 1 kHz beep starting at every whole second** (generated per sample with `aevalsrc`).
  Checked with ffprobe/ffmpeg: 60 flash frames at exactly N.000 s, and after AAC decoding every beep onset is
  within 1 sample of N × 48000. The spike decodes the clip in-app and checks the same: first audio pts = 0, so
  FFmpeg removes the AAC encoder delay correctly.
- Generated media, recordings and logs live in `media/`, git-ignored by `spikes/av-sync/.gitignore`
  (`/media/`, `/target/`) and also by the root `*.mp4`/`*.wav` rules. Checked with `git check-ignore`.
  The spike needs its own `.gitignore` because the root one only ignores `/target/` at the top level.

### Measurement hygiene

Two other spikes (decode-show, proxy) ran ffmpeg and cargo on the same laptop at the same time, and the owner
was watching videos. The final runs therefore used a runner that:
1. waits for 20 s without any `ffmpeg`, `rustc` or `cargo` process, and **repeats a run** if one appears while
   it runs (3 runs had to be repeated);
2. checks the recording of every run: if anything louder than our beeps is in it (another app's sound), the
   recording is **deleted** (it is private) and the run repeated.

Two cells come from an earlier matrix (02:52–03:02), because the ALSA host always plays on the system default
device, and by then that was the Bluetooth headphones:
¹ the whole run is from the earlier matrix, while the other spikes were also using the CPU;
² the recording check is from the earlier matrix (the clean run's recording contained another app's audio).
The earlier matrix gave the same verdicts everywhere. Contention only widened the clock-step tails a little.

## What the spike does

```
 audio-decode thread ──rtrb ring (0.5 s of AudioFrame{generation, left, right, pos})──► cpal callback ──► device
       ▲ Seek{generation,target}                                                          │ publishes Anchor
 control ("UI") thread ──────────────────────────────────────────────────────────────►  AudioClock (seqlock)
       ▼ Seek{generation,target}                                                          │ reads
 video-decode thread ──bounded queue (6 frames)──► presenter, 60 Hz ticks ("headless display") ─► log
```

- **Audio clock** (`src/clock.rs`). After every buffer, the callback publishes an *anchor*:
  "media sample `pos` is audible at wall time `t`", where `t` = a reference instant + the latency cpal
  reports (`playback − callback`). Anyone can then compute the audible position at any moment:
  `pos + (now − t) × 48000`, clamped between a *floor* and a *ceiling*:
  - the floor is raised at start, after a seek, after a resume and after an underrun, so the clock **waits**
    until the new audio is really audible instead of running ahead;
  - the ceiling is the end of the audio handed over so far, so if the ring runs dry the clock **stops**
    and video waits for audio.
  The values are shared through a *seqlock* (a counter plus atomics), so the real-time callback never waits on a
  lock. No `unsafe`.
- **Two choices of reference instant** (`--anchor`): `now` = when the callback runs; `stream` = cpal's own
  callback timestamp (for PipeWire: the start of the audio cycle), converted to our clock once.
- All media times are integer **ticks** (254,016,000,000 per second, ADR 0005). 1 audio sample = 5,292,000
  ticks exactly, and video pts are converted with i128 maths. Floats appear only in the printed report.
- **Seek**: every frame in the audio ring carries the seek *generation*. On a seek the callback fades the old
  audio out over 5 ms, throws away the rest of the old generation still in the ring, waits until at least two
  buffers of the new generation are queued, and fades the new audio in. Video frames carry the generation too,
  and the presenter drops old ones.
- **Presenter** (`src/present.rs`). Every 16.67 ms it reads the clock, takes the newest queued frame with
  `pts ≤ clock`, drops older due frames ("late frames are skipped"), and logs what it "shows".
- **Video decoder** (`src/video.rs`) holds each frame until the next one is decoded, because only then is it
  known when the frame ends. If the next frame will already be due by the time this one has been
  converted/uploaded, the frame is dropped before doing that work. If it falls more than 150 ms behind, it stops
  decoding non-reference frames until it has caught up (never during seek pre-roll).
- **Pause**, three strategies (`--pause-mode`): `soft` (fade out, keep the stream running with silence),
  `stop` (`stream.pause()` at once; resume = seek to the frozen position) and `hybrid` (fade out, then
  `stream.pause()` once the clock shows the fade has been heard; resume = `play()` + fade in).

## How it was measured

- **A/V offset per beep** = wall time the presenter first shows the flash frame − wall time the first beep
  sample becomes audible according to the device's latency report. Positive = video late. A real display adds
  its own scan-out delay on top (up to one refresh, 16.7 ms at 60 Hz), which a headless run cannot see. The
  headless offsets of 0–17 ms are mostly the 60 Hz tick grid; each run lands at a different place in that band.
- **What actually left the computer** (`scan-audio`): during every HDMI run, `parecord` recorded the HDMI sink
  monitor (what PipeWire sends to the sound card), and the spike analysed the recording. It checks every beep
  for length (100 ms), spacing (1000 ms), partial beeps that the scenario doesn't explain (stale audio) and
  **clicks** (a jump between two samples bigger than a 1 kHz sine can make). Beep level −40 dBFS, so the tests
  stayed barely audible.
- **Pause/seek scenario**: pause in the middle of a beep for 1.5 s; seek exactly onto a beep (20.0 s); seek into
  the middle of a beep (40.05 s); seek backwards (10.5 s); pause in silence for 1 s.
- **CPU load**: 8 busy-loop threads at normal priority on the 4 hardware threads. In addition, `--prepare-ms 45`
  makes each video frame cost 45 ms extra, as if conversion/upload were slow, so video *cannot* show all
  30 fps (at most about 22 fps).
- **Limit of the method:** nobody measured the sound acoustically. If a device misreports its latency, the real
  offset differs from the table by that error. On HDMI the reported latency is plausible (two or four
  PipeWire periods). On Bluetooth the two hosts disagree by 16 ms (see below).

## Numbers

| Run (HDMI unless noted) | Offset ms min / median / max (beeps) | Clock steps ms | Clock went backwards | Latency ms | Underrun frames | Lag p99 ms | Video decoded / shown / dropped by decoder / skipped by presenter | Recording: full/partial beeps, clicks |
|---|---|---|---|---|---|---|---|---|
| PipeWire, anchor now | 12.00 / 12.45 / 12.75 (59) | −1.55 … +1.56 | 0× | 85.33 | 0 | 33.33 | 1800 / 1800 / 0 / 0 | 60/0, 0 |
| PipeWire, anchor stream | 9.32 / 9.80 / 10.07 (59) | −0.04 … +0.01 | 0× | 85.33 | 0 | 33.33 | 1800 / 1800 / 0 / 0 | 60/0, 0 |
| ALSA (pipewire-alsa), anchor now | 1.88 / 6.77 / 13.90 (59) | −7.77 … +22.36 | 1× (−5.7) | 37.9 (0–48.5) | 0 | 33.33 | 1800 / 1800 / 0 / 0 | 60/0, 0 ² |
| Pause+seek, hybrid pause | 6.34 / 8.59 / 13.92 (18) | −0.07 … +0.01 | 0× | 85.33 | 0 | 30.79 | 636 / 585 / 0 / 0 | 18/3, **0** |
| Pause+seek, soft pause | 0.31 / 12.28 / 15.26 (18) | −0.05 … +0.01 | 0× | 85.33 | 0 | 31.98 | 636 / 585 / 0 / 0 | 18/3, **0** |
| Pause+seek, stop pause | 3.40 / 9.61 / 16.48 (18) | −0.74 … +0.01 | 0× | 85.33 | 0 | 33.07 | 745 / 587 / 0 / 0 | 19/3, **1** (+ replayed audio) |
| PipeWire, 8 busy threads | 0.62 / 1.21 / 3.88 (59) | −8.44 … +0.01 | 0× | 85.33 | 0 | 33.33 | 1800 / 1800 / 0 / 0 | 60/0, 0 |
| ALSA, 8 busy threads ¹ | 0.20 / 12.71 / 17.57 (59) | −10.67 … +29.05 | 1× (−11.0) | 37.9 (0–57.3) | 0 | 33.33 | 1800 / 1800 / 0 / 0 | 60/0, 0 |
| PipeWire, 8 threads + video 45 ms/frame | 8.74 / 39.83 / **42.33** (41) | −3.60 … +0.01 | 0× | 85.33 | 0 | 106.87 | 1800 / 1175 / 625 / 0 | 60/0, 0 |
| Same, decoder drops switched off | 193 / 8246 / **16294** (45) | −3.15 … +0.01 | 0× | 85.33 | 0 | 15833 | 1364 / 1362 / 0 / 0 | 60/0, 0 |
| **Bluetooth**, PipeWire, anchor stream, 20 s, volume 0 | 8.38 / 8.45 / 8.65 (19) | −0.16 … 0.00 | 0× | 212.83 | 0 | n/a | 600 / 591 / 0 / 0 | not recorded |
| **Bluetooth**, ALSA, anchor now, 20 s, volume 0 | 7.34 / 11.80 / 14.44 (19) | −3.19 … +11.03 | 4× (−5.9) | 196.9 (0–201.8) | 0 | n/a | 604 / 595 / 0 / 0 | not recorded |

Column meaning: *offset* = flash shown − beep audible (beeps exactly at a playback start or seek target are left
out, see surprise 10). *Clock steps* = how far each new anchor lands from where the previous one predicted it,
i.e. how much the clock jumps at a callback. *Lag p99* = how stale the frame on screen is compared with the
clock, 99th percentile; 0–33.3 ms means the right frame is on screen. *Recording*: the partial beeps in the
pause/seek runs are the expected ones (pause and seek points); see "Surprises" for the stop-pause glitches.
Other numbers: the audio device's clock ran **+9 to +13 ppm** fast against the system clock (HDMI, PipeWire host, 58 s fits; about 0.5–0.8 ms per minute). The ALSA host's wobbling delay makes its estimate meaningless (+95 ppm).
Pause took effect **96–111 ms** after the key press on HDMI (85 ms latency plus up to one 43 ms period). On
Bluetooth expect about 250 ms (not measured audibly).

## Surprises

1. **The ALSA host reports a wobbly latency.** Through pipewire-alsa, cpal's reported delay is **0 for the first
   callbacks**, then saw-tooths between about 16 and 48 ms, jumping by a whole period (10.7 ms) every ~1.5 s
   although the sound doesn't jump. So the clock steps by up to 22–29 ms now and then and sometimes goes
   **backwards** (up to 11 ms here, 28 ms in one earlier run). Because of the 0 at the start, playback starts with
   video slightly ahead (+15 ms instead of the expected −100 ms). On Bluetooth the ALSA host also logged
   `snd_pcm_avail_delay failed: I/O error (5)` 24 times in the first 220 ms (292 times in an earlier 8 s run). It
   still passes ±40 ms, but the PipeWire host is far steadier: constant latency, clock steps < 0.2 ms.
2. **Where the timestamp comes from matters.** With the PipeWire host, "now, when the callback runs" includes
   1–4 ms of thread-scheduling noise. Using cpal's own callback instant (start of the PipeWire cycle), mapped to
   our clock with a slowly leaking minimum, cuts clock steps from ±1.6 ms to ±0.04 ms.
3. **cpal's PulseAudio host is unusable as-is:** it asked for a 2 s first buffer (96,000 frames), reported 2 s
   latency and ran the 0.5 s ring dry immediately. It would need `BufferSize::Fixed`; not worth it next to the
   PipeWire host.
4. **Plain `stream.pause()` glitches**, and that is the ADR's wording. PipeWire keeps what is already queued and
   plays it on `play()`. In the recording: after resume-by-seek, part of beep 3 was **heard twice** (46 ms), and
   after the second pause a **3.5 ms stale fragment of beep 14 with a click** came out before the correct audio.
   `soft` and `hybrid` pause: 0 clicks, every partial beep explained by the scenario.
5. **Pause and seek take effect one device latency later** (96–111 ms on HDMI here, about 250 ms on Bluetooth):
   the audio already queued in the device has to play out. With the audio clock, video keeps moving until the
   sound stops, so both freeze together. That is correct for sync, but it is UI latency the owner may notice,
   especially on Bluetooth.
6. **Seek could leave a 5.7 ms hole.** The first version started the new audio when only 1,536 frames were
   queued and ran dry a few ms later (seen in the recording as a 104 ms "beep" with a gap). Fixed by waiting for
   two buffers of new audio first. 0 underruns afterwards.
7. **Presenter-only frame skipping is not enough.** When video can't keep up, the presenter can only pick
   among frames it has. Without decoder-side dropping, video was 2.5 s behind after 10 s and 16.3 s behind after
   60 s, while the audio was perfect. With decoder-side dropping it stays bounded: median 40 ms, max 42 ms behind,
   in a case where each frame costs 45 ms (more than the 33 ms frame interval). This is about the physical limit:
   the frame on screen can't be fresher than the time it takes to prepare one.
8. **Skipping non-reference frames during seek pre-roll breaks frame accuracy.** The first version switched on
   `skip_frame = NonReference` because pre-roll frames looked "late" compared with the seek target. If the target
   frame is a B-frame, the wrong frame would be shown. Fixed: catch-up only applies to frames at or after the
   target.
9. **Integer overflow with ticks.** `lead_ns as i64 * TICKS_PER_SECOND` (45 ms in ns × 254·10⁹) is larger than
   `i64::MAX`. Release builds wrap silently, so the decoder computed a *negative* lead and kept frames that
   were already late (median 106 ms behind instead of 40). Fixed with i128, and the spike now builds with
   `overflow-checks = true`. With 254 billion ticks per second, `ticks × nanoseconds` never fits in i64.
10. **Frames at a playback start or seek target show up 100–290 ms before their sound.** The target frame
    appears immediately (good: you see where you seeked), while the audio needs the device latency to start.
    Expected, and left out of the offset statistics. The motion after it is in sync.
11. **A normal-priority cpal thread was enough** under 8 busy threads: no underruns, no clicks, without cpal's
    `realtime` feature. The 0.5 s ring and PipeWire's own real-time thread absorb the scheduling noise.
12. With the ALSA host the output device is always the system default. `PIPEWIRE_NODE=...` is ignored, so an
    early smoke test meant for HDMI played (quietly, −40 dBFS, 8 s) on the owner's headphones. The PipeWire
    and PulseAudio hosts can choose a device by name.

## Recommendations for E2 (playback engine) and E3 (audio output, preview)

**E3, audio output**
1. Use the **cpal PipeWire host** (`features = ["pipewire"]`), and fall back to the ALSA host if it can't connect.
   Anchor the clock on cpal's **callback instant**: map it to `Instant` once with a slowly leaking minimum of
   `now − callback_instant`, then add `playback − callback`. See `audio.rs`.
2. If the ALSA host is in use: ignore the first callbacks' zero delay, never let the clock go backwards, and slew
   small corrections over ~100 ms instead of jumping.
3. Ring items carry the **seek generation** and the **media position** (the spike's `AudioFrame` is 24 bytes per
   stereo frame, which is fine at 48 kHz). The callback fades stale audio out over 5 ms, discards the rest, waits
   until ≥ 2 callback buffers of the new generation are queued, then fades in.
4. **Pause = fade out (5 ms), stop the stream once the clock shows the fade has been heard; resume = `play()` +
   fade in.** No seek on resume, so nothing is repeated or lost. `soft` (silence without stopping) also works,
   but it keeps the device (and a Bluetooth link) busy, so use it at most for very short pauses.
5. Don't count end-of-file starvation as an underrun; the decoder signals EOF.
6. Show the device latency in a debug overlay. A per-device **audio offset** setting, as other editors have, is
   cheap insurance for Bluetooth devices that misreport latency (owner decision, backlog).
7. Keep `rtrb` and polling as in the spike (the decoder sleeps 2 ms when the ring is full). Wakeups were never a
   problem.

**E2, playback engine**
1. The decoder thread must drop frames that will be out of date when they are ready
   (`next.pts ≤ clock + expected prepare time`, with a running average of the measured convert+upload time), and
   switch to `skip_frame = NonReference` when it is more than ~150 ms behind, **never during seek pre-roll**.
2. After a seek, let the clock start only when the video decoder has the target frame and a few frames after it
   queued, not only the audio. After a backward seek from a keyframe 0.5 s earlier, two ticks showed a frame
   one frame too old.
3. Keep the rule "hold the clock at the seek target until the new audio is audible": the target frame shows at
   once, and the motion starts in sync with the sound.
4. Time maths: anything that multiplies ticks by nanoseconds or sample counts by ticks goes through i128 (as
   `time.rs` does). C1 should turn on `overflow-checks` for `cts-core` in release builds, or use checked maths.

**E3, preview widget**
1. Pick the frame for the time it will actually be **on screen**: `clock(predicted presentation time)` from
   GTK's frame clock (`gdk::FrameClock` timings), not `clock(now)`. In the headless run the offset was 0…+17 ms
   (the tick grid). A real display adds up to one more refresh of scan-out, which this cancels.

## Proposed changes to ADR 0003 (owner decides)

These are architecture decisions, so they are proposals, not done silently:

1. **Audio host:** the ADR says "cpal ALSA host by default (via pipewire-alsa)". Proposal: **PipeWire host
   first, ALSA fallback.** Reason: steady latency report, clock steps < 0.2 ms, device choice by name. The ALSA
   path showed a latency of 0 at start, saw-tooth jumps, backward clock steps and an error burst on Bluetooth.
   Cost: the `pipewire` crate builds against libpipewire (installed) and needs clang (already required).
2. **Pause:** replace "Pause freezes the clock and stops the audio stream" with "Pause fades the audio out; the
   clock freezes when the faded audio has been heard; then the stream is stopped. Resume starts the stream and
   fades in." Mention the pause latency (about one device latency).
3. **Late frames:** add "The decoder drops frames that can't be on time and skips non-reference frames to catch
   up (never during seek pre-roll). The presenter's newest-due-frame rule alone can't keep video in sync when
   decoding or uploading is too slow."
4. **Presentation time:** "pick the frame for the frame clock's predicted presentation time".
5. **Audio ring contents:** the "rtrb ring" items carry the seek generation and the media position; this is how
   seeks avoid stale audio and how the clock knows the exact position.

## Reproduce

```sh
cd spikes/av-sync
./gen-media.sh                                                   # media/flashbeep.mp4
cargo run --release --features pipewire -- devices               # list output devices per host
cargo run --release --features pipewire -- play --host pipewire --device HDMI --anchor stream
cargo run --release --features pipewire -- play --host pipewire --device HDMI --anchor stream \
    --scenario pause-seek --pause-mode hybrid
SINK=<pactl sink name> ./run-tests.sh                            # matrix with sink-monitor recordings
cargo run --release --features pipewire -- scan-audio media/logs/pw-sync.wav
```

`play` options: `--host alsa|pipewire|pulseaudio`, `--device <part of the name>`, `--anchor now|stream`,
`--scenario sync|pause-seek`, `--pause-mode soft|stop|hybrid`, `--load <threads>`, `--prepare-ms <ms>`,
`--no-decoder-drops`, `--volume <gain>` (0 = silent, timing unchanged), `--seconds <s>`, `--csv <prefix>`.
`run-tests.sh` records the monitor of `$SINK` (default: the default sink), so other apps playing on that sink
end up in the recording: pick an otherwise idle sink.
