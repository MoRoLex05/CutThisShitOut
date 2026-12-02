#!/usr/bin/env bash
# Generates the synthetic test media for spike S2 into spikes/decode-show/media/ (git-ignored).
# The owner's real clips are only READ (the WebP is made from one of the owner's GIFs).
#
#   ./gen-media.sh            # writes media/*.mp4, media/*.webp
#
# Files:
#   colour-portrait-h264.mp4  6 known colour patches, upright portrait 1080x1920, stored as
#                             landscape 1920x1080 + display-matrix rotation 90 (exactly like the phone),
#                             H.264, BT.709 limited range. Used to check rotation AND colours.
#   portrait-vfr-hevc.mp4     10 s moving test pattern, 8-bit HEVC (libx265, B-frames, open GOP),
#                             variable frame rate (frame spacing 33.3 / 46.7 / 60 ms repeating),
#                             rotation 90. Checks the VAAPI HEVC path and seeking with B-frames.
#   b72prj.webp               animated WebP made from the owner's GIF (libwebp_anim).
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p media
M=media
TAGS=(-colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv)

# --- 1. colour + rotation pattern -------------------------------------------------------------
# Upright layout (what the viewer must see), 1080 wide x 1920 tall:
#   red    | green
#   blue   | grey(128)
#   white  | black
# All six patches differ, so any wrong rotation or mirror is visible.
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i "color=c=#FF0000:s=540x640:r=30:d=3" \
  -f lavfi -i "color=c=#00FF00:s=540x640:r=30:d=3" \
  -f lavfi -i "color=c=#0000FF:s=540x640:r=30:d=3" \
  -f lavfi -i "color=c=#808080:s=540x640:r=30:d=3" \
  -f lavfi -i "color=c=#FFFFFF:s=540x640:r=30:d=3" \
  -f lavfi -i "color=c=#000000:s=540x640:r=30:d=3" \
  -filter_complex "[0][1][2][3][4][5]xstack=inputs=6:layout=0_0|w0_0|0_h0|w0_h0|0_h0+h0|w0_h0+h0,\
transpose=clock,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p" \
  -c:v libx264 -preset veryfast -crf 12 "${TAGS[@]}" -video_track_timescale 90000 \
  "$M/colour-stored.mp4"
# Stored frame is the upright picture turned clockwise. The phone writes rotation=90 (ffprobe's
# sign), which tells players to turn it 90 degrees counter-clockwise again. -display_rotation on the
# INPUT plus stream copy writes that display matrix without re-encoding.
ffmpeg -hide_banner -loglevel error -y -display_rotation 90 -i "$M/colour-stored.mp4" -c copy \
  "$M/colour-portrait-h264.mp4"
rm "$M/colour-stored.mp4"

# --- 2. portrait VFR 8-bit HEVC ---------------------------------------------------------------
# testsrc2 moves every frame, so every frame has a different checksum. setpts makes the spacing
# irregular: pts = N/30 s + (N mod 3) * 13.33 ms -> gaps of 33.3, 46.7 and 20 ms (still increasing).
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i "testsrc2=s=1080x1920:r=30:d=10" \
  -vf "settb=1/90000,setpts='(N*3000 + mod(N,3)*1200)/90000/TB',transpose=clock,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p" \
  -fps_mode passthrough -enc_time_base:v 1/90000 -c:v libx265 -preset fast -crf 24 -x265-params "keyint=60:open-gop=1:bframes=4:log-level=error" \
  "${TAGS[@]}" -tag:v hvc1 -video_track_timescale 90000 "$M/hevc-stored.mp4"
ffmpeg -hide_banner -loglevel error -y -display_rotation 90 -i "$M/hevc-stored.mp4" -c copy \
  "$M/portrait-vfr-hevc.mp4"
rm "$M/hevc-stored.mp4"

# --- 3. animated WebP from the owner's GIF (the GIF is only read) ------------------------------
ffmpeg -hide_banner -loglevel error -y -i /home/moritz/Videos/b72prj.gif \
  -c:v libwebp_anim -lossless 0 -quality 75 -loop 0 "$M/b72prj.webp"

ls -l "$M"
