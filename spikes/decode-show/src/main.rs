//! Spike S2: decode and show. VAAPI decode -> NV12 -> gdk::MemoryTexture -> gtk::Picture,
//! frame-exact seeking through a frame index, and the measurements for the proxy verdict.
//! Results and how to run everything: RESULTS.md.
//!
//! Commands (all take a media file):
//!   probe        <file>                         stream facts incl. display rotation
//!   index        <file> [--drop-cache]          build the frame index, time it
//!   seek-test    <file> --expected <prefix> [--sw] [--n 20] [--seed 1]
//!   bench        <file> [--sw] [--threads 2] [--stage decode|download|preview] [--frames N] [--no-rotate]
//!   play         <file> [--sw] [--threads 2] [--seconds S] [--start S] [--watch-pid PID]
//!   colour-check <file> [--sw] [--png out.png]
//!   frame        <file> --at <seconds> --out <file.nv12>   dump one upright preview frame

mod bench;
mod convert;
mod decoder;
mod index;
mod probe;
mod seektest;
mod stats;
mod ui;
mod vaapi;

use std::time::Instant;

/// Tiny argument helper: `--name value` or flag `--name`.
struct Args(Vec<String>);
impl Args {
    fn value(&self, name: &str) -> Option<&str> {
        let i = self.0.iter().position(|a| a == name)?;
        self.0.get(i + 1).map(String::as_str)
    }
    fn flag(&self, name: &str) -> bool {
        self.0.iter().any(|a| a == name)
    }
    fn num<T: std::str::FromStr>(&self, name: &str, default: T) -> T {
        self.value(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
}

fn main() {
    ffmpeg_next::init().expect("ffmpeg init");
    ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Error);
    let argv: Vec<String> = std::env::args().collect();
    if argv.len() < 3 {
        eprintln!("usage: see the comment at the top of src/main.rs, or RESULTS.md");
        std::process::exit(2);
    }
    let (cmd, path) = (argv[1].as_str(), argv[2].clone());
    let a = Args(argv[3..].to_vec());
    let hw = !a.flag("--sw");
    let threads = a.num("--threads", 2usize);

    match cmd {
        "probe" => {
            let i = probe::probe(&path).expect("probe");
            println!(
                "{path}\n  stream {} {} {}x{}, time base {}/{}, avg fps {}/{}, r_frame_rate {}/{}\n  display matrix rotation {:?} (ffprobe sign), mirrored {}, we turn it {:?}",
                i.index, i.codec, i.width, i.height, i.time_base.0, i.time_base.1,
                i.avg_frame_rate.0, i.avg_frame_rate.1, i.r_frame_rate.0, i.r_frame_rate.1,
                i.matrix_rotation_deg, i.mirrored, i.rotation
            );
        }
        "index" => {
            if a.flag("--drop-cache") {
                drop_page_cache(&path);
            }
            let t0 = Instant::now();
            let idx = index::FrameIndex::build_by_packet_scan(&path).expect("index");
            let scan = t0.elapsed();
            let t1 = Instant::now();
            let cidx = index::FrameIndex::build_from_container_index(&path).expect("container index");
            let cont = t1.elapsed();
            let same = idx.frames.len() == cidx.frames.len()
                && idx.frames.iter().zip(&cidx.frames).all(|(a, b)| a.pts == b.pts && a.key == b.key);
            println!(
                "packet scan: {} frames, {} keyframes, {} discarded, {} duplicate PTS, {:.0} ms{}\ncontainer index: {} entries, {:.1} ms (incl. opening the file); same PTS+key list as the scan: {same}",
                idx.frames.len(), idx.keyframe_count(), idx.discarded, idx.duplicate_pts(),
                scan.as_secs_f64() * 1000.0,
                if a.flag("--drop-cache") { " (page cache dropped first: cold read)" } else { " (warm page cache)" },
                cidx.frames.len(), cont.as_secs_f64() * 1000.0
            );
        }
        "seek-test" => {
            let prefix = a.value("--expected").expect("--expected <prefix>").to_string();
            seektest::run(&path, &prefix, hw, threads, a.num("--n", 20), a.num("--seed", 1));
        }
        "bench" => bench::run(
            &path,
            hw,
            threads,
            a.value("--stage").unwrap_or("preview"),
            a.num("--frames", usize::MAX),
            a.num("--max-side", 960),
            !a.flag("--no-rotate"),
        ),
        "play" => ui::play(ui::PlayOptions {
            path,
            hw,
            threads,
            seconds: a.value("--seconds").and_then(|v| v.parse().ok()),
            start: a.num("--start", 0.0),
            max_side: a.num("--max-side", 960),
            watch_pid: a.value("--watch-pid").and_then(|v| v.parse().ok()),
        }),
        "colour-check" => ui::colour_check(
            path,
            hw,
            a.value("--png").unwrap_or("media/colour-check.png").to_string(),
        ),
        "frame" => {
            let at: f64 = a.num("--at", 0.0);
            let out = a.value("--out").expect("--out <file.nv12>");
            let info = probe::probe(&path).expect("probe");
            let idx = index::FrameIndex::build_by_packet_scan(&path).expect("index");
            let mut dec = decoder::VideoDecoder::open(&path, hw, threads).expect("open");
            // seconds (CLI convenience) -> ticks via whole milliseconds, then exact from here on.
            let t = (at * 1000.0).round() as i64 * (index::TICKS_PER_SECOND / 1000);
            let (d, _, _) = seektest::decode_frame_at(&mut dec, &idx, t).expect("no frame");
            let p = convert::PreviewConverter::new(a.num("--max-side", 960), info.rotation)
                .convert(&d.frame, d.pts, index::pts_to_ticks(d.pts, idx.time_base))
                .expect("convert");
            std::fs::write(out, &p.data).expect("write");
            println!("pts {} -> {}x{} {:?} written to {out}", p.pts, p.width, p.height, p.layout);
        }
        _ => eprintln!("unknown command {cmd}"),
    }
}

/// Asks the kernel to forget the cached pages of `path` (no root needed, file is not modified),
/// so the next read comes from the disk: a "cold" measurement.
fn drop_page_cache(path: &str) {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::open(path).expect("open");
    // SAFETY: advisory call on our own read-only file descriptor.
    let r = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    if r != 0 {
        eprintln!("posix_fadvise failed: {r}");
    }
}
