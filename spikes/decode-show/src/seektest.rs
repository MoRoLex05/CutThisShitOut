//! `seek-test`: random seeks, checked against ffprobe's frame list and ffmpeg's framemd5.
//!
//! For each target time t (in ticks):
//!   expected frame = largest PTS <= t in `ffprobe -show_frames` (computed from ffprobe's list only)
//!   our frame      = FrameIndex::frame_at_ticks(t) -> keyframe at or before it -> av_seek_frame ->
//!                    decode forward, dropping frames until the wanted PTS arrives
//! and the decoded pixels' MD5 must equal ffmpeg's MD5 for that frame.

use crate::convert::{PreviewConverter, frame_md5};
use crate::decoder::{Decoded, VideoDecoder};
use crate::index::{FrameIndex, pts_to_ticks};
use crate::probe;
use crate::stats::percentile;
use std::collections::HashMap;
use std::time::Instant;

pub struct Expected {
    /// PTS of every frame in presentation order (ffprobe -show_frames).
    pub pts: Vec<i64>,
    /// PTS -> MD5 (ffmpeg -f framemd5).
    pub md5: HashMap<i64, String>,
}

/// Loads `<prefix>.frames.csv` and `<prefix>.framemd5` written by gen-expected.sh.
pub fn load_expected(prefix: &str) -> Expected {
    let csv = std::fs::read_to_string(format!("{prefix}.frames.csv")).expect("frames.csv");
    // Lines look like "key_frame,pts,pict_type".
    let mut pts: Vec<i64> = csv
        .lines()
        .filter_map(|l| l.split(',').nth(1)?.trim().parse().ok())
        .collect();
    pts.sort();
    let md5txt = std::fs::read_to_string(format!("{prefix}.framemd5")).expect("framemd5");
    // Lines look like "0,  dts,  pts,  duration,  size, md5".
    let md5 = md5txt
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            Some((f.get(2)?.parse().ok()?, f.get(5)?.to_string()))
        })
        .collect();
    Expected { pts, md5 }
}

/// Small deterministic random generator (SplitMix64), so runs are repeatable without a crate.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

pub fn run(path: &str, expected_prefix: &str, hw: bool, threads: usize, n: usize, seed: u64) {
    let info = probe::probe(path).expect("probe");
    let exp = load_expected(expected_prefix);

    // --- Frame index vs ffprobe ---
    let t0 = Instant::now();
    let index = FrameIndex::build_by_packet_scan(path).expect("index");
    let index_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let our_pts: Vec<i64> = index.frames.iter().map(|f| f.pts).collect();
    println!(
        "index: {} frames ({} keyframes, {} discarded packets, {} duplicate PTS) in {:.0} ms; ffprobe lists {} frames; identical PTS list: {}",
        index.frames.len(),
        index.keyframe_count(),
        index.discarded,
        index.duplicate_pts(),
        index_ms,
        exp.pts.len(),
        our_pts == exp.pts
    );

    // --- Targets: n random times, plus a few edge cases ---
    let tb = index.time_base;
    let first = pts_to_ticks(exp.pts[0], tb);
    let last = pts_to_ticks(*exp.pts.last().unwrap(), tb);
    let span = (last - first + pts_to_ticks(3000, (1, 90000))) as u64; // a bit past the last frame
    let mut rng = Rng(seed);
    let mut targets: Vec<(String, i64)> = (0..n)
        .map(|i| (format!("random {i:2}"), first + (rng.next() % span) as i64))
        .collect();
    let second_key = index.frames.iter().filter(|f| f.key).nth(1).map(|f| f.pts);
    targets.push(("edge: first frame".into(), first));
    targets.push(("edge: last frame".into(), last));
    if let Some(k) = second_key {
        targets.push(("edge: 1 tick before 2nd keyframe".into(), pts_to_ticks(k, tb) - 1));
        targets.push(("edge: exactly 2nd keyframe".into(), pts_to_ticks(k, tb)));
    }

    // --- Seek and check ---
    let mut dec = VideoDecoder::open(path, hw, threads).expect("open decoder");
    let mut conv = PreviewConverter::new(960, info.rotation);
    let mut pass = 0;
    let mut times = Vec::new();
    let mut hw_frames = 0;
    let mut retries_total = 0;
    println!(
        "decoder: {} ({}), {} targets",
        if dec.hw_attached { "VAAPI attached" } else { "software" },
        info.codec,
        targets.len()
    );
    for (label, t) in &targets {
        // Expected answer, from ffprobe's list only.
        let exp_i = exp.pts.partition_point(|&p| pts_to_ticks(p, tb) <= *t).checked_sub(1);
        let Some(exp_i) = exp_i else {
            println!("{label}: before first frame, skipped");
            continue;
        };
        let exp_pts = exp.pts[exp_i];

        let start = Instant::now();
        let got = decode_frame_at(&mut dec, &index, *t);
        let Some((got, decoded, retries)) = got else {
            println!("{label}: FAIL, no frame decoded");
            continue;
        };
        // Time to a frame ready for the screen: includes scaling + rotation for the preview.
        let _preview = conv
            .convert(&got.frame, got.pts, pts_to_ticks(got.pts, tb))
            .expect("convert");
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        times.push(ms);
        retries_total += retries;
        hw_frames += got.was_hw as usize;

        let md5 = frame_md5(&got.frame);
        let md5_ok = exp.md5.get(&exp_pts) == Some(&md5);
        let ok = got.pts == exp_pts && md5_ok;
        pass += ok as usize;
        println!(
            "{label:34} t={:>16} expect pts {:>9} got {:>9} md5 {} {:>5} decoded {:>3} frames, {:>6.1} ms{} {}",
            t,
            exp_pts,
            got.pts,
            if md5_ok { "match" } else { "DIFF " },
            if got.was_hw { "[hw]" } else { "[sw]" },
            decoded,
            ms,
            if retries > 0 { format!(" ({retries} retries)") } else { String::new() },
            if ok { "PASS" } else { "FAIL" }
        );
    }
    times.sort_by(f64::total_cmp);
    println!(
        "RESULT: {pass}/{} seeks exact (pts + md5); {} frames came from VAAPI; keyframe retries {}; reopens {}; time to preview frame p50 {:.1} ms, p90 {:.1} ms, max {:.1} ms",
        targets.len(),
        hw_frames,
        retries_total,
        dec.reopens,
        percentile(&times, 0.5),
        percentile(&times, 0.9),
        times.last().copied().unwrap_or(f64::NAN)
    );
}

/// The seek itself (what M2's `seek_to` will do): frame index says which frame is shown at `t`
/// (largest PTS <= t); jump to the keyframe at or before it; decode forward until that PTS arrives.
/// Returns the frame, how many frames were decoded, and how many times we had to start one
/// keyframe earlier because the wanted frame was not produced (open-GOP safety net).
pub fn decode_frame_at(
    dec: &mut VideoDecoder,
    index: &FrameIndex,
    t: i64,
) -> Option<(Decoded, usize, usize)> {
    let want = index.frame_at_ticks(t)?;
    let want_pts = index.frames[want].pts;
    let mut key = index.keyframe_at_or_before(want)?;
    let (mut decoded, mut retries) = (0, 0);
    let mut rewound = false;
    loop {
        if rewound || dec.seek_to_keyframe(index.frames[key].dts).is_err() {
            if key != 0 {
                return None;
            }
            dec.rewind().ok()?;
            rewound = true;
        }
        let mut found = None;
        // Frames before the target are dropped while still on the GPU; only the target is
        // copied to RAM (a 1080p download costs far more than decoding it).
        while let Some(d) = dec.next_frame_no_download().ok()? {
            decoded += 1;
            if d.pts >= want_pts {
                found = Some(d);
                break;
            }
        }
        match found {
            Some(mut d) if d.pts == want_pts => {
                if d.was_hw {
                    d.frame = crate::vaapi::download(&d.frame).ok()?;
                }
                return Some((d, decoded, retries));
            }
            // Overshot or ran out: start one keyframe earlier.
            _ if key > 0 => {
                retries += 1;
                key = index.keyframe_at_or_before(key - 1).unwrap_or(0);
            }
            // Nothing from the very first keyframe although the seek "worked": the demuxer can't
            // really seek. Reopen once and try again.
            None if !rewound => rewound = true,
            _ => return None,
        }
    }
}
