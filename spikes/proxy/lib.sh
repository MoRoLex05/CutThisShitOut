# Shared helpers for the proxy spike scripts. Source it, don't run it:
#   . "$(dirname "$0")/lib.sh"
#
# Everything here is plain bash + ffprobe. No state is kept between calls.

# Where generated media (proxies, PTS lists, logs) goes. Git ignores it
# (see spikes/proxy/.gitignore).
SPIKE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MEDIA_DIR="$SPIKE_DIR/media"
mkdir -p "$MEDIA_DIR"

die() { echo "error: $*" >&2; exit 1; }

# probe FILE ENTRY -> prints one value of the first video stream, e.g.
#   probe in.mp4 width      -> 1920
#   probe in.mp4 time_base  -> 1/90000
probe() {
    ffprobe -v error -select_streams v:0 -show_entries "stream=$2" \
        -of default=noprint_wrappers=1:nokey=1 "$1" | head -n1
}

# rotation FILE -> the display-matrix rotation in degrees (90, -90, 180, 0).
# Phones store the picture in sensor orientation (landscape) and add this
# matrix so players turn it upright when showing it. Missing matrix = 0.
rotation() {
    local r
    r=$(ffprobe -v error -select_streams v:0 \
        -show_entries stream_side_data=rotation \
        -of default=noprint_wrappers=1:nokey=1 "$1" | head -n1)
    echo "${r:-0}"
}

# --- measurement hygiene --------------------------------------------------
# The laptop has 2 cores / 4 threads. A parallel cargo build or another
# ffmpeg job would make every timing meaningless, so before each timed run we
# wait until nothing heavy is running and the CPU is mostly idle.

# Names of processes that mean "someone else is doing heavy work".
HEAVY_PROCS='cargo|rustc|cc1|cc1plus|ld|ld.lld|mold|ffmpeg|ffprobe|x264|x265|make|ninja'

# cpu_idle -> instantaneous idle percentage (second top sample, 1 s window;
# the first sample is the average since boot and is useless).
# "ni" (niced work) counts as busy: other agents run ffmpeg under nice.
cpu_idle() {
    top -bn2 -d1 | awk '/^%Cpu/ {line=$0} END {
        n = split(line, f, ",");
        for (i = 1; i <= n; i++) if (f[i] ~ / id/) { gsub(/[^0-9.]/, "", f[i]); print f[i] }
    }'
}

# wait_quiet: block until no heavy process runs and idle >= 75 %.
# Polls every 30 s, gives up after QUIET_MAX_WAIT seconds (default 1800) and
# then measures anyway, with a loud note in the log.
# Prints a one-line description of the load conditions (goes into the results).
wait_quiet() {
    local waited=0 max="${QUIET_MAX_WAIT:-1800}" busy idle
    while :; do
        busy=$(pgrep -x "$HEAVY_PROCS" | tr '\n' ' ' || true)  # pgrep exits 1 when nothing matches
        idle=$(cpu_idle)
        if [[ -z "$busy" ]] && awk -v i="$idle" 'BEGIN{exit !(i >= 75)}'; then
            break
        fi
        if (( waited >= max )); then
            echo "WARNING: still busy after ${waited}s (heavy pids: ${busy:-none}, idle ${idle}%)" >&2
            break
        fi
        echo "  [hygiene] busy (heavy pids: ${busy:-none}, idle ${idle}%), waiting 30 s" >&2
        sleep 30
        waited=$((waited + 30))
    done
    echo "load: $(cut -d' ' -f1-3 /proc/loadavg) idle=${idle}% heavy=${busy:-none} waited=${waited}s"
}

# now_ns -> monotonic-enough wall clock in nanoseconds (for short timings).
now_ns() { date +%s%N; }
