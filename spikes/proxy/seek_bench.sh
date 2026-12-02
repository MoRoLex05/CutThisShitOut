#!/usr/bin/env bash
# seek_bench.sh: how long does "show me the frame at time T" take, on the
# original vs on the proxy? 20 random frame positions (fixed seed).
#
# Usage: seek_bench.sh SOURCE PROXY.mp4 [N=20] [SEED=42] [ROUNDS=3]
#
# Each measurement is one `ffmpeg -ss T -i FILE -frames:v 1 -f null -` run:
# open the file, seek to the keyframe before T, decode forward to the frame
# at T, stop. That includes process start and file open, which the app will
# NOT pay per seek (it keeps the decoder open). So we also time a "baseline"
# run at T=0 (open + decode the very first frame) and report
#     seek extra = seek time - baseline
# which is close to what a seek costs inside the app.
#
# Modes:
#   orig-sw       original, software H.264 decoder, ffmpeg's default threads
#   orig-sw-1t    original, software decoder, 1 thread
#   orig-vaapi    original, VAAPI decoder + copy of the frame to RAM (NV12),
#                 the MVP preview path from ADR 0003 (option 1b)
#   proxy-sw      proxy, software decoder, default threads
#   proxy-sw-1t   proxy, software decoder, 1 thread
#   proxy-vaapi   proxy, VAAPI decoder + copy to RAM
# -noautorotate everywhere: rotation is the display's job and costs the
# same either way.
#
# Before the run: wait_quiet (no heavy processes, CPU idle >= 75 %) and both
# files are read once into the page cache (we measure decoding, not the SSD).
# Modes are interleaved per position so slow drifts in system load hit all
# modes equally. Each position is measured ROUNDS times; the median is used.
#
# Also checks correctness (untimed): the frame ffmpeg lands on must have the
# target pts, in the original AND in the proxy.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
py() { python3 -I "$SPIKE_DIR/ptstool.py" "$@"; }

[[ $# -ge 2 ]] || die "usage: $0 SOURCE PROXY.mp4 [N] [SEED] [ROUNDS]"
src="$1" prx="$2" n="${3:-20}" seed="${4:-42}" rounds="${5:-3}"
name="$(basename "${prx%.mp4}")"
out="$MEDIA_DIR/seek-$name"
dev=/dev/dri/renderD128

# Frame positions, from the source's packet list.
ffprobe -v error -select_streams v:0 -show_entries packet=pts,flags -of csv=p=0 "$src" > "$out.src.pk.csv"
ffprobe -v error -select_streams v:0 -show_entries packet=pts,flags -of csv=p=0 "$prx" > "$out.prx.pk.csv"
src_tb=$(probe "$src" time_base)
py positions "$out.src.pk.csv" "$src_tb" "$n" "$seed" > "$out.pos.txt"
py positions "$out.prx.pk.csv" "$(probe "$prx" time_base)" "$n" "$seed" > "$out.pos.prx.txt"

cmd_for() {  # cmd_for MODE T -> prints nothing, sets array CMD
    local mode=$1 t=$2
    case $mode in
        orig-sw)     CMD=(ffmpeg -v error -nostdin -noautorotate -ss "$t" -i "$src" -map 0:v:0 -frames:v 1 -f null -) ;;
        orig-sw-1t)  CMD=(ffmpeg -v error -nostdin -noautorotate -threads 1 -ss "$t" -i "$src" -map 0:v:0 -frames:v 1 -f null -) ;;
        orig-vaapi)  CMD=(ffmpeg -v error -nostdin -noautorotate -hwaccel vaapi -hwaccel_device $dev -hwaccel_output_format vaapi
                          -ss "$t" -i "$src" -map 0:v:0 -vf hwdownload,format=nv12 -frames:v 1 -f null -) ;;
        proxy-sw)    CMD=(ffmpeg -v error -nostdin -noautorotate -ss "$t" -i "$prx" -map 0:v:0 -frames:v 1 -f null -) ;;
        proxy-sw-1t) CMD=(ffmpeg -v error -nostdin -noautorotate -threads 1 -ss "$t" -i "$prx" -map 0:v:0 -frames:v 1 -f null -) ;;
        proxy-vaapi) CMD=(ffmpeg -v error -nostdin -noautorotate -hwaccel vaapi -hwaccel_device $dev -hwaccel_output_format vaapi
                          -ss "$t" -i "$prx" -map 0:v:0 -vf hwdownload,format=nv12 -frames:v 1 -f null -) ;;
    esac
}
modes=(orig-sw orig-sw-1t orig-vaapi proxy-sw proxy-sw-1t proxy-vaapi)

time_ms() {  # time_ms CMD... -> wall milliseconds
    local t0 t1
    t0=$(now_ns); "$@" >/dev/null; t1=$(now_ns)
    echo $(( (t1 - t0) / 1000000 ))
}

# --- correctness (untimed) ----------------------------------------------------
# -copyts keeps the original timestamps; framecrc prints pts in the encoder
# time base, which we pin to the file's own (-enc_time_base demux).
landed() {  # landed FILE T -> pts of the first frame ffmpeg returns
    ffmpeg -v error -nostdin -noautorotate -copyts -ss "$2" -i "$1" -map 0:v:0 -frames:v 1 \
        -enc_time_base:v demux -f framecrc - | awk -F', *' '!/^#/ { print $3; exit }'
}
ok=0 bad=0
while read -r idx pts t _; do
    a=$(landed "$src" "$t"); b=$(landed "$prx" "$t")
    if [[ "$a" == "$pts" && "$b" == "$pts" ]]; then ok=$((ok+1)); else bad=$((bad+1)); echo "  frame $idx: want pts $pts, original gave $a, proxy gave $b"; fi
done < "$out.pos.txt"
echo "correctness: $ok/$n seeks landed on the exact frame in both files ($bad wrong)"

# --- timing -------------------------------------------------------------------
cat "$src" "$prx" > /dev/null
load_before=$(wait_quiet)
echo "$load_before"
raw="$out.raw.tsv"; : > "$raw"
for r in $(seq 1 "$rounds"); do
    for m in "${modes[@]}"; do cmd_for "$m" 0; echo -e "base\t$m\t$r\t$(time_ms "${CMD[@]}")" >> "$raw"; done
    while read -r idx pts t dec; do
        for m in "${modes[@]}"; do cmd_for "$m" "$t"; echo -e "seek\t$m\t$r\t$(time_ms "${CMD[@]}")\t$idx\t$dec" >> "$raw"; done
    done < "$out.pos.txt"
done
load_after="load after: $(cut -d' ' -f1-3 /proc/loadavg) idle=$(cpu_idle)%"
echo "$load_after"

# --- summary: median over rounds per position, then stats over positions ------
src_dec=$(awk '{ s += $4 } END { printf "%.1f", s / NR }' "$out.pos.txt")
prx_dec=$(awk '{ s += $4 } END { printf "%.1f", s / NR }' "$out.pos.prx.txt")
echo "frames decoded per seek (keyframe -> target), mean: original $src_dec, proxy $prx_dec"
python3 -I - "$raw" <<'EOF'
import sys, statistics as st
rows = [l.rstrip("\n").split("\t") for l in open(sys.argv[1])]
base, seek = {}, {}
for r in rows:
    if r[0] == "base":
        base.setdefault(r[1], []).append(int(r[3]))
    else:
        seek.setdefault(r[1], {}).setdefault(r[4], []).append(int(r[3]))
print(f"{'mode':12} {'baseline':>9} {'seek med':>9} {'seek mean':>10} {'seek p90':>9} {'seek max':>9} {'extra med':>10}   (ms)")
for m in seek:
    b = st.median(base[m])
    per_pos = sorted(st.median(v) for v in seek[m].values())
    p90 = per_pos[int(0.9 * (len(per_pos) - 1))]
    print(f"{m:12} {b:9.0f} {st.median(per_pos):9.0f} {st.mean(per_pos):10.0f} {p90:9.0f} {max(per_pos):9.0f} {st.median(per_pos) - b:10.0f}")
EOF
