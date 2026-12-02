//! Spike S3 (ADR 0003, spike 2): audio-master clock + frame presentation rule.
//!
//! Plays `media/flashbeep.mp4` (white flash frame + 1 kHz beep at every whole second) through
//! cpal, presents video to a *headless* 60 Hz "display" and measures, for every second, how far
//! apart the flash becomes visible and the beep becomes audible. See RESULTS.md.
//!
//! Usage:
//!   av-sync-spike play [options]          (see `parse_args` for the options)
//!   av-sync-spike scan-audio <file>       (beep/click analysis of a recording)

mod analysis;
mod analysis_util;
mod audio;
mod clock;
mod present;
mod time;
mod video;

use audio::{AudioShared, CbRecord, Seek};
use cpal::traits::StreamTrait;
use ffmpeg_next as ffmpeg;
use present::PlayState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::{TICKS_PER_SECOND, mono_ns};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PauseMode {
    /// Fade out and keep the stream running, outputting silence.
    Soft,
    /// `stream.pause()` immediately, freeze the clock, resume = seek to the frozen position.
    Stop,
    /// Fade out, then `stream.pause()` once the fade is audible; resume = play + fade in.
    Hybrid,
}

pub struct Args {
    file: String,
    scenario: String,
    seconds: f64,
    pause_mode: PauseMode,
    load: usize,
    prepare_ms: u64,
    decoder_drops: bool,
    volume: f32,
    host: String,
    device: Option<String>,
    csv: Option<String>,
    stream_anchor: bool,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Args {
    let mut a = Args {
        file: concat!(env!("CARGO_MANIFEST_DIR"), "/media/flashbeep.mp4").into(),
        scenario: "sync".into(),
        seconds: 62.0,
        pause_mode: PauseMode::Hybrid,
        load: 0,
        prepare_ms: 0,
        decoder_drops: true,
        volume: 0.1,
        host: "alsa".into(),
        device: None,
        csv: None,
        stream_anchor: false,
    };
    while let Some(k) = it.next() {
        let mut v = || it.next().expect("missing value");
        match k.as_str() {
            "--file" => a.file = v(),
            "--scenario" => a.scenario = v(),         // sync | pause-seek
            "--seconds" => a.seconds = v().parse().unwrap(),
            "--pause-mode" => {
                a.pause_mode = match v().as_str() {
                    "soft" => PauseMode::Soft,
                    "stop" => PauseMode::Stop,
                    _ => PauseMode::Hybrid,
                }
            }
            "--load" => a.load = v().parse().unwrap(),             // busy-loop threads
            "--prepare-ms" => a.prepare_ms = v().parse().unwrap(), // fake per-frame convert/upload cost
            "--no-decoder-drops" => a.decoder_drops = false,
            "--volume" => a.volume = v().parse().unwrap(),          // 0 = silent (timing unchanged)
            "--host" => a.host = v(),                               // alsa | pipewire | pulseaudio
            "--device" => a.device = Some(v()),                     // substring of the device name
            "--csv" => a.csv = Some(v()),                           // write <prefix>-ticks.csv, -cb.csv
            "--anchor" => a.stream_anchor = v() == "stream",        // now | stream (see audio.rs)
            other => panic!("unknown option {other}"),
        }
    }
    a
}

/// What the scenario does, and when.
#[derive(Clone, Copy, Debug)]
enum Trigger {
    /// When the presented clock reaches this media time (ticks).
    Media(i64),
    /// This many ms (wall time) after the previous action.
    After(u64),
}
#[derive(Clone, Copy, Debug)]
enum Action {
    Pause,
    Resume,
    Seek(i64),
    Quit,
}

fn secs(s: f64) -> i64 {
    // Scenario constants only: whole milliseconds, converted exactly.
    (s * 1000.0).round() as i64 * (TICKS_PER_SECOND / 1000)
}

fn scenario(name: &str, seconds: f64) -> Vec<(Trigger, Action)> {
    use Action::*;
    use Trigger::*;
    match name {
        "sync" => vec![(After((seconds * 1000.0) as u64), Quit)],
        // Pause mid-beep, seek onto a beep, seek into the middle of a beep, seek backwards,
        // pause in silence. Every segment then has beeps to measure the offset on.
        "pause-seek" => vec![
            (Media(secs(3.05)), Pause),
            (After(1500), Resume),
            (Media(secs(6.5)), Seek(secs(20.0))),
            (Media(secs(23.5)), Seek(secs(40.05))),
            (Media(secs(42.5)), Seek(secs(10.5))),
            (Media(secs(13.95)), Pause),
            (After(1000), Resume),
            (Media(secs(17.5)), Quit),
        ],
        other => panic!("unknown scenario {other}"),
    }
}

/// The "UI thread" side: owns the stream and sends commands.
struct Control {
    shared: Arc<AudioShared>,
    state: Arc<Mutex<PlayState>>,
    audio_seek: mpsc::Sender<Seek>,
    video_seek: mpsc::Sender<Seek>,
    stream: cpal::Stream,
    mode: PauseMode,
    generation: u32,
    /// Hybrid mode: the stream should be stopped once the fade-out is audible.
    stop_pending: bool,
    frozen_since: Option<u64>,
    events: Vec<(u64, String)>,
}

impl Control {
    fn clock_now(&self) -> i64 {
        let st = *self.state.lock().unwrap();
        let a = self.shared.clock.anchor();
        match st.hold {
            Some(h) => h,
            None if a.generation == st.want_gen && a.anchor_ns != 0 => a.ticks_at(mono_ns()),
            None => st.seek_target,
        }
    }

    fn seek(&mut self, target: i64) {
        self.generation += 1;
        let g = self.generation;
        // Order matters: presenter state first, then the callback, then the decoders.
        *self.state.lock().unwrap() = PlayState { want_gen: g, seek_target: target, hold: None };
        self.shared.want_gen.store(g, Ordering::Release);
        let s = Seek { generation: g, target_ticks: target };
        let _ = self.audio_seek.send(s);
        let _ = self.video_seek.send(s);
    }

    fn pause(&mut self) {
        match self.mode {
            PauseMode::Soft => self.shared.soft_paused.store(true, Ordering::Release),
            PauseMode::Hybrid => {
                self.shared.soft_paused.store(true, Ordering::Release);
                // The stream is stopped later, in `tick`, once the fade-out has been heard.
                self.stop_pending = true;
                self.frozen_since = None;
            }
            PauseMode::Stop => {
                let c = self.clock_now();
                self.state.lock().unwrap().hold = Some(c);
                self.stream.pause().expect("pause");
            }
        }
    }

    fn resume(&mut self) {
        match self.mode {
            PauseMode::Soft => self.shared.soft_paused.store(false, Ordering::Release),
            PauseMode::Hybrid => {
                if !std::mem::take(&mut self.stop_pending) {
                    self.stream.play().expect("play"); // stream was actually stopped
                }
                self.shared.soft_paused.store(false, Ordering::Release);
            }
            PauseMode::Stop => {
                let frozen = self.state.lock().unwrap().hold.expect("not paused");
                self.seek(frozen); // the device dropped or kept an unknown amount: restart cleanly
                self.stream.play().expect("play");
            }
        }
    }

    /// Hybrid pause: once the clock sits at `ceil_pos` (the last, faded-out sample has been
    /// heard and the device only has silence left) for 20 ms, stop the device.
    fn tick(&mut self) {
        if !self.stop_pending {
            return;
        }
        let a = self.shared.clock.anchor();
        let now = mono_ns();
        if a.ticks_at(now) < a.ceil_pos * time::TICKS_PER_SAMPLE {
            self.frozen_since = None;
            return;
        }
        let since = *self.frozen_since.get_or_insert(now);
        if now - since >= 20_000_000 {
            self.stream.pause().expect("pause");
            self.stop_pending = false;
            self.events.push((now, "stream stopped (hybrid pause)".into()));
        }
    }
}

fn main() {
    let mut argv = std::env::args().skip(1);
    let cmd = argv.next().unwrap_or_else(|| "play".into());
    ffmpeg::init().expect("ffmpeg init");
    match cmd.as_str() {
        "play" => play(parse_args(argv)),
        "scan-audio" => analysis::scan_audio(&argv.next().expect("file")),
        "devices" => list_devices(),
        other => panic!("unknown command {other}"),
    }
}

/// Lists output devices of every compiled-in cpal host (use a name substring with --device).
fn list_devices() {
    use cpal::traits::{DeviceTrait, HostTrait};
    for id in cpal::available_hosts() {
        println!("host {}", id.name());
        let Ok(host) = cpal::host_from_id(id) else { continue };
        let default = host.default_output_device().and_then(|d| d.description().ok()).map(|d| d.name().to_string());
        println!("  default: {default:?}");
        if let Ok(devs) = host.output_devices() {
            for d in devs {
                if let Ok(desc) = d.description() {
                    println!("  - {}", desc.name());
                }
            }
        }
    }
}

fn play(args: Args) {
    let _ = mono_ns(); // set the epoch
    let quit = Arc::new(AtomicBool::new(false));

    // Optional CPU load: busy-loop threads at normal priority.
    let load_threads: Vec<_> = (0..args.load)
        .map(|i| {
            let q = quit.clone();
            std::thread::Builder::new()
                .name(format!("load-{i}"))
                .spawn(move || {
                    let mut x: u64 = i as u64;
                    while !q.load(Ordering::Relaxed) {
                        for _ in 0..100_000 {
                            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                        }
                    }
                })
                .unwrap()
        })
        .collect();

    let shared = Arc::new(AudioShared::default());
    let state = Arc::new(Mutex::new(PlayState::default()));
    let view = Arc::new(video::ClockView::default());
    let (ring_tx, ring_rx) = rtrb::RingBuffer::<audio::AudioFrame>::new(audio::RING_FRAMES);
    let (log_tx, mut log_rx) = rtrb::RingBuffer::<CbRecord>::new(1 << 15);
    let (aseek_tx, aseek_rx) = mpsc::channel();
    let (vseek_tx, vseek_rx) = mpsc::channel();
    let (frame_tx, frame_rx) = mpsc::sync_channel(6); // ADR: decode 4-8 frames ahead
    let (ready_tx, ready_rx) = mpsc::channel();

    let adec = audio::spawn_decoder(args.file.clone(), ring_tx, aseek_rx, quit.clone(), ready_tx, shared.clone());
    let vdec = video::spawn_decoder(
        args.file.clone(),
        frame_tx,
        vseek_rx,
        view.clone(),
        quit.clone(),
        video::VideoOptions { prepare_ms: args.prepare_ms, decoder_drops: args.decoder_drops },
    );
    // Pre-roll: let the ring fill before starting the device, so playback starts without an underrun.
    let _ = ready_rx.recv_timeout(Duration::from_secs(5));

    let (stream, info) = audio::start_output(&args.host, args.device.as_deref(), args.volume, args.stream_anchor, ring_rx, log_tx, shared.clone())
        .unwrap_or_else(|e| panic!("audio output: {e}"));
    let presenter = present::spawn(frame_rx, shared.clone(), state.clone(), view.clone(), quit.clone());
    stream.play().expect("play");
    let t0 = mono_ns();
    eprintln!("playing on host={} device='{}' scenario={} pause-mode={:?} load={} prepare-ms={} anchor={}",
        info.host, info.device, args.scenario, args.pause_mode, args.load, args.prepare_ms,
        if args.stream_anchor { "stream" } else { "now" });

    let mut ctl = Control {
        shared: shared.clone(),
        state,
        audio_seek: aseek_tx,
        video_seek: vseek_tx,
        stream,
        mode: args.pause_mode,
        generation: 0,
        stop_pending: false,
        frozen_since: None,
        events: vec![(t0, "play".into())],
    };

    // Run the scenario. The callback log is drained continuously so it never fills up.
    let mut cb_log: Vec<CbRecord> = Vec::with_capacity(16_384);
    let mut last_action_ns = t0;
    for (trigger, action) in scenario(&args.scenario, args.seconds) {
        loop {
            while let Ok(r) = log_rx.pop() {
                cb_log.push(r);
            }
            ctl.tick();
            let fire = match trigger {
                Trigger::Media(t) => ctl.clock_now() >= t,
                Trigger::After(ms) => mono_ns() >= last_action_ns + ms * 1_000_000,
            };
            if fire {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let now = mono_ns();
        let clock = ctl.clock_now();
        ctl.events.push((now, format!("{action:?} at clock {:.3} s", clock as f64 / TICKS_PER_SECOND as f64)));
        last_action_ns = now;
        match action {
            Action::Pause => ctl.pause(),
            Action::Resume => ctl.resume(),
            Action::Seek(t) => ctl.seek(t),
            Action::Quit => break,
        }
    }

    quit.store(true, Ordering::Relaxed);
    drop(ctl.stream);
    while let Ok(r) = log_rx.pop() {
        cb_log.push(r);
    }
    let plog = presenter.join().unwrap();
    let vstats = vdec.join().unwrap();
    let astats = adec.join().unwrap();
    for t in load_threads {
        t.join().unwrap();
    }
    analysis::report(&analysis::Run {
        t0,
        events: &ctl.events,
        cb: &cb_log,
        presenter: &plog,
        video: &vstats,
        audio: &astats,
        underrun_frames: shared.underrun_frames.load(Ordering::Relaxed),
        cpal_errors: shared.cpal_errors.load(Ordering::Relaxed),
        csv: args.csv.as_deref(),
    });
}
