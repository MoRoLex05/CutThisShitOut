#!/usr/bin/env bash
# naive_recipe_check.sh: negative controls. Shows what goes wrong with the
# "obvious" proxy command lines, so we know WHY make_proxy.sh has its extra
# options. Runs on the synthetic clip (make_test_clip.sh) and a 10 s cut of
# a real file. Not timed.
#
# Usage: naive_recipe_check.sh [REAL_SOURCE]
set -euo pipefail
. "$(dirname "$0")/lib.sh"
py() { python3 -I "$SPIKE_DIR/ptstool.py" "$@"; }

synth="$MEDIA_DIR/synth_vfr_rot90.mp4"
[[ -f "$synth" ]] || "$SPIKE_DIR/make_test_clip.sh" >/dev/null
hw=(-hwaccel vaapi -hwaccel_device /dev/dri/renderD128 -hwaccel_output_format vaapi)

pkts() { ffprobe -v error -select_streams v:0 -show_entries packet=pts,flags -of csv=p=0 "$1" | sort -t, -k1,1n; }

echo "== A. ADR recipe WITHOUT time-base pinning (-fps_mode passthrough only)"
ffmpeg -hide_banner -nostdin -y -loglevel error -noautorotate "${hw[@]}" -i "$synth" \
    -an -fps_mode passthrough -vf scale_vaapi=w=960:h=540 -c:v h264_vaapi -g 15 -bf 0 \
    "$MEDIA_DIR/naive_A.mp4"
pkts "$synth" > "$MEDIA_DIR/naive.src.csv"; pkts "$MEDIA_DIR/naive_A.mp4" > "$MEDIA_DIR/naive_A.csv"
echo "proxy time base: $(probe "$MEDIA_DIR/naive_A.mp4" time_base)"
py compare "$MEDIA_DIR/naive.src.csv" "$(probe "$synth" time_base)" \
    "$MEDIA_DIR/naive_A.csv" "$(probe "$MEDIA_DIR/naive_A.mp4" time_base)" || true

echo
echo "== B. VAAPI with ffmpeg's default autorotate and a portrait target size"
# Expectation from a software pipeline: ffmpeg turns the pixels upright and
# clears the rotation. With VAAPI frames it does neither, so 540x960 squashes
# the landscape picture AND the rotation is still applied on top.
ffmpeg -hide_banner -nostdin -y -loglevel error "${hw[@]}" -i "$synth" -t 2 \
    -an -fps_mode passthrough -vf scale_vaapi=w=540:h=960 -c:v h264_vaapi \
    "$MEDIA_DIR/naive_B.mp4"
echo "stored $(probe "$MEDIA_DIR/naive_B.mp4" width)x$(probe "$MEDIA_DIR/naive_B.mp4" height), rotation $(rotation "$MEDIA_DIR/naive_B.mp4") -> displayed sideways and squashed"

echo
echo "== C. libx264 with ffmpeg's default autorotate"
ffmpeg -hide_banner -nostdin -y -loglevel error -i "$synth" -t 2 \
    -an -fps_mode passthrough -vf scale=540:960 -c:v libx264 -preset ultrafast \
    "$MEDIA_DIR/naive_C.mp4"
echo "stored $(probe "$MEDIA_DIR/naive_C.mp4" width)x$(probe "$MEDIA_DIR/naive_C.mp4" height), rotation $(rotation "$MEDIA_DIR/naive_C.mp4") -> upright, but the OPPOSITE convention to B"

if [[ $# -ge 1 ]]; then
    echo
    echo "== D. recipe A on the first 10 s of a real phone clip"
    ffmpeg -hide_banner -nostdin -y -loglevel error -noautorotate "${hw[@]}" -i "$1" -t 10 \
        -an -fps_mode passthrough -vf scale_vaapi=w=960:h=540 -c:v h264_vaapi -g 15 -bf 0 \
        "$MEDIA_DIR/naive_D.mp4"
    ffprobe -v error -select_streams v:0 -read_intervals '%+10' -show_entries packet=pts,flags -of csv=p=0 "$1" \
        | sort -t, -k1,1n | head -n "$(ffprobe -v error -select_streams v:0 -count_packets -show_entries stream=nb_read_packets -of csv=p=0 "$MEDIA_DIR/naive_D.mp4")" \
        > "$MEDIA_DIR/naive_D.src.csv"
    pkts "$MEDIA_DIR/naive_D.mp4" > "$MEDIA_DIR/naive_D.csv"
    echo "proxy time base: $(probe "$MEDIA_DIR/naive_D.mp4" time_base)"
    py compare "$MEDIA_DIR/naive_D.src.csv" "$(probe "$1" time_base)" \
        "$MEDIA_DIR/naive_D.csv" "$(probe "$MEDIA_DIR/naive_D.mp4" time_base)" || true
fi
