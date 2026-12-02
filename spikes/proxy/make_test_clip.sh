#!/usr/bin/env bash
# make_test_clip.sh: generate a synthetic "worst case" phone clip into media/:
#   media/synth_vfr_rot90.mp4
#   - 1920x1080 stored, display matrix "rotate 90" (portrait, like the phone)
#   - truly irregular timestamps in a 1/90000 time base: frame N is at
#     N*3000 + jitter(N) ticks, jitter 0..1776, i.e. NOT on any 1/30 s grid.
#     (The owner's phone clips are on a 1/30 s grid with dropped frames, which
#     hides timestamp-rounding bugs. This clip exposes them.)
#   - B-frames (2) and a 60-frame GOP, so decode order != display order.
#   - 20 s, testsrc pattern (has a frame counter, so orientation is obvious).
set -euo pipefail
. "$(dirname "$0")/lib.sh"

tmp="$MEDIA_DIR/synth.tmp.mp4"
# settb/setpts: put the frames on a 1/90000 clock with jitter.
# -enc_time_base:v filter + -video_track_timescale 90000: keep that clock.
ffmpeg -hide_banner -nostdin -y -loglevel error \
    -f lavfi -i "testsrc=size=1920x1080:rate=30:duration=20" \
    -vf "settb=1/90000,setpts='N*3000+mod(N*N*7919\,1777)'" \
    -fps_mode passthrough -enc_time_base:v filter -video_track_timescale 90000 \
    -c:v libx264 -preset veryfast -pix_fmt yuv420p -bf 2 -g 60 "$tmp"
# Add the rotation as metadata only (pixels stay landscape), like a phone.
ffmpeg -hide_banner -nostdin -y -loglevel error \
    -display_rotation:v:0 90 -i "$tmp" -c copy "$MEDIA_DIR/synth_vfr_rot90.mp4"
rm -f "$tmp"
ffprobe -v error -show_entries stream=width,height,time_base,avg_frame_rate,nb_frames:stream_side_data=rotation \
    -of compact "$MEDIA_DIR/synth_vfr_rot90.mp4"
