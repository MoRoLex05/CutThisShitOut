//! The GTK part: a window with a `gtk::Picture` that shows NV12 (or RGBA) memory textures.
//!
//! Threads (ADR 0003 in miniature):
//!   decode thread: decode -> scale/rotate -> PreviewFrame -> bounded channel (4 frames).
//!                  A full channel blocks the decoder, which is what limits CPU use.
//!   UI thread:     on every frame-clock tick, take the newest frame whose time <= clock and show it.
//!                  It never waits: `try_recv` only. Older due frames are skipped ("dropped").
//! There is no audio here (that is spike S3), so the clock is the GTK frame clock.

use crate::convert::{Colour, Layout, PreviewConverter, PreviewFrame};
use crate::decoder::VideoDecoder;
use crate::index::pts_to_ticks;
use crate::probe;
use crate::stats::{cpu_line, machine_cpu, other_process_cpu, process_cpu};
use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct PlayOptions {
    pub path: String,
    pub hw: bool,
    pub threads: usize,
    pub seconds: Option<f64>,
    pub start: f64,
    pub max_side: u32,
    pub watch_pid: Option<u32>,
}

/// Ticks per microsecond of the GTK frame clock: 254,016,000,000 / 1,000,000, exact.
const TICKS_PER_US: i64 = 254_016;

enum Msg {
    Frame(PreviewFrame),
    End { decoded: usize, hw: usize, error: Option<String> },
}

// ---------------------------------------------------------------- decode thread

fn decode_thread(o: PlayOptions, tx: SyncSender<Msg>) {
    let (mut decoded, mut hw) = (0, 0);
    let result = (|| -> Result<(), ffmpeg_next::Error> {
        let info = probe::probe(&o.path)?;
        let mut dec = VideoDecoder::open(&o.path, o.hw, o.threads)?;
        let tb = dec.time_base;
        // Start position: jump to the keyframe before it, then drop frames until we reach it.
        // seconds -> PTS with integer maths on milliseconds (the CLI argument is only a hint).
        let start_pts = (o.start * 1000.0).round() as i64 * tb.1 as i64 / (1000 * tb.0 as i64);
        if start_pts > 0 {
            dec.seek_to_keyframe(start_pts)?;
        }
        let mut conv = PreviewConverter::new(o.max_side, info.rotation);
        while let Some(d) = dec.next_frame()? {
            decoded += 1;
            hw += d.was_hw as usize;
            if d.pts < start_pts {
                continue;
            }
            let p = conv.convert(&d.frame, d.pts, pts_to_ticks(d.pts, tb))?;
            if tx.send(Msg::Frame(p)).is_err() {
                return Ok(()); // window closed
            }
        }
        Ok(())
    })();
    let _ = tx.send(Msg::End { decoded, hw, error: result.err().map(|e| e.to_string()) });
}

// ---------------------------------------------------------------- textures

/// GTK colour state for a CICP description (cached: building one is not free).
fn colour_state(c: Colour, cache: &mut HashMap<Colour, gdk::ColorState>) -> gdk::ColorState {
    cache
        .entry(c)
        .or_insert_with(|| {
            let p = gdk::CicpParams::new();
            p.set_color_primaries(c.primaries);
            p.set_transfer_function(c.transfer);
            p.set_matrix_coefficients(c.matrix);
            p.set_range(if c.full_range { gdk::CicpRange::Full } else { gdk::CicpRange::Narrow });
            p.build_color_state().unwrap_or_else(|e| {
                eprintln!("GTK refused colour {c:?} ({e}); falling back to sRGB");
                gdk::ColorState::srgb()
            })
        })
        .clone()
}

/// Colour description we hand to GTK for a frame.
///
/// FINDING (colour check): if we pass the file's transfer function "BT.709" (CICP 1), GTK
/// colour-manages it as scene light (inverse BT.709 camera curve -> sRGB) and mid-grey 126 becomes
/// ~137: mid-tones look lifted compared with ffmpeg, mpv, browsers and phones, which all show
/// BT.709/BT.601 SDR code values as they are. Our exports are watched in those players, so for
/// "what you see is what you export" we tag SDR video with the sRGB transfer (CICP 13). GTK then
/// does only the matrix and range conversion. Primaries and matrix stay as the file says.
pub fn display_colour(c: Colour) -> Colour {
    // 1 = BT.709, 6 = BT.601 (SMPTE 170M), 14/15 = BT.2020 10/12-bit (same SDR curve), 4/5 = gamma.
    let sdr = matches!(c.transfer, 1 | 4 | 5 | 6 | 14 | 15);
    Colour { transfer: if sdr { 13 } else { c.transfer }, ..c }
}

/// Wraps a preview frame as a GTK texture. No pixel copy here: the Vec moves into glib::Bytes.
/// GTK uploads it to the GPU when it draws, and for NV12 its shader does YUV -> RGB.
/// `as_is`: pass the file's colour description unchanged (only for the colour check).
fn texture(f: PreviewFrame, cache: &mut HashMap<Colour, gdk::ColorState>, as_is: bool) -> gdk::Texture {
    let (w, h) = (f.width as usize, f.height as usize);
    let cs = colour_state(if as_is { f.colour } else { display_colour(f.colour) }, cache);
    let bytes = glib::Bytes::from_owned(f.data);
    let b = gdk::MemoryTextureBuilder::new()
        .set_bytes(Some(&bytes))
        .set_width(w as i32)
        .set_height(h as i32);
    match f.layout {
        // NV12 = GDK_MEMORY_G8_B8R8_420: plane 0 = Y, plane 1 = interleaved U (B) / V (R).
        Layout::Nv12 => b
            .set_format(gdk::MemoryFormat::G8B8r8420)
            .set_stride_for_plane(0, w)
            .set_stride_for_plane(1, w)
            .set_offset(1, w * h)
            .set_color_state(&cs)
            .build(),
        Layout::Rgba => b.set_format(gdk::MemoryFormat::R8g8b8a8).set_stride(w * 4).build(),
    }
}

// ---------------------------------------------------------------- player state (UI thread)

struct Player {
    rx: Receiver<Msg>,
    /// Next frame, not due yet.
    pending: Option<PreviewFrame>,
    /// (frame-clock µs, media ticks) at the moment the first frame was shown.
    origin: Option<(i64, i64)>,
    shown: usize,
    /// Skipped because a newer frame was due in the same display refresh: two frames closer
    /// together than one refresh (VFR bursts) can never both be shown. Not a performance problem.
    refresh_skips: usize,
    /// Skipped although it was already due at an earlier tick: it arrived too late (decoder or
    /// UI too slow). This is the number that matters for "can it keep up".
    dropped: usize,
    /// Media clock at the previous tick.
    prev_clock: i64,
    late: usize,
    max_late_ms: f64,
    first_ticks: i64,
    last_ticks: i64,
    start: Option<(Instant, Duration, (u64, u64), Option<Duration>)>,
    cache: HashMap<Colour, gdk::ColorState>,
    end: Option<(usize, usize, Option<String>)>,
    last_report: Instant,
    opts: PlayOptions,
}

impl Player {
    /// One frame-clock tick. Returns true when playback is over.
    fn tick(&mut self, picture: &gtk::Picture, now_us: i64) -> bool {
        let mut to_show: Option<PreviewFrame> = None;
        loop {
            let next = match self.pending.take() {
                Some(f) => Some(f),
                None => match self.rx.try_recv() {
                    Ok(Msg::Frame(f)) => Some(f),
                    Ok(Msg::End { decoded, hw, error }) => {
                        self.end = Some((decoded, hw, error));
                        None
                    }
                    Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => None,
                },
            };
            let Some(f) = next else { break };
            // The clock starts when the first frame is available.
            let (o_us, o_ticks) = *self.origin.get_or_insert((now_us, f.ticks));
            let clock = o_ticks + (now_us - o_us) * TICKS_PER_US;
            if f.ticks <= clock {
                // A newer frame is also due: skip the older one, and say why.
                if let Some(old) = &to_show {
                    if old.ticks > self.prev_clock {
                        self.refresh_skips += 1;
                    } else {
                        self.dropped += 1;
                    }
                }
                to_show = Some(f);
            } else {
                self.pending = Some(f);
                break;
            }
        }
        if let Some((o_us, o_ticks)) = self.origin {
            self.prev_clock = o_ticks + (now_us - o_us) * TICKS_PER_US;
        }
        if let Some(f) = to_show {
            let (o_us, o_ticks) = self.origin.unwrap();
            let clock = o_ticks + (now_us - o_us) * TICKS_PER_US;
            let late_ms = (clock - f.ticks) as f64 / 254_016_000.0;
            if self.shown == 0 {
                self.first_ticks = f.ticks;
                self.start = Some((
                    Instant::now(),
                    process_cpu(),
                    machine_cpu(),
                    self.opts.watch_pid.and_then(other_process_cpu),
                ));
            }
            self.max_late_ms = self.max_late_ms.max(late_ms);
            // ADR 0003 target: within +-1 frame (~40 ms).
            self.late += (late_ms > 40.0) as usize;
            self.shown += 1;
            self.last_ticks = f.ticks;
            picture.set_paintable(Some(&texture(f, &mut self.cache, false)));
        }
        if self.last_report.elapsed() > Duration::from_secs(5) && self.shown > 0 {
            self.last_report = Instant::now();
            eprintln!("  ... shown {} dropped {} refresh skips {} late {}", self.shown, self.dropped, self.refresh_skips, self.late);
        }
        let time_up = match (self.opts.seconds, self.start) {
            (Some(s), Some((t0, ..))) => t0.elapsed().as_secs_f64() >= s,
            _ => false,
        };
        let finished = self.end.is_some() && self.pending.is_none();
        finished || time_up
    }

    fn report(&self, renderer: &str) {
        let Some((t0, cpu0, (mb0, mt0), hypr0)) = self.start else {
            println!("no frame was shown");
            return;
        };
        let wall = t0.elapsed();
        let cpu = process_cpu() - cpu0;
        let (mb1, mt1) = machine_cpu();
        let media_s = (self.last_ticks - self.first_ticks) as f64 / 254_016_000_000.0;
        println!("play {} [{}]", self.opts.path, if self.opts.hw { "vaapi requested" } else { "software" });
        println!("  renderer: {renderer}");
        println!(
            "  shown {} frames in {:.2} s = {:.1} fps (media advanced {:.2} s); dropped (late) {}; refresh skips {}; late (>40 ms) {}; max lateness {:.1} ms",
            self.shown,
            wall.as_secs_f64(),
            self.shown as f64 / wall.as_secs_f64(),
            media_s,
            self.dropped,
            self.refresh_skips,
            self.late,
            self.max_late_ms
        );
        println!("  this process: {}", cpu_line(cpu, wall));
        println!(
            "  whole machine busy (all processes, 4 threads): {:.0} %",
            100.0 * (mb1 - mb0) as f64 / (mt1 - mt0).max(1) as f64
        );
        if let (Some(pid), Some(h0)) = (self.opts.watch_pid, hypr0)
            && let Some(h1) = other_process_cpu(pid)
        {
            println!(
                "  watched pid {pid} (compositor): {:.0} % of one core",
                100.0 * (h1 - h0).as_secs_f64() / wall.as_secs_f64()
            );
        }
        if let Some((decoded, hw, err)) = &self.end {
            println!("  decoder: {decoded} frames decoded, {hw} via VAAPI, error: {err:?}");
        }
    }
}

fn new_app() -> gtk::Application {
    gtk::Application::builder()
        .application_id("org.cutthisshitout.DecodeShowSpike")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build()
}

fn renderer_name(window: &gtk::ApplicationWindow) -> String {
    window.renderer().map(|r| r.type_().name().to_string()).unwrap_or_else(|| "?".into())
}

pub fn play(opts: PlayOptions) {
    let app = new_app();
    app.connect_activate(move |app| {
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.set_can_shrink(true);
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title(format!("decode-show: {}", opts.path.rsplit('/').next().unwrap_or("")))
            .default_width(600)
            .default_height(800)
            .child(&picture)
            .build();

        let (tx, rx) = sync_channel::<Msg>(4);
        let o = opts.clone();
        std::thread::spawn(move || decode_thread(o, tx));

        let player = Rc::new(RefCell::new(Player {
            rx,
            pending: None,
            origin: None,
            shown: 0,
            refresh_skips: 0,
            dropped: 0,
            prev_clock: i64::MIN,
            late: 0,
            max_late_ms: 0.0,
            first_ticks: 0,
            last_ticks: 0,
            start: None,
            cache: HashMap::new(),
            end: None,
            last_report: Instant::now(),
            opts: opts.clone(),
        }));
        let win = window.clone();
        let app = app.clone();
        picture.add_tick_callback(move |pic, clock| {
            let done = player.borrow_mut().tick(pic, clock.frame_time());
            if done {
                player.borrow().report(&renderer_name(&win));
                app.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        window.present();
    });
    app.run_with_args::<&str>(&[]);
}

// ---------------------------------------------------------------- colour + rotation check

/// Upright test pattern of gen-media.sh: (name, x fraction, y fraction, expected sRGB).
const PATCHES: [(&str, f32, f32, [u8; 3]); 6] = [
    ("top-left red", 0.25, 1.0 / 6.0, [255, 0, 0]),
    ("top-right green", 0.75, 1.0 / 6.0, [0, 255, 0]),
    ("middle-left blue", 0.25, 0.5, [0, 0, 255]),
    ("middle-right grey", 0.75, 0.5, [128, 128, 128]),
    ("bottom-left white", 0.25, 5.0 / 6.0, [255, 255, 255]),
    ("bottom-right black", 0.75, 5.0 / 6.0, [0, 0, 0]),
];

/// Draws `tex` with the window's GPU renderer (the same shader path as on screen) and reads the
/// result back as 8-bit sRGB RGBA.
fn render_and_download(window: &gtk::ApplicationWindow, tex: &gdk::Texture) -> (Vec<u8>, usize) {
    let (w, h) = (tex.width() as f32, tex.height() as f32);
    let node = gsk::TextureNode::new(tex, &graphene::Rect::new(0.0, 0.0, w, h));
    let renderer = window.renderer().expect("renderer");
    let out = renderer.render_texture(&node, None);
    download(&out)
}

fn download(tex: &gdk::Texture) -> (Vec<u8>, usize) {
    let mut d = gdk::TextureDownloader::new(tex);
    d.set_format(gdk::MemoryFormat::R8g8b8a8);
    d.set_color_state(&gdk::ColorState::srgb());
    let (bytes, stride) = d.download_bytes();
    (bytes.to_vec(), stride)
}

/// The colour a standard player shows for the NV12 sample at a patch: BT.709 limited-range
/// YCbCr -> R'G'B' with the textbook coefficients, no transfer-function change. This is what
/// `ffmpeg -vf scale=out_range=pc,format=rgb24`, mpv and browsers produce.
fn reference_rgb(nv12: &[u8], w: u32, h: u32, fx: f32, fy: f32) -> [u8; 3] {
    let (w, h) = (w as usize, h as usize);
    let (x, y) = ((fx * w as f32) as usize, (fy * h as f32) as usize);
    let luma = nv12[y * w + x] as f64 - 16.0;
    let uv = w * h + (y / 2) * w + (x / 2) * 2;
    let (cb, cr) = (nv12[uv] as f64 - 128.0, nv12[uv + 1] as f64 - 128.0);
    let to8 = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    [
        to8(1.164384 * luma + 1.792741 * cr),
        to8(1.164384 * luma - 0.213249 * cb - 0.532909 * cr),
        to8(1.164384 * luma + 2.112402 * cb),
    ]
}

/// Prints the six patches; returns how many are within `tol` of the reference colour.
fn check_patches(label: &str, px: &(Vec<u8>, usize), refs: &[[u8; 3]; 6], w: u32, h: u32, tol: i32) -> usize {
    let (data, stride) = px;
    let mut ok = 0;
    println!("  {label}:");
    for ((name, fx, fy, nominal), want) in PATCHES.iter().zip(refs) {
        let (x, y) = ((fx * w as f32) as usize, (fy * h as f32) as usize);
        let i = y * stride + x * 4;
        let got = [data[i], data[i + 1], data[i + 2]];
        let good = (0..3).all(|c| (got[c] as i32 - want[c] as i32).abs() <= tol);
        ok += good as usize;
        println!(
            "    {name:20} pattern {nominal:?} reference {want:?} got {got:?} {}",
            if good { "ok" } else { "WRONG" }
        );
    }
    ok
}

pub fn colour_check(path: String, hw: bool, png_out: String) {
    let app = new_app();
    app.connect_activate(move |app| {
        let picture = gtk::Picture::new();
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("decode-show colour check")
            .default_width(400)
            .default_height(700)
            .child(&picture)
            .build();
        window.present();
        let (path, png_out, app) = (path.clone(), png_out.clone(), app.clone());
        // Give the window a moment to be mapped so it has a GPU renderer.
        glib::timeout_add_local_once(Duration::from_millis(500), move || {
            // A test tool: decoding one frame on the UI thread is fine here (never in the app).
            let info = probe::probe(&path).expect("probe");
            let mut dec = VideoDecoder::open(&path, hw, 2).expect("open");
            let d = dec.next_frame().expect("decode").expect("no frame");
            let p = PreviewConverter::new(960, info.rotation)
                .convert(&d.frame, d.pts, 0)
                .expect("convert");
            println!(
                "colour check {path} [{}]: stored {}x{}, display rotation {:?} -> preview {}x{} {:?}, colour {:?}",
                if d.was_hw { "vaapi" } else { "sw" },
                d.frame.width(),
                d.frame.height(),
                info.rotation,
                p.width,
                p.height,
                p.layout,
                p.colour
            );
            println!("  GTK renderer: {}", renderer_name(&window));
            let (w, h) = (p.width, p.height);
            let refs = PATCHES.map(|(_, fx, fy, _)| reference_rgb(&p.data, w, h, fx, fy));
            // Same pixels, deliberately wrong description (BT.601 matrix, full range): the check
            // must be able to tell the difference, otherwise it proves nothing.
            let wrong = PreviewFrame {
                colour: Colour { matrix: 6, full_range: true, ..p.colour },
                data: p.data.clone(),
                ..p
            };
            let as_is = PreviewFrame { data: p.data.clone(), ..p };
            let mut cache = HashMap::new();
            let tex = texture(p, &mut cache, false); // what `play` shows (sRGB transfer tag)
            let tex_as_is = texture(as_is, &mut cache, true); // file's BT.709 transfer tag
            let tex_wrong = texture(wrong, &mut cache, true);
            picture.set_paintable(Some(&tex));

            const TOL: i32 = 3;
            let ok_gpu = check_patches("GPU renderer, sRGB transfer tag (play path)", &render_and_download(&window, &tex), &refs, w, h, TOL);
            let ok_cpu = check_patches("GTK CPU download, sRGB transfer tag", &download(&tex), &refs, w, h, TOL);
            let ok_as_is = check_patches("GPU renderer, file's BT.709 transfer tag as is", &render_and_download(&window, &tex_as_is), &refs, w, h, TOL);
            let ok_wrong = check_patches("GPU renderer, WRONG matrix+range (control)", &render_and_download(&window, &tex_wrong), &refs, w, h, TOL);
            let node = gsk::TextureNode::new(&tex, &graphene::Rect::new(0.0, 0.0, w as f32, h as f32));
            if let Some(r) = window.renderer() {
                let _ = r.render_texture(&node, None).save_to_png(&png_out);
                println!("  rendered frame saved to {png_out}");
            }
            println!(
                "RESULT: play path GPU {ok_gpu}/6, CPU {ok_cpu}/6 within +-{TOL} of the reference; BT.709-transfer tag {ok_as_is}/6; wrong-info control {ok_wrong}/6 (must be < 6) -> {}",
                if ok_gpu == 6 && ok_cpu == 6 && ok_wrong < 6 { "PASS" } else { "FAIL" }
            );
            app.quit();
        });
    });
    app.run_with_args::<&str>(&[]);
}
