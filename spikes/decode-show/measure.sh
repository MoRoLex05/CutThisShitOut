#!/usr/bin/env bash
# Runs every S2 measurement and appends the output to media/measure.log (git-ignored).
# The laptop has 2 cores / 4 threads, so before EACH step it waits until no other heavy job
# (cargo, rustc, ffmpeg, the other spikes) is running, polling every 30 s. After each step it
# checks again and marks the step "DISTURBED" if such a job appeared meanwhile.
#
#   ./measure.sh            all files
#   ./measure.sh quick      phone clip 1 only
#   ./measure.sh rerun      second pass: re-measure disturbed steps + CPU-split experiments
set -uo pipefail
cd "$(dirname "$0")"
B=target/release/decode-show-spike
LOG=media/measure.log
V=/home/moritz/Videos
PHONE=("$V/VID_20261125_192216973.mp4" "$V/VID_20261130_212515820.mp4")
SMALL=(media/portrait-vfr-hevc.mp4 "$V/b72prj.gif" "$V/Holland_kickdown.gif" media/b72prj.webp)
[[ "${1:-}" == quick ]] && PHONE=("${PHONE[0]}") && SMALL=()
HYPR=$(pgrep -x Hyprland | head -1)

heavy() { # prints build/encode jobs and other spikes using > 25 % of a core
  ps -eo pid=,pcpu=,comm= | awk '$3 ~ /^(cargo|rustc|ffmpeg|ffprobe|av-sync-spike|proxy|x264|cc1|ld)/ && $2 > 25 {print}'
}
busy_pct() { # whole-machine busy % over the next 5 seconds (all 4 threads)
  local a b; a=($(head -1 /proc/stat)); sleep 5; b=($(head -1 /proc/stat))
  local t0=0 t1=0 i; for i in 1 2 3 4 5 6 7 8; do t0=$((t0+a[i])); t1=$((t1+b[i])); done
  local idle=$(( (b[4]+b[5]) - (a[4]+a[5]) ))
  echo $(( 100 * ((t1-t0) - idle) / (t1-t0) ))
}
wait_quiet() {
  while true; do
    local h; h=$(heavy)
    local busy; busy=$(busy_pct)
    if [[ -z "$h" && $busy -lt 35 ]]; then QUIET="machine busy ${busy} % in the 5 s before"; return; fi
    echo "  waiting: busy $busy %; ${h//$'\n'/; }" >&2
    sleep 25
  done
}
step() { # step <label> <command...>
  local label=$1; shift
  wait_quiet
  {
    echo "### $label"
    echo "    before: $QUIET; $(uptime | sed 's/.*load/load/'); top: $(ps -eo pcpu=,comm= --sort=-pcpu | head -3 | tr -s ' ' | tr '\n' ',')"
    "$@" 2>&1 | grep -v '^\s*\.\.\.'
    local h; h=$(heavy)
    [[ -n "$h" ]] && echo "    DISTURBED: heavy process appeared during the step: ${h//$'\n'/; }"
    echo "    after:  $(uptime | sed 's/.*load/load/')"
  } | tee -a "$LOG"
}

echo "=== measure.sh ${1:-all} $(date -Is)" | tee -a "$LOG"
if [[ "${1:-}" == rerun ]]; then
  # Second pass: steps that were disturbed in the first pass, plus the CPU-split experiments.
  f=${PHONE[0]}; n=$(basename "$f")
  step "play vaapi 30s $n" $B play "$f" --seconds 30 --start 20 --watch-pid "$HYPR"
  step "play sw2 30s $n" $B play "$f" --sw --seconds 30 --start 20 --watch-pid "$HYPR"
  step "bench vaapi +download $n" $B bench "$f" --stage download --frames 900
  step "bench vaapi preview $n" $B bench "$f" --stage preview --frames 900
  step "bench vaapi preview, no rotation $n" $B bench "$f" --stage preview --frames 900 --no-rotate
  step "cli vaapi full download" bash -c "ffmpeg -v error -benchmark -hwaccel vaapi -hwaccel_output_format vaapi -i '$f' -frames:v 900 -vf hwdownload,format=nv12 -f null - "
  step "cli vaapi scale_vaapi 960x540 then download" bash -c "ffmpeg -v error -benchmark -hwaccel vaapi -hwaccel_output_format vaapi -i '$f' -frames:v 900 -vf scale_vaapi=w=960:h=540:format=nv12,hwdownload,format=nv12 -f null - "
  echo "=== done $(date -Is)" | tee -a "$LOG"
  exit 0
fi
for f in "${PHONE[@]}"; do
  n=$(basename "$f")
  step "index cold $n" $B index "$f" --drop-cache
  step "index warm $n" $B index "$f"
  step "bench vaapi decode-only $n" $B bench "$f" --stage decode --frames 1800
  step "bench vaapi +download $n" $B bench "$f" --stage download --frames 1800
  step "bench vaapi preview $n" $B bench "$f" --stage preview --frames 1800
  step "bench sw2 preview $n" $B bench "$f" --sw --threads 2 --stage preview --frames 1800
  step "bench sw4 preview $n" $B bench "$f" --sw --threads 4 --stage preview --frames 1800
  step "seek vaapi $n" $B seek-test "$f" --expected "media/$n"
  step "seek sw2 $n" $B seek-test "$f" --expected "media/$n" --sw
  step "play vaapi 30s $n" $B play "$f" --seconds 30 --start 20 --watch-pid "$HYPR"
  step "play sw2 30s $n" $B play "$f" --sw --seconds 30 --start 20 --watch-pid "$HYPR"
done
for f in "${SMALL[@]}"; do
  n=$(basename "$f")
  step "bench vaapi preview $n" $B bench "$f" --stage preview
  step "bench sw2 preview $n" $B bench "$f" --sw --stage preview
  step "seek vaapi $n" $B seek-test "$f" --expected "media/$n"
  step "seek sw2 $n" $B seek-test "$f" --expected "media/$n" --sw
  step "play $n" $B play "$f" --watch-pid "$HYPR"
done
if [[ ${#PHONE[@]} -gt 0 ]]; then
  # For M2: scaling on the GPU before the download vs downloading full 1080p (ffmpeg CLI, 900 frames).
  f=${PHONE[0]}
  step "cli vaapi full download" bash -c "ffmpeg -v error -benchmark -hwaccel vaapi -hwaccel_output_format vaapi -i '$f' -frames:v 900 -vf hwdownload,format=nv12 -f null - "
  step "cli vaapi scale_vaapi 960x540 then download" bash -c "ffmpeg -v error -benchmark -hwaccel vaapi -hwaccel_output_format vaapi -i '$f' -frames:v 900 -vf scale_vaapi=w=960:h=540:format=nv12,hwdownload,format=nv12 -f null - "
fi
echo "=== done $(date -Is)" | tee -a "$LOG"
