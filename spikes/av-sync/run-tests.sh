#!/usr/bin/env bash
# !!! PRIVACY WARNING: this script records the monitor of a PulseAudio/PipeWire sink with parecord,
# !!! i.e. EVERYTHING that sink plays (browser, music, calls) while it runs, and it plays test beeps.
# !!! Only run it with SINK set to a dedicated null sink, e.g.:
# !!!   pactl load-module module-null-sink sink_name=cts_test && SINK=cts_test ./run-tests.sh
# !!! Recordings land in media/logs/ (git-ignored). Delete them after use.
# Runs the S3 measurement matrix. Logs and recordings go to media/logs/ (git-ignored).
#
#   ./run-tests.sh                 all runs
#   ./run-tests.sh pw-sync alsa-sync   only these runs
#
# Environment:
#   SINK    PulseAudio/PipeWire sink whose monitor is recorded (default: the default sink)
#   DEVICE  substring of the output device name for the pipewire host (default: HDMI)
#   VOLUME  playback gain on top of the -12 dBFS clip (default 0.04, i.e. beeps at -40 dBFS)
#
# The recording is what PipeWire mixed for the sink, *before* the sound card / Bluetooth codec.
set -euo pipefail
cd "$(dirname "$0")"
[ -f media/flashbeep.mp4 ] || ./gen-media.sh
cargo build --release --features pipewire,pulseaudio 2>&1 | tail -1

SINK=${SINK:-$(pactl get-default-sink)}
DEVICE=${DEVICE:-HDMI}
VOLUME=${VOLUME:-0.04}
BIN=./target/release/av-sync-spike
mkdir -p media/logs

# name | arguments
RUNS=(
  # 60 s sync, both clock anchors, both hosts
  "pw-sync|--host pipewire --device $DEVICE"
  "pw-sync-stream|--host pipewire --device $DEVICE --anchor stream"
  "alsa-sync|--host alsa"
  # pause and seek, three pause strategies
  "pw-pause-seek-hybrid|--host pipewire --device $DEVICE --anchor stream --scenario pause-seek --pause-mode hybrid"
  "pw-pause-seek-soft|--host pipewire --device $DEVICE --anchor stream --scenario pause-seek --pause-mode soft"
  "pw-pause-seek-stop|--host pipewire --device $DEVICE --anchor stream --scenario pause-seek --pause-mode stop"
  # CPU load: 8 busy threads on 4 hardware threads; then also a video path that can't keep up
  "pw-load8|--host pipewire --device $DEVICE --anchor stream --load 8"
  "alsa-load8|--host alsa --load 8"
  "pw-load8-slow|--host pipewire --device $DEVICE --anchor stream --load 8 --prepare-ms 45"
  "pw-load8-slow-nodrops|--host pipewire --device $DEVICE --anchor stream --load 8 --prepare-ms 45 --no-decoder-drops"
)

for run in "${RUNS[@]}"; do
  name=${run%%|*}
  args=${run#*|}
  if [ $# -gt 0 ] && [[ ! " $* " =~ " $name " ]]; then continue; fi
  echo "=== $name ($args) on sink $SINK"
  parecord -d "$SINK.monitor" --format=float32le --rate=48000 --channels=2 --file-format=wav "media/logs/$name.wav" &
  rec=$!
  sleep 0.5
  # shellcheck disable=SC2086
  $BIN play $args --volume "$VOLUME" --csv "media/logs/$name" > "media/logs/$name.txt" 2> "media/logs/$name.err" || echo "run failed, see media/logs/$name.err"
  sleep 0.5
  kill "$rec"; wait "$rec" 2>/dev/null || true
  $BIN scan-audio "media/logs/$name.wav" > "media/logs/$name.scan.txt" 2>/dev/null || true
  grep -E "worst|underrun|clicks|partial" "media/logs/$name.txt" "media/logs/$name.scan.txt" || true
done
