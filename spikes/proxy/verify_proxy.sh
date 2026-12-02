#!/usr/bin/env bash
# verify_proxy.sh: check a proxy against its source.
#
# Usage: verify_proxy.sh SOURCE PROXY.mp4
#
# Checks (each prints PASS or FAIL; the script exits 1 if any check fails):
#   1a. packets: same count, same timestamps (exact fractions), sorted by pts.
#   1b. frames:  decode BOTH files completely (ffprobe -show_frames) and
#                compare every frame's pts. This is the real criterion: it is
#                what a decoder hands to the app.
#   2.  rotation: proxy carries the same display-matrix rotation as the
#                source; proxy shorter side is 540 px (or the source's size if
#                smaller); aspect ratio kept; no audio stream.
#   3.  keyframes: at most 15 frames between keyframes; first frame is one.
#   4.  picture: both files shown the way a player shows them (ffmpeg applies
#                each file's own rotation), the source scaled to the proxy's
#                displayed size, SSIM over EVERY frame pair. If the proxy were
#                sideways the sizes would not even match; if frames were
#                shifted by one, the per-frame minimum would drop.
#   5.  writes media/<proxy>.compare.jpg: source | proxy side by side (middle
#                frame, upright) for a human look.
#
# All generated lists go to spikes/proxy/media/ (ignored by git).
set -euo pipefail
. "$(dirname "$0")/lib.sh"

[[ $# -eq 2 ]] || die "usage: $0 SOURCE PROXY.mp4"
src="$1" prx="$2"
name="$(basename "${prx%.mp4}")"
out="$MEDIA_DIR/verify-$name"
fail=0
py() { python3 -I "$SPIKE_DIR/ptstool.py" "$@"; }
mark() { if [[ $1 == 0 ]]; then echo "  -> PASS"; else echo "  -> FAIL"; fail=1; fi; }

src_tb=$(probe "$src" time_base)
prx_tb=$(probe "$prx" time_base)
echo "== $name"
echo "source: $src ($(probe "$src" width)x$(probe "$src" height), tb $src_tb, rotation $(rotation "$src"))"
echo "proxy:  $prx ($(probe "$prx" width)x$(probe "$prx" height), tb $prx_tb, rotation $(rotation "$prx"), $(stat -c %s "$prx") bytes)"

# --- 1a. packets -------------------------------------------------------------
echo "-- 1a. packet timestamps"
ffprobe -v error -select_streams v:0 -show_entries packet=pts,flags -of csv=p=0 "$src" \
    | sort -t, -k1,1n > "$out.src.packets.csv"
ffprobe -v error -select_streams v:0 -show_entries packet=pts,flags -of csv=p=0 "$prx" \
    | sort -t, -k1,1n > "$out.prx.packets.csv"
set +e; py compare "$out.src.packets.csv" "$src_tb" "$out.prx.packets.csv" "$prx_tb"; r=$?; set -e; mark $r

# --- 1b. decoded frames --------------------------------------------------------
echo "-- 1b. decoded frame timestamps (full decode of both files)"
ffprobe -v error -select_streams v:0 -show_entries frame=pts -of csv=p=0 "$src" > "$out.src.frames.csv"
ffprobe -v error -select_streams v:0 -show_entries frame=pts -of csv=p=0 "$prx" > "$out.prx.frames.csv"
set +e; py compare "$out.src.frames.csv" "$src_tb" "$out.prx.frames.csv" "$prx_tb"; r=$?; set -e; mark $r

# --- 2. rotation, size, audio ------------------------------------------------
echo "-- 2. rotation / size / streams"
sw=$(probe "$src" width) sh=$(probe "$src" height)
pw=$(probe "$prx" width) ph=$(probe "$prx" height)
srot=$(rotation "$src") prot=$(rotation "$prx")
nstreams=$(ffprobe -v error -show_entries format=nb_streams -of default=nw=1:nk=1 "$prx")
short_p=$(( pw < ph ? pw : ph )) short_s=$(( sw < sh ? sw : sh ))
expect_short=$(( short_s < 540 ? short_s : 540 ))
# aspect check: |sw*ph - sh*pw| must be less than one pixel row/column of error
aspect_err=$(( sw * ph - sh * pw )); aspect_err=${aspect_err#-}
max_err=$(( (sw > sh ? sw : sh) * 2 ))
echo "  rotation source=$srot proxy=$prot; stored proxy ${pw}x${ph}; shorter side $short_p (want $expect_short); streams=$nstreams (want 1)"
if [[ "$srot" == "$prot" && $short_p == "$expect_short" && $aspect_err -le $max_err && $nstreams == 1 ]]; then mark 0; else mark 1; fi

# --- 3. keyframes ------------------------------------------------------------
echo "-- 3. keyframe spacing"
g=$(py gop "$out.prx.packets.csv"); echo "  proxy: $g"
max_gop=$(sed -E 's/.*max_gop=([0-9]+).*/\1/' <<<"$g")
if [[ $max_gop -le 15 && "$g" == *first_is_key=True* ]]; then mark 0; else mark 1; fi
echo "  source: $(py gop "$out.src.packets.csv")"

# --- 4. picture: upright and frame-aligned ------------------------------------
echo "-- 4. SSIM, every frame, both displayed upright by ffmpeg's autorotate"
# Displayed size of the proxy = stored size, swapped for a 90/270 rotation.
case "${prot#-}" in 90|270) dw=$ph dh=$pw ;; *) dw=$pw dh=$ph ;; esac
rm -f "$out.ssim.log"
ffmpeg -hide_banner -nostdin -v error -i "$prx" -i "$src" -lavfi \
    "[1:v]scale=${dw}:${dh}:flags=bicubic[ref];[0:v][ref]ssim=stats_file=$out.ssim.log" \
    -f null - 2>&1 | tail -n 3 || true
if [[ -s "$out.ssim.log" ]]; then
    r=0; awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^All:/) { split($i, a, ":"); v = a[2];
            s += v; n++; if (n == 1 || v < m) { m = v; mf = $1 } } }
         END { printf "  displayed %sx%s: frames=%d mean SSIM=%.4f min SSIM=%.4f (%s)\n", dw, dh, n, s/n, m, mf;
               exit !(m > 0.80 && s/n > 0.90) }' dw="$dw" dh="$dh" "$out.ssim.log" || r=1
    mark $r
    echo "  frames compared: $(wc -l < "$out.ssim.log") (must equal the frame count above)"
else
    echo "  no SSIM output (sizes differ? = proxy not upright)"; mark 1
fi

# --- 5. picture for a human --------------------------------------------------
mid=$(awk -v d="$(ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 "$src")" 'BEGIN{printf "%.3f", d/2}')
ffmpeg -hide_banner -nostdin -v error -y -ss "$mid" -i "$src" -ss "$mid" -i "$prx" -lavfi \
    "[0:v]scale=${dw}:${dh}[a];[a][1:v]hstack=inputs=2,scale=-2:480" -frames:v 1 -q:v 3 \
    "$MEDIA_DIR/$name.compare.jpg"
echo "-- 5. wrote $MEDIA_DIR/$name.compare.jpg (left: source, right: proxy, both as a player shows them)"

if (( fail )); then echo "OVERALL: FAIL"; exit 1; fi
echo "OVERALL: PASS"
