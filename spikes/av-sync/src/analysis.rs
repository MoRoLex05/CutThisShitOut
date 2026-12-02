//! Measurement and reporting. Nothing here runs during playback.
//!
//! **A/V offset per beep** = (wall time the flash frame was first shown)
//!                         - (wall time the beep's first sample was audible).
//! - "Shown" = the presenter tick at which the flash frame went on screen (a real display adds
//!   up to one refresh until scan-out; see RESULTS.md).
//! - "Audible" = taken from the callback record of the buffer that contained the beep onset:
//!   now + cpal's reported delay + the onset's offset in the buffer. This is the device's own
//!   latency report, so the measurement is only as good as that report (see RESULTS.md).
//! - Positive = video late.

use crate::analysis_util::*;
use crate::audio::{AudioDecStats, CbRecord};
use crate::clock::audible_ns;
use crate::present::PresenterLog;
use crate::time::{RATE, TICKS_PER_SECOND, ticks_to_ms};
use crate::video::VideoDecStats;
use std::collections::BTreeMap;
use std::io::Write;

pub struct Run<'a> {
    pub t0: u64,
    pub events: &'a [(u64, String)],
    pub cb: &'a [CbRecord],
    pub presenter: &'a PresenterLog,
    pub video: &'a VideoDecStats,
    pub audio: &'a AudioDecStats,
    pub underrun_frames: u64,
    pub cpal_errors: u64,
    pub csv: Option<&'a str>,
}

pub fn report(r: &Run) {
    let ms = |ns: u64| (ns as f64 - r.t0 as f64) / 1e6;
    println!("== events (wall ms since play)");
    for (t, e) in r.events {
        println!("  {:>9.1}  {e}", ms(*t));
    }

    // ---------------------------------------------------------------- media check (in-app decode)
    let onset_err = r.audio.onsets.iter().map(|&p| (p - (p as f64 / RATE as f64).round() as i64 * RATE as i64).abs()).max();
    let flash_err = r.video.flash_pts.iter().map(|&t| (t - (t as f64 / TICKS_PER_SECOND as f64).round() as i64 * TICKS_PER_SECOND).abs()).max();
    println!("== media check (decoded in-app, before any seek)");
    println!("  first audio pts = {:?} samples (0 = AAC priming handled)", r.audio.first_pts_samples);
    println!("  beep onsets found = {}, max distance from whole second = {:?} samples", r.audio.onsets.len(), onset_err);
    println!("  flash frames found = {}, max distance from whole second = {:?} ticks", r.video.flash_pts.len(), flash_err);

    // ---------------------------------------------------------------- audio callbacks
    let cb = r.cb;
    let delays: Vec<f64> = cb.iter().map(|c| c.delay_ns as f64 / 1e6).collect();
    let periods: Vec<f64> = cb.iter().map(|c| c.frames as f64).collect();
    let intervals: Vec<f64> = cb.windows(2).map(|w| (w[1].now_ns - w[0].now_ns) as f64 / 1e6).collect();
    // How cpal's "callback" instant relates to our wall clock: constant offset = it is "now".
    let si_off: Vec<f64> = cb.iter().map(|c| (c.now_ns as f64 - c.cb_si_ns as f64) / 1e6).collect();
    let si_base = si_off.first().copied().unwrap_or(0.0);
    let si_rel: Vec<f64> = si_off.iter().map(|x| x - si_base).collect();
    // Anchor jitter: how far each new anchor lands from where the previous one predicted.
    // This is how much the clock "jumps" at each callback.
    let mut resid = Vec::new();
    let mut chain_start: Option<&CbRecord> = None;
    let mut best_chain: Option<(&CbRecord, &CbRecord)> = None;
    for w in cb.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let contiguous = a.run_len > 0
            && b.run_len > 0
            && a.want_gen == b.want_gen
            && b.run_start == 0
            && a.run_start + a.run_len == a.frames
            && b.first_pos == a.first_pos + a.run_len as i64;
        if contiguous {
            let predicted = audible_ns(a.anchor_ns, a.first_pos, b.first_pos);
            resid.push((b.anchor_ns as f64 - predicted as f64) / 1e6);
            let s = *chain_start.get_or_insert(a);
            if best_chain.is_none_or(|(x, y)| b.first_pos - s.first_pos > y.first_pos - x.first_pos) {
                best_chain = Some((s, b));
            }
        } else {
            chain_start = None;
        }
    }
    println!("== audio callbacks");
    println!("  callbacks = {}, frames per callback = {} .. {}", cb.len(), min(&periods), max(&periods));
    println!("  callback interval ms: {}", summary(&intervals));
    println!("  reported device delay ms (playback - callback): {}", summary(&delays));
    println!("  (now - cpal callback instant) drift over run ms: {}", summary(&si_rel));
    println!("  anchor jitter ms (new anchor vs. previous prediction): {}", summary(&resid));
    if let Some((a, b)) = best_chain {
        // Least-squares slope of anchor time vs. media position over the longest uninterrupted
        // run, skipping its first 2 s (the device delay is still settling there).
        let pts: Vec<(f64, f64)> = cb
            .iter()
            .filter(|c| c.run_len > 0 && c.want_gen == b.want_gen && c.first_pos >= a.first_pos + 2 * RATE as i64 && c.first_pos <= b.first_pos)
            .map(|c| (c.first_pos as f64 / RATE as f64, c.anchor_ns as f64 / 1e9))
            .collect();
        if pts.len() > 100 {
            let n = pts.len() as f64;
            let (mx, my) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
            let sxy: f64 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
            let sxx: f64 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
            let wall_per_media = sxy / sxx; // wall seconds per media second
            println!(
                "  device clock vs system clock (fit over {:.1} s): {:+.1} ppm (positive = audio device runs fast)",
                pts.last().unwrap().0 - pts[0].0,
                (1.0 / wall_per_media - 1.0) * 1e6
            );
        }
    }
    let discarded: u64 = cb.iter().map(|c| c.discarded as u64).sum();
    let abrupt: u64 = cb.iter().map(|c| c.abrupt as u64).sum();
    println!(
        "  underrun frames (silence while playing) = {}, stale frames discarded = {}, cut-short fades = {}, cpal errors = {}",
        r.underrun_frames, discarded, abrupt, r.cpal_errors
    );

    // ---------------------------------------------------------------- A/V offset per beep
    // Audible time of every beep onset (key: generation, second).
    let mut seg_start: BTreeMap<u32, i64> = BTreeMap::new();
    let mut audible: BTreeMap<(u32, i64), u64> = BTreeMap::new();
    for c in cb.iter().filter(|c| c.run_len > 0) {
        seg_start.entry(c.want_gen).or_insert(c.first_pos);
        let (lo, hi) = (c.first_pos, c.first_pos + c.run_len as i64);
        let mut n = lo.div_euclid(RATE as i64) + if lo.rem_euclid(RATE as i64) == 0 { 0 } else { 1 };
        while n * (RATE as i64) < hi {
            audible.entry((c.want_gen, n)).or_insert(audible_ns(c.anchor_ns, lo, n * RATE as i64));
            n += 1;
        }
    }
    let mut shown: BTreeMap<(u32, i64), u64> = BTreeMap::new();
    for s in r.presenter.shown.iter().filter(|s| s.flash && s.pts_ticks % TICKS_PER_SECOND == 0) {
        shown.entry((s.generation, s.pts_ticks / TICKS_PER_SECOND)).or_insert(s.now_ns);
    }
    let mut offsets = Vec::new();
    let mut at_seg_start = Vec::new();
    let mut missing_flash = Vec::new();
    let mut lines: BTreeMap<u32, String> = BTreeMap::new();
    for (&(g, n), &a_ns) in &audible {
        let start = seg_start.get(&g).copied().unwrap_or(i64::MIN);
        match shown.get(&(g, n)) {
            Some(&v_ns) => {
                let off = (v_ns as f64 - a_ns as f64) / 1e6;
                if n * RATE as i64 == start {
                    at_seg_start.push(format!("gen {g} beep {n}s: {off:+.1} ms"));
                } else {
                    offsets.push(off);
                    lines.entry(g).or_default().push_str(&format!(" {n}:{off:+.0}"));
                }
            }
            None => missing_flash.push((g, n)),
        }
    }
    println!("== A/V offset per beep (flash shown - beep audible), ms, positive = video late");
    for (g, l) in &lines {
        println!("  gen {g} (second:offset):{l}");
    }
    println!("  ALL: {}", summary(&offsets));
    let worst = offsets.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    println!(
        "  worst |offset| = {worst:.1} ms over {} beeps -> {}",
        offsets.len(),
        if worst <= 40.0 && !offsets.is_empty() { "PASS (<= 40 ms)" } else { "FAIL" }
    );
    if !at_seg_start.is_empty() {
        println!("  beeps exactly at a segment start (frame is shown at once, before audio): {}", at_seg_start.join("; "));
    }
    println!("  beeps whose flash frame was skipped (not shown): {}", missing_flash.len());

    // ---------------------------------------------------------------- presentation
    let ticks = &r.presenter.ticks;
    let lags: Vec<f64> = ticks
        .iter()
        .filter(|t| t.from_audio)
        .filter_map(|t| t.shown_pts.map(|p| ticks_to_ms(t.clock_ticks - p)))
        .collect();
    let frame_ms = 1000.0 / 30.0;
    let over_frame = lags.iter().filter(|&&l| l >= frame_ms + 0.001).count();
    let mut backwards = Vec::new();
    for w in ticks.windows(2) {
        if w[0].from_audio && w[1].from_audio && w[0].generation == w[1].generation && w[1].clock_ticks < w[0].clock_ticks {
            backwards.push(ticks_to_ms(w[1].clock_ticks - w[0].clock_ticks));
        }
    }
    let wake: Vec<f64> = ticks.iter().map(|t| t.wake_late_ns as f64 / 1e6).collect();
    println!("== presentation (60 Hz headless display)");
    println!("  ticks = {}, tick wake-up lateness ms: {}", ticks.len(), summary(&wake));
    println!("  shown-frame lag behind clock ms (0..33.3 = correct frame): {}", summary(&lags));
    println!("  ticks showing a frame >= 1 frame older than the clock: {} of {}", over_frame, lags.len());
    println!("  clock went backwards between ticks: {} times, worst {:.2} ms", backwards.len(), min(&backwards).min(0.0));
    let v = r.video;
    println!(
        "  video: decoded {} | sent {} | dropped at decoder (late) {} | preroll {} | catch-up episodes {} | shown {} | skipped by presenter {} | stale gen {}",
        v.decoded, v.sent, v.dropped_late, v.dropped_preroll, v.catch_up_episodes, r.presenter.shown.len(), r.presenter.skipped, r.presenter.stale
    );

    // ---------------------------------------------------------------- CSV dumps for plotting
    if let Some(prefix) = r.csv {
        let mut f = std::fs::File::create(format!("{prefix}-ticks.csv")).unwrap();
        writeln!(f, "wall_ms,gen,clock_ms,from_audio,shown_pts_ms").unwrap();
        for t in ticks {
            let sp = t.shown_pts.map(|p| format!("{:.3}", ticks_to_ms(p))).unwrap_or_default();
            writeln!(f, "{:.3},{},{:.3},{},{}", ms(t.now_ns), t.generation, ticks_to_ms(t.clock_ticks), t.from_audio as u8, sp).unwrap();
        }
        let mut f = std::fs::File::create(format!("{prefix}-cb.csv")).unwrap();
        writeln!(f, "wall_ms,delay_ms,frames,gen,run_start,run_len,first_pos,anchor_ms,underrun,discarded").unwrap();
        for c in cb {
            writeln!(
                f,
                "{:.3},{:.3},{},{},{},{},{},{:.3},{},{}",
                ms(c.now_ns), c.delay_ns as f64 / 1e6, c.frames, c.want_gen, c.run_start, c.run_len, c.first_pos,
                if c.anchor_ns > 0 { ms(c.anchor_ns) } else { 0.0 }, c.underrun, c.discarded
            )
            .unwrap();
        }
        println!("  wrote {prefix}-ticks.csv and {prefix}-cb.csv");
    }
}

// ------------------------------------------------------------------------------------------------
// scan-audio: analyse a recording of what was actually sent to the sound card (sink monitor).
// ------------------------------------------------------------------------------------------------

pub fn scan_audio(path: &str) {
    use ffmpeg_next as ffmpeg;
    let mut ictx = ffmpeg::format::input(&path).expect("open");
    let st = ictx.streams().best(ffmpeg::media::Type::Audio).expect("audio");
    let idx = st.index();
    let mut dec = ffmpeg::codec::context::Context::from_parameters(st.parameters()).unwrap().decoder().audio().unwrap();
    let rate = dec.rate();
    // Mix every decoded frame down to mono f32 (recordings are float or s16, packed or planar).
    let mut x: Vec<f32> = Vec::new();
    let mut frame = ffmpeg::frame::Audio::empty();
    let mut drain = |dec: &mut ffmpeg::decoder::Audio, x: &mut Vec<f32>| {
        use ffmpeg::format::{Sample, sample::Type};
        while dec.receive_frame(&mut frame).is_ok() {
            let (n, ch) = (frame.samples(), frame.channels() as usize);
            match frame.format() {
                Sample::F32(Type::Packed) => {
                    let d = &frame.plane::<(f32, f32)>(0)[..n];
                    assert_eq!(ch, 2, "expects stereo recordings");
                    x.extend(d.iter().map(|(l, r)| (l + r) / 2.0));
                }
                Sample::F32(Type::Planar) => {
                    let (l, r) = (&frame.plane::<f32>(0)[..n], &frame.plane::<f32>(ch.min(2) - 1)[..n]);
                    x.extend(l.iter().zip(r).map(|(l, r)| (l + r) / 2.0));
                }
                Sample::I16(Type::Packed) => {
                    let d = &frame.plane::<(i16, i16)>(0)[..n];
                    x.extend(d.iter().map(|(l, r)| (*l as f32 + *r as f32) / 65536.0));
                }
                other => panic!("unsupported sample format {other:?}"),
            }
        }
    };
    for (s, p) in ictx.packets() {
        if s.index() == idx {
            dec.send_packet(&p).unwrap();
            drain(&mut dec, &mut x);
        }
    }
    dec.send_eof().unwrap();
    drain(&mut dec, &mut x);

    let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    println!("== scan-audio {path}: {} samples @ {rate} Hz = {:.2} s, peak {:.4}", x.len(), x.len() as f64 / rate as f64, peak);
    if peak == 0.0 {
        println!("  silent");
        return;
    }
    let thr = 0.25 * peak;
    let gap = (rate / 100) as usize; // 10 ms of quiet ends a segment
    let mut segs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < x.len() {
        if x[i].abs() > thr {
            let start = i;
            let mut last = i;
            while i < x.len() && i - last < gap {
                if x[i].abs() > thr {
                    last = i;
                }
                i += 1;
            }
            segs.push((start, last));
        }
        i += 1;
    }
    // Clicks: sample-to-sample jumps a 1 kHz sine of this level can't make (max step = 0.13 * A).
    let clicks: Vec<usize> = (1..x.len()).filter(|&n| (x[n] - x[n - 1]).abs() > 0.35 * peak).collect();
    let t = |n: usize| n as f64 / rate as f64;
    let mut prev: Option<usize> = None;
    let mut full = 0;
    for &(a, b) in &segs {
        let dur = (b - a) as f64 * 1000.0 / rate as f64;
        let is_full = (dur - 100.0).abs() < 2.0;
        full += is_full as usize;
        let interval = prev.map(|p| format!("{:+.1} ms since previous start", (a - p) as f64 * 1000.0 / rate as f64)).unwrap_or_default();
        {
            println!("  beep at {:>8.4} s, {:>6.1} ms long {}  {interval}", t(a), dur, if is_full { "" } else { "(PARTIAL)" });
        }
        prev = Some(a);
    }
    let intervals: Vec<f64> = segs.windows(2).map(|w| (w[1].0 - w[0].0) as f64 * 1000.0 / rate as f64).collect();
    let regular: Vec<f64> = intervals.iter().copied().filter(|i| (i - 1000.0).abs() < 5.0).collect();
    println!("  segments = {}, full 100 ms beeps = {}, partial = {}", segs.len(), full, segs.len() - full);
    println!("  intervals within 1000 +- 5 ms: {} -> {}", regular.len(), summary(&regular));
    println!("  clicks (jump > 0.35 x peak) = {}{}", clicks.len(),
        if clicks.is_empty() { String::new() } else { format!(" at {:?} s", clicks.iter().take(10).map(|&n| (t(n) * 1000.0).round() / 1000.0).collect::<Vec<_>>()) });
}
