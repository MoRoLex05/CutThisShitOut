#!/usr/bin/env bash
# gen_bench.sh: time proxy generation, VAAPI vs libx264, for each source.
#
# Usage: gen_bench.sh SOURCE...
#
# For each source and encoder: wait until the machine is quiet (lib.sh
# wait_quiet), read the source once so it is in the page cache (we measure
# compute, not the disk), then run make_proxy.sh and record:
#   wall seconds, CPU seconds (user+sys), seconds of work per minute of
#   footage, average CPU use in "cores", and proxy MB per minute of footage.
# Results are appended to media/gen_bench.tsv and printed.
#
# Proxies are kept as media/<source-name>.<encoder>.mp4 for verify_proxy.sh.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
[[ $# -ge 1 ]] || die "usage: $0 SOURCE..."

tsv="$MEDIA_DIR/gen_bench.tsv"
[[ -f "$tsv" ]] || printf 'date\tsource\tencoder\tduration_s\twall_s\tuser_s\tsys_s\twall_per_min\tcpu_per_min\tcores\tbytes\tMB_per_min\tload\n' > "$tsv"

for src in "$@"; do
    base=$(basename "${src%.*}")
    dur=$(ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 "$src")
    for enc in ${GEN_ENCODERS:-vaapi x264}; do
        out="$MEDIA_DIR/$base.$enc.mp4"
        cat "$src" > /dev/null                    # warm the page cache
        load=$(wait_quiet)
        res=$("$SPIKE_DIR/make_proxy.sh" --encoder "$enc" "$src" "$out" 2>/dev/null)
        # res = "encoder=vaapi wall=12.34 user=1.00 sys=0.50"
        eval "${res// /; }"                       # -> encoder=..; wall=..; user=..; sys=..
        bytes=$(stat -c %s "$out")
        line=$(awk -v d="$dur" -v w="$wall" -v u="$user" -v s="$sys" -v b="$bytes" 'BEGIN {
            m = d / 60;
            printf "%.2f\t%.2f\t%.2f\t%.2f\t%.2f\t%.2f\t%.2f\t%d\t%.2f", d, w, u, s, w / m, (u + s) / m, (u + s) / w, b, b / 1e6 / m }')
        after="after: $(cut -d' ' -f1-3 /proc/loadavg) idle=$(cpu_idle)%"
        printf '%s\t%s\t%s\t%s\t%s; %s\n' "$(date -Is)" "$base" "$encoder" "$line" "$load" "$after" | tee -a "$tsv"
    done
done
