#!/usr/bin/env bash
# Writes the "ground truth" for the seek test into media/ (git-ignored), using ffmpeg's own tools:
#   <name>.frames.csv  `ffprobe -show_frames`: pts,key_frame,pict_type of every decoded frame
#   <name>.framemd5    `ffmpeg -f framemd5`: pts + MD5 of every decoded frame's pixels
# Both are in presentation order, timestamps in the stream's own time base (1/90000 for the MP4s).
# -noautorotate and -fps_mode passthrough make ffmpeg hash the frames exactly as decoded
# (no rotation, no dropped or duplicated frames for VFR input).
#
#   ./gen-expected.sh file...
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p media
for f in "$@"; do
  name=$(basename "$f")
  echo "== $f -> media/$name.{frames.csv,framemd5}"
  ffprobe -v error -select_streams v:0 -show_entries frame=pts,key_frame,pict_type -of csv=p=0 "$f" \
    > "media/$name.frames.csv"
  # Hash the decoder's native pixel format (otherwise the CLI may convert, e.g. GIF bgra -> yuva420p).
  pix=$(ffprobe -v error -select_streams v:0 -show_entries stream=pix_fmt -of csv=p=0 "$f")
  # Animated WebP: ffprobe reports "argb" for the stream, but FFmpeg 9.1's decoder actually
  # outputs yuva420p (BT.601, limited range).
  [[ "$f" == *.webp ]] && pix=yuva420p
  ffmpeg -v error -y -noautorotate -i "$f" -map 0:v:0 -fps_mode passthrough -enc_time_base:v demux \
    -pix_fmt "$pix" -f framemd5 "media/$name.framemd5"
  echo "   frames: $(wc -l < "media/$name.frames.csv") (ffprobe), $(grep -vc '^#' "media/$name.framemd5") (framemd5)"
done
