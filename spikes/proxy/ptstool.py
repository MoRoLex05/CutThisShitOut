#!/usr/bin/env python3
"""Exact timestamp helpers for the proxy spike (run with `python3 -I`).

All maths uses fractions.Fraction, never floats: a timestamp is
pts * time_base seconds, e.g. 3000 * 1/90000 = 1/30 s exactly.

Input files are ffprobe CSV dumps, one frame or packet per line:
    pts[,flags]          (flags contains "K" for keyframes, packets only)

Subcommands
  compare SRC.csv SRC_TB PROXY.csv PROXY_TB
      Frame count and every timestamp must be equal (as exact seconds).
      Prints a summary, exits 1 on any difference.
  gop PACKETS.csv
      Prints the largest distance between keyframes, in frames.
  positions PACKETS.csv TB N SEED
      Picks N random frames (reproducible with SEED). For each prints:
      frame_index pts seek_seconds frames_to_decode
      seek_seconds is the exact time rounded DOWN to whole microseconds, so
      `ffmpeg -ss` lands on this frame (the first frame with pts >= -ss).
      frames_to_decode = frames from the previous keyframe up to this one.
"""
import random
import sys
from fractions import Fraction


def read_pts(path):
    """Return (list of pts ints in file order, list of keyframe flags)."""
    pts, key = [], []
    with open(path) as f:
        for line in f:
            parts = line.strip().split(",")
            if not parts[0] or parts[0] == "N/A":
                raise SystemExit(f"{path}: frame without pts: {line!r}")
            pts.append(int(parts[0]))
            key.append(len(parts) > 1 and "K" in parts[1])
    return pts, key


def tb(text):
    num, den = text.split("/")
    return Fraction(int(num), int(den))


def compare(src_csv, src_tb, prx_csv, prx_tb):
    s, _ = read_pts(src_csv)
    p, _ = read_pts(prx_csv)
    s_tb, p_tb = tb(src_tb), tb(prx_tb)
    s_sec = [x * s_tb for x in s]
    p_sec = [x * p_tb for x in p]
    print(f"frames: source={len(s)} proxy={len(p)}")
    bad = [(i, a, b) for i, (a, b) in enumerate(zip(s_sec, p_sec)) if a != b]
    same_ints = s == p
    # VFR evidence: how many different frame-to-frame intervals the source has.
    srt = sorted(s_sec)
    gaps = {}
    for a, b in zip(srt, srt[1:]):
        gaps[b - a] = gaps.get(b - a, 0) + 1
    top = sorted(gaps.items(), key=lambda kv: -kv[1])[:4]
    print("source intervals (s, count): "
          + ", ".join(f"{g}={c}" for g, c in top)
          + (f" ... ({len(gaps)} distinct)" if len(gaps) > 4 else f" ({len(gaps)} distinct)"))
    print(f"pts integers identical: {same_ints}  (source tb {src_tb}, proxy tb {prx_tb})")
    if len(s) != len(p) or bad:
        for i, a, b in bad[:5]:
            print(f"  MISMATCH frame {i}: source {a} s ({float(a):.6f}), proxy {b} s ({float(b):.6f})")
        print(f"RESULT: FAIL ({len(bad)} differing timestamps, count diff {len(p) - len(s)})")
        return 1
    print(f"RESULT: PASS (all {len(s)} timestamps equal as exact fractions)")
    return 0


def gop(pk_csv):
    _, key = read_pts(pk_csv)
    idx = [i for i, k in enumerate(key) if k]
    dist = [b - a for a, b in zip(idx, idx[1:])] + [len(key) - idx[-1]]
    print(f"keyframes={len(idx)} frames={len(key)} max_gop={max(dist)} first_is_key={key[0]}")
    return 0


def positions(pk_csv, tb_text, n, seed):
    pts, key = read_pts(pk_csv)
    order = sorted(range(len(pts)), key=lambda i: pts[i])  # packets -> display order
    pts = [pts[i] for i in order]
    key = [key[i] for i in order]
    t = tb(tb_text)
    rng = random.Random(int(seed))
    for i in sorted(rng.sample(range(len(pts)), int(n))):
        k = i
        while not key[k]:
            k -= 1
        exact = pts[i] * t
        us = (exact * 1_000_000).__floor__()  # whole microseconds, rounded down
        print(f"{i} {pts[i]} {us // 1_000_000}.{us % 1_000_000:06d} {i - k + 1}")
    return 0


def main(argv):
    if len(argv) < 2:
        raise SystemExit(__doc__)
    cmd, args = argv[1], argv[2:]
    if cmd == "compare" and len(args) == 4:
        return compare(*args)
    if cmd == "gop" and len(args) == 1:
        return gop(*args)
    if cmd == "positions" and len(args) == 4:
        return positions(*args)
    raise SystemExit(__doc__)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
