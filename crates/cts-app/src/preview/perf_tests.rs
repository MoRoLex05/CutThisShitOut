//! Measurements of the UI thread with a 500-clip project (plan task Q4), in a real window of the real app, without a
//! sound device. They need a display (a headless compositor is enough) and `ffmpeg`. Run each in a process of its
//! own, in release, with the GPU: `CTS_HW=1 cts_app-<hash> --ignored --exact --nocapture preview::perf_tests::<name>`.
//! The temporary folder should be on a disk.
//!
//! On the first run ever (and after a driver update) the GPU driver compiles GTK's shaders, which blocks the first
//! frames for most of a second. Run twice to measure without that; `CTS_OPEN_ONLY=1` only opens the project.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use cts_core::autosave::AutosaveTiming;
use cts_core::edit::{Command, Edge};
use cts_core::file::{ImportMode, ProjectFolder, fingerprint, save_bytes};
use cts_core::id::ClipId;
use cts_core::time::Time;
use cts_engine::export::Preset;
use gtk::glib;
use gtk::prelude::*;

use super::tests::{ffmpeg, in_the_app_with, sleep, wait};
use crate::app::{App, AppAction, ExportState, MediaStatus, Phase};
use crate::timeline::drag::FakeDrag;
use crate::timeline::hit::Hit;
use crate::timeline::sample::sample_project;
use crate::window::Ui;

const PAIRS: u64 = 250;

fn clip(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        "-f lavfi -i testsrc2=s=1920x1080:r=30:d=6,noise=alls=12:allf=t \
         -f lavfi -i aevalsrc=0.2*sin(2*PI*330*t)|0.2*sin(2*PI*440*t):s=48000:d=6 \
         -c:v libx264 -preset ultrafast -b:v 20M -g 30 -bf 0 -pix_fmt yuv420p -c:a aac",
        &path,
    );
    path
}

/// A project folder with 250 linked pairs of clips from three real files.
fn big_project(dir: &Path) -> PathBuf {
    let folder = ProjectFolder::create(dir, "five hundred").unwrap();
    let source = clip(dir, "source.mp4");
    let mut project = sample_project(PAIRS);
    for media in project.media.values_mut() {
        let path = folder.resolve(&media.path).unwrap();
        std::fs::copy(&source, &path).unwrap();
        media.fingerprint = fingerprint(&path).unwrap();
        media.probe = cts_media::probe(&path).unwrap().to_probe();
    }
    folder
        .write_project(&save_bytes(&project).unwrap())
        .unwrap();
    folder.path().to_owned()
}

/// Measures the main loop from outside: how long something of high priority has to wait for it. That is how long the
/// window doesn't react.
struct Pinger {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Vec<Duration>>,
}

impl Pinger {
    fn start() -> Pinger {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let context = glib::MainContext::default();
        let thread = std::thread::spawn(move || {
            let mut waits = Vec::new();
            while !stopped.load(Ordering::Relaxed) {
                let (answer, answered) = mpsc::channel();
                let asked = Instant::now();
                context.invoke_with_priority(glib::Priority::HIGH, move || {
                    let _ = answer.send(Instant::now());
                });
                let Ok(at) = answered.recv() else { break };
                waits.push(at - asked);
                std::thread::sleep(Duration::from_millis(1));
            }
            waits
        });
        Pinger { stop, thread }
    }

    /// Ends it, without blocking the main loop that still has to answer.
    async fn end(self) -> Vec<Duration> {
        self.stop.store(true, Ordering::Relaxed);
        while !self.thread.is_finished() {
            sleep(1).await;
        }
        self.thread.join().unwrap()
    }
}

/// Time spent on each window frame on the UI thread (layout, drawing, handing over to the GPU), and between frames.
#[derive(Default)]
struct Frames {
    begun: Cell<Option<Instant>>,
    work: RefCell<Vec<f64>>,
    gaps: RefCell<Vec<f64>>,
}

fn watch_frames(ui: &Ui) -> Rc<Frames> {
    let frames = Rc::new(Frames::default());
    let clock = ui.window.frame_clock().unwrap();
    let (begin, end) = (Rc::clone(&frames), Rc::clone(&frames));
    clock.connect_before_paint(move |_| {
        let now = Instant::now();
        if let Some(last) = begin.begun.replace(Some(now)) {
            begin
                .gaps
                .borrow_mut()
                .push((now - last).as_secs_f64() * 1e3);
        }
    });
    clock.connect_after_paint(move |_| {
        if let Some(begun) = end.begun.get() {
            let all = begun.elapsed();
            end.work.borrow_mut().push(all.as_secs_f64() * 1e3);
            if all > Duration::from_millis(50) {
                println!("  slow frame: {all:.0?}");
            }
        }
    });
    frames
}

fn numbers(values: &mut [f64]) -> String {
    if values.is_empty() {
        return "none".to_owned();
    }
    values.sort_by(f64::total_cmp);
    let at = |percent: usize| values[(values.len() - 1) * percent / 100];
    format!(
        "median {:.1}, 95 % {:.1}, 99 % {:.1}, max {:.1} ms",
        at(50),
        at(95),
        at(99),
        at(100)
    )
}

/// Runs `work` and prints how the UI thread did meanwhile. Returns the longest block.
async fn measured(what: &str, frames: &Frames, work: impl AsyncFnOnce()) -> Duration {
    frames.work.take();
    frames.gaps.take();
    frames.begun.take();
    let (started, pinger) = (Instant::now(), Pinger::start());
    work().await;
    let waits = pinger.end().await;
    let seconds = started.elapsed().as_secs_f64();
    let (mut work, mut gaps) = (frames.work.take(), frames.gaps.take());
    let count = work.len();
    let longest = waits.iter().max().copied().unwrap_or_default();
    let mut waits: Vec<f64> = waits.iter().map(|w| w.as_secs_f64() * 1e3).collect();
    println!(
        "{what} ({seconds:.1} s, {count} frames)\n  work per frame: {}\n  between frames: {}\n  main loop blocked: {}",
        numbers(&mut work),
        numbers(&mut gaps),
        numbers(&mut waits)
    );
    longest
}

/// Where the middle of a clip is on screen.
fn middle_of(app: &App, ui: &Ui, id: ClipId) -> (f64, f64) {
    let (start, duration) = app.with_state(|s| {
        let clip = &s.sequence().unwrap().clips[&id];
        (clip.start, clip.duration)
    });
    let view = ui.timeline.view();
    let x = (view.time_to_x(start) + view.time_to_x(start.checked_add(duration).unwrap())) / 2.0;
    let y = (0..ui.timeline.height()).map(f64::from).find(|&y| {
        let hit = ui.timeline.hit_at(x, y);
        matches!(hit, Hit::ClipBody { clip, .. } if clip == id)
    });
    (x, y.expect("the clip is on screen"))
}

/// Swings a clip across the timeline for `seconds`, then drops it back.
async fn drag(app: &App, ui: &Ui, id: ClipId, edge: Option<Edge>, seconds: f64) {
    let (mut x, y) = middle_of(app, ui, id);
    if edge == Some(Edge::Out) {
        let clip = app.with_state(|s| s.sequence().unwrap().clips[&id].clone());
        x = ui
            .timeline
            .view()
            .time_to_x(clip.start.checked_add(clip.duration).unwrap())
            - 1.0;
    }
    let drag = FakeDrag::begin(app, &ui.timeline, (x, y)).expect("something to drag");
    let started = Instant::now();
    while started.elapsed().as_secs_f64() < seconds {
        let swing = (started.elapsed().as_secs_f64() * 2.0).sin();
        drag.pointer(x + 200.0 * swing, y);
        sleep(4).await;
    }
    drag.end(true);
}

async fn open(app: &App, folder: &Path) {
    app.dispatch(AppAction::OpenProject(folder.to_owned()));
    wait("the project", || {
        app.with_state(|s| s.phase() == Phase::Open && s.clock().is_some())
    })
    .await;
}

fn exporting(app: &App) -> bool {
    app.with_state(|s| {
        s.exports
            .iter()
            .any(|e| matches!(e.state, ExportState::Waiting | ExportState::Running))
    })
}

#[test]
#[ignore = "measures speed; needs a display and ffmpeg, and CTS_BIG_FILE for the copy"]
fn ui_with_500_clips() {
    let adjust = |config: &mut crate::app::Config| config.autosave = AutosaveTiming::default();
    in_the_app_with(adjust, async |app, ui, dir, _| {
        ui.window.set_default_size(1280, 720);
        let folder = big_project(&dir);
        sleep(500).await;
        let frames = watch_frames(&ui);
        let mut longest = Vec::new();

        let block = measured("opening the project", &frames, async || {
            open(&app, &folder).await;
            sleep(1500).await;
        });
        longest.push(block.await);
        if std::env::var_os("CTS_OPEN_ONLY").is_some() {
            for _ in 0..2 {
                app.dispatch(AppAction::CloseProject);
                wait("the end of the project", || {
                    app.with_state(|s| s.phase() == Phase::NoProject)
                })
                .await;
                sleep(500).await;
                let again = measured("opening it again", &frames, async || {
                    open(&app, &folder).await;
                    sleep(1000).await;
                });
                again.await;
            }
            return;
        }
        let id = ClipId::from_u64(3);
        longest.push(measured("idle", &frames, async || sleep(5000).await).await);
        for (zoom, name) in [(60.0, "default zoom"), (1.5, "all clips visible")] {
            ui.timeline.set_zoom(zoom);
            sleep(300).await;
            let what = format!("moving a clip, {name}");
            let id = if zoom < 10.0 {
                ClipId::from_u64(251)
            } else {
                id
            };
            let work = async || drag(&app, &ui, id, None, 6.0).await;
            longest.push(measured(&what, &frames, work).await);
            app.dispatch(AppAction::Undo);
        }
        ui.timeline.set_zoom(60.0);
        sleep(300).await;
        let work = async || drag(&app, &ui, id, Some(Edge::Out), 6.0).await;
        longest.push(measured("trimming a clip, with preview", &frames, work).await);
        let work = async || {
            app.dispatch(AppAction::Seek(Time::ZERO));
            app.dispatch(AppAction::Play);
            sleep(8000).await;
            app.dispatch(AppAction::Pause);
        };
        longest.push(measured("playing", &frames, work).await);

        app.dispatch(AppAction::Export {
            preset: Preset::Mp4_1080p,
            fit_mb: None,
        });
        sleep(1500).await;
        assert!(exporting(&app));
        let work = async || drag(&app, &ui, id, None, 8.0).await;
        longest.push(measured("moving a clip during an export", &frames, work).await);
        let work = async || {
            app.dispatch(AppAction::Play);
            sleep(8000).await;
            app.dispatch(AppAction::Pause);
        };
        longest.push(measured("playing during an export", &frames, work).await);
        assert!(exporting(&app), "the export ended too early to measure");
        let job = app.with_state(|s| s.exports[0].id);
        app.dispatch(AppAction::CancelJob(job));
        wait("the end of the export", || !exporting(&app)).await;

        if let Some(big) = std::env::var_os("CTS_BIG_FILE") {
            app.dispatch(AppAction::SetImportMode(Some(ImportMode::Copy)));
            let (path, media) = (PathBuf::from(big), app.with_state(media_count));
            let started = Instant::now();
            let work = async || {
                app.dispatch(AppAction::Import {
                    paths: vec![path],
                    place_at: None,
                });
                while started.elapsed() < Duration::from_secs(120) {
                    drag(&app, &ui, id, None, 1.0).await;
                    let done = app.with_state(|s| {
                        let ready = |media| s.media_status(media) == Some(MediaStatus::Ready);
                        media_count(s) > media
                            && s.content().unwrap().media.keys().all(|&media| ready(media))
                    });
                    if done {
                        break;
                    }
                }
            };
            longest.push(
                measured(
                    "moving clips while importing and copying the big file",
                    &frames,
                    work,
                )
                .await,
            );
            println!(
                "  import and copy took {:.1} s",
                started.elapsed().as_secs_f64()
            );
        }
        let block = measured("closing the project", &frames, async || {
            app.dispatch(AppAction::CloseProject);
            wait("the end of the project", || {
                app.with_state(|s| s.phase() == Phase::NoProject)
            })
            .await;
        });
        longest.push(block.await);
        let worst = longest.into_iter().max().unwrap();
        println!("longest block of the main loop: {worst:.1?}");
        assert!(worst < Duration::from_millis(100));
    });
}

fn media_count(state: &crate::app::AppState) -> usize {
    state.content().map_or(0, |project| project.media.len())
}

fn memory_mib() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("RssAnon")).unwrap();
    let kib: f64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib / 1024.0
}

/// `CTS_ROUNDS`: how often the project is opened (12). `CTS_EDITS`: edits and seeks each time (60). `CTS_NO_PLAY`: without
/// playing.
#[test]
#[ignore = "measures memory; needs a display and ffmpeg"]
fn memory_over_many_edits() {
    in_the_app_with(
        |_| {},
        async |app, _, dir, _| {
            let folder = big_project(&dir);
            println!("start: {:.0} MiB", memory_mib());
            let setting = |name, default: u64| {
                std::env::var(name).map_or(default, |value| value.parse().unwrap())
            };
            for round in 1..=setting("CTS_ROUNDS", 12) {
                open(&app, &folder).await;
                sleep(200).await;
                for n in 0..setting("CTS_EDITS", 60) {
                    let clip = ClipId::from_u64(n * 8 % 500 + 1);
                    let Some(start) =
                        app.with_state(|s| s.sequence().unwrap().clips.get(&clip).map(|c| c.start))
                    else {
                        continue;
                    };
                    let start = start.checked_add(Time::from_seconds(1).unwrap()).unwrap();
                    app.dispatch(AppAction::Edit(Command::Move { clip, start }));
                    app.dispatch(AppAction::Seek(start));
                    sleep(25).await;
                    app.dispatch(AppAction::Undo);
                }
                if std::env::var_os("CTS_NO_PLAY").is_none() {
                    app.dispatch(AppAction::Play);
                    sleep(1000).await;
                    app.dispatch(AppAction::Pause);
                }
                let open_now = memory_mib();
                app.dispatch(AppAction::CloseProject);
                wait("the end of the project", || {
                    app.with_state(|s| s.phase() == Phase::NoProject)
                })
                .await;
                sleep(300).await;
                println!(
                    "round {round}: {open_now:.0} MiB open, {:.0} MiB closed",
                    memory_mib()
                );
            }
        },
    );
}
