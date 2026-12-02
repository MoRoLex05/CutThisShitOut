#!/usr/bin/env bash
# decode_bench.sh: what does PLAYING cost, original vs proxy?
# Decodes each whole file as fast as possible and reports wall time and CPU
# time per minute of footage. CPU seconds per minute / 60 = the share of one
# core that real-time playback would need just for decoding (no display, no
# scaling, no rotation).
#
# Usage: decode_bench.sh SOURCE PROXY.mp4
#
# Modes: orig-vaapi (GPU decode + copy to RAM, the MVP path), orig-sw,
#        proxy-sw (default threads), proxy-sw-1t.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
[[ $# -eq 2 ]] || die "usage: $0 SOURCE PROXY.mp4"
src="$1" prx="$2"
dur=$(ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 "$src")
hw=(-hwaccel vaapi -hwaccel_device /dev/dri/renderD128 -hwaccel_output_format vaapi)

children_cpu() {  # sets CPU_T = user+sys seconds of finished children (see make_proxy.sh)
    times > "$MEDIA_DIR/.times.$$"
    CPU_T=$(tail -n1 "$MEDIA_DIR/.times.$$" | awk '{ t = 0; for (i = 1; i <= 2; i++) {
        split($i, a, /[ms]/); t += a[1] * 60 + a[2] }; printf "%.3f", t }')
    rm -f "$MEDIA_DIR/.times.$$"
}

bench() {  # bench NAME CMD...
    local name=$1 c0 t0 t1; shift
    children_cpu; c0=$CPU_T; t0=$(now_ns)
    "$@" >/dev/null
    t1=$(now_ns); children_cpu
    awk -v n="$name" -v d="$dur" -v t0="$t0" -v t1="$t1" -v c0="$c0" -v c1="$CPU_T" 'BEGIN {
        w = (t1 - t0) / 1e9; c = c1 - c0; m = d / 60;
        printf "%-12s wall %6.1f s (%5.1fx real time)  CPU %6.1f s  = %5.1f CPU-s per min of footage (%3.0f %% of one core)\n",
               n, w, d / w, c, c / m, c / m / 60 * 100 }'
}

cat "$src" "$prx" > /dev/null
wait_quiet
bench orig-vaapi  ffmpeg -v error -nostdin -noautorotate "${hw[@]}" -i "$src" -map 0:v:0 -vf hwdownload,format=nv12 -enc_time_base:v demux -f null -
bench orig-sw     ffmpeg -v error -nostdin -noautorotate -i "$src" -map 0:v:0 -enc_time_base:v demux -f null -
bench proxy-sw    ffmpeg -v error -nostdin -noautorotate -i "$prx" -map 0:v:0 -enc_time_base:v demux -f null -
bench proxy-sw-1t ffmpeg -v error -nostdin -noautorotate -threads 1 -i "$prx" -map 0:v:0 -enc_time_base:v demux -f null -
echo "load after: $(cut -d' ' -f1-3 /proc/loadavg) idle=$(cpu_idle)%"
