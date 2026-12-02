#!/usr/bin/env bash
# make_proxy.sh: build a preview proxy for one video file, following ADR 0002
# ("Proxies"): H.264 in MP4, shorter side 540 px, a keyframe every 15 frames,
# no audio, every frame timestamp passed through unchanged, made on the GPU
# (VAAPI) with a software (libx264) fallback.
#
# Usage:
#   make_proxy.sh [--encoder auto|vaapi|x264] SOURCE OUTPUT.mp4
#
#   auto  (default) try VAAPI first; if ffmpeg fails, run libx264 instead.
#   vaapi GPU only (decode, scale and encode on the GPU). Fails if it can't.
#   x264  software only (CPU decode, CPU scale, libx264 encode).
#
# Environment knobs (tunables, not architecture):
#   PROXY_QP=26    VAAPI constant quantiser (lower = better quality, bigger)
#   PROXY_CRF=23   libx264 constant rate factor (same idea)
#
# On success prints one line:  encoder=<vaapi|x264> wall=<s> user=<s> sys=<s>
# The ffmpeg command that ran is printed to stderr, so it can be copied.
#
# How the timestamps survive (the important part, see RESULTS.md):
#   -fps_mode passthrough      never drop or duplicate frames, keep each PTS.
#   -enc_time_base:v demux     the encoder counts time in the SOURCE's time
#                              base (e.g. 1/90000 s). Without it, ffmpeg picks
#                              1/frame-rate (1/30 s here) and would round any
#                              timestamp that is not on a 1/30 s grid.
#   -video_track_timescale N   the MP4 track also uses the source's time base,
#                              so pts values in the proxy are the same
#                              integers as in the source, not just equal times.
#   -bf 0                      no B-frames: decode order == display order,
#                              no reordering delay, no MP4 edit list.
#
# How rotation is handled (see RESULTS.md, criterion 2):
#   -noautorotate              keep the pixels in the source's stored
#                              orientation (1920x1080 -> 960x540). ffmpeg then
#                              copies the display matrix ("rotate 90") into the
#                              proxy, so the proxy carries exactly the same
#                              rotation as its source.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

encoder=auto
if [[ "${1:-}" == --encoder ]]; then encoder="$2"; shift 2; fi
[[ $# -eq 2 ]] || die "usage: $0 [--encoder auto|vaapi|x264] SOURCE OUTPUT.mp4"
src="$1" out="$2"
[[ -f "$src" ]] || die "no such file: $src"
case "$encoder" in auto|vaapi|x264) ;; *) die "unknown encoder: $encoder" ;; esac

QP="${PROXY_QP:-26}"
CRF="${PROXY_CRF:-23}"
RENDER_NODE="${PROXY_RENDER_NODE:-/dev/dri/renderD128}"

# --- 1. Probe the source ---------------------------------------------------
w=$(probe "$src" width)
h=$(probe "$src" height)
tb=$(probe "$src" time_base)          # e.g. "1/90000"
tb_num=${tb%/*} tb_den=${tb#*/}
# MP4 stores time as integer ticks of 1/timescale, so the source time base
# must be 1/N to be copied exactly. MP4/MOV demuxers always report 1/N.
[[ "$tb_num" == 1 ]] || die "source time base $tb is not 1/N; can't copy it into MP4"

# --- 2. Proxy size: shorter STORED side -> 540 px ----------------------------
# We scale the stored (coded) picture, before rotation. For a 90/270 degree
# rotation, the shorter stored side is also the shorter displayed side, so
# "shorter side 540" holds either way. The longer side keeps the aspect
# ratio, rounded to the nearest even number (H.264 4:2:0 needs even sizes).
# Integer maths only: long' = round(long * 540 / short / 2) * 2.
if (( w >= h )); then short=$h long=$w; else short=$w long=$h; fi
if (( short <= 540 )); then
    pw=$w ph=$h          # never upscale; ADR 0002 wouldn't proxy these anyway
else
    long_p=$(( (long * 540 + short) / (2 * short) * 2 ))
    if (( w >= h )); then pw=$long_p ph=540; else pw=540 ph=$long_p; fi
fi

# --- 3. Options shared by both encoders ------------------------------------
common_out=(
    -map 0:v:0 -an -sn -dn -map_chapters -1   # first video stream only
    -fps_mode passthrough                     # every source frame, same PTS
    -enc_time_base:v demux                    # encoder clock = source clock
    -video_track_timescale "$tb_den"          # MP4 clock = source clock
    -g 15 -bf 0                               # keyframe every 15, no B-frames
)

vaapi_cmd=(
    ffmpeg -hide_banner -nostdin -y -loglevel error
    -noautorotate
    -hwaccel vaapi -hwaccel_device "$RENDER_NODE" -hwaccel_output_format vaapi
    -i "$src"
    "${common_out[@]}"
    -vf "scale_vaapi=w=$pw:h=$ph:format=nv12"
    -c:v h264_vaapi -rc_mode CQP -qp "$QP"
)
x264_cmd=(
    ffmpeg -hide_banner -nostdin -y -loglevel error
    -noautorotate
    -i "$src"
    "${common_out[@]}"
    -vf "scale=$pw:$ph:flags=bicubic,format=yuv420p"
    -c:v libx264 -preset ultrafast -tune fastdecode -crf "$CRF"
)

# --- 4. Run ------------------------------------------------------------------
# Write to a temporary name and rename on success, so a crash or a failed
# VAAPI attempt never leaves a half-written proxy that looks finished.
tmp="${out%.mp4}.partial.mp4"

# children_cpu: set CPU_U / CPU_S to the user / system CPU seconds used so far
# by finished child processes of this shell (bash's `times` builtin, second
# line). Must run in this shell, not in $(...) or <(...): a subshell starts
# counting from zero.
children_cpu() {
    local line
    times > "$MEDIA_DIR/.times.$$"
    line=$(tail -n1 "$MEDIA_DIR/.times.$$"); rm -f "$MEDIA_DIR/.times.$$"
    read -r CPU_U CPU_S <<<"$(awk '{ for (i = 1; i <= 2; i++) {
        split($i, a, /[ms]/); printf "%.3f ", a[1] * 60 + a[2] } }' <<<"$line")"
}

run() {  # run NAME CMD... ; low CPU and I/O priority, like the app's job queue
    local name="$1"; shift
    echo "+ nice -n 19 ionice -c 3 $(printf '%q ' "$@")$(printf '%q' "$tmp")" >&2
    local u0 s0 t0 t1
    children_cpu; u0=$CPU_U s0=$CPU_S
    t0=$(now_ns)
    nice -n 19 ionice -c 3 "$@" "$tmp" || return 1
    t1=$(now_ns)
    children_cpu
    mv -f "$tmp" "$out"
    awk -v n="$name" -v t0="$t0" -v t1="$t1" -v u0="$u0" -v u1="$CPU_U" -v s0="$s0" -v s1="$CPU_S" \
        'BEGIN { printf "encoder=%s wall=%.2f user=%.2f sys=%.2f\n", n, (t1-t0)/1e9, u1-u0, s1-s0 }'
}

case "$encoder" in
    vaapi) run vaapi "${vaapi_cmd[@]}" || { rm -f "$tmp"; die "VAAPI proxy failed"; } ;;
    x264)  run x264  "${x264_cmd[@]}"  || { rm -f "$tmp"; die "libx264 proxy failed"; } ;;
    auto)
        if ! run vaapi "${vaapi_cmd[@]}"; then
            rm -f "$tmp"
            echo "VAAPI failed, falling back to libx264" >&2
            run x264 "${x264_cmd[@]}" || { rm -f "$tmp"; die "libx264 proxy failed too"; }
        fi ;;
esac
