#!/usr/bin/env bash
# Generates the A/V sync test clip for the S3 spike.
#
# flashbeep.mp4: 60 s, 1280x720, 30 fps H.264 (with B-frames) + AAC 48 kHz stereo.
#   - Video: black, except ONE white frame at every whole second (frame 0, 30, 60, ...).
#   - Audio: silence, except a 1 kHz beep of 100 ms starting at every whole second.
# So the flash frame and the beep onset have the same timestamp (N.000 s) by construction.
#
# The audio is generated per sample with aevalsrc, so the beep starts exactly at
# sample N * 48000. AAC adds encoder priming (1024 samples); the MP4 edit list
# tells the decoder to drop it, and the spike checks that it really does.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p media

DUR=${DUR:-60}
# 0.25 amplitude = -12 dBFS. The spike plays it at a further reduced volume.
BEEP="if(lt(mod(t\,1)\,0.1)\,0.25*sin(2*PI*1000*t)\,0)"

ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i "color=c=black:s=1280x720:r=30:d=${DUR},format=yuv420p,drawbox=c=white:t=fill:enable='eq(mod(n\,30)\,0)'" \
  -f lavfi -i "aevalsrc=${BEEP}|${BEEP}:s=48000:d=${DUR}" \
  -c:v libx264 -preset veryfast -bf 3 -g 60 -pix_fmt yuv420p \
  -c:a aac -b:a 128k \
  -movflags +faststart \
  media/flashbeep.mp4

echo "wrote media/flashbeep.mp4"
