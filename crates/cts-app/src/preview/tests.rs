//! The whole path from the engine to the pixels, in a real window of the real app, but without a sound device.
//!
//! These tests need a display (a headless compositor is enough) and the `ffmpeg` program. GTK only works on one
//! thread, so run each in a process of its own:
//! `cts_app-<hash> --ignored --exact --nocapture preview::tests::<name>`

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cts_core::model::Project;
use cts_core::time::{FrameRate, Time};
use cts_engine::audio::AudioEngine;
use cts_engine::audio::output::NullOutput;
use cts_engine::clock::MasterClock;
use cts_engine::render::Frame;
use cts_engine::timeline::Timeline;
use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk};

use super::paintable::FramePaintable;
use crate::app::testing::{TestDir, config};
use crate::app::{App, AppAction, Config, DragPreview, MediaStatus, Phase};
use crate::window::{self, Ui};

#[derive(Clone, Copy, Debug)]
struct Tick {
    /// The predicted moment on screen, and the clock then.
    at: Instant,
    clock: Time,
    /// What is on screen after the tick: the frame's time, and whether it is white.
    shown: Option<(Time, bool)>,
    /// GTK's number for this refresh.
    number: i64,
}

#[derive(Default)]
struct Log {
    ticks: Vec<Tick>,
    /// Every frame handed to GTK.
    shown: Vec<(Instant, Time)>,
    last: Option<(Time, bool)>,
}

thread_local! {
    static LOG: RefCell<Log> = RefCell::default();
}

pub(super) fn log_shown(time: Time, frame: &Frame) {
    let middle = frame.plane(0).len() / 2 + frame.planes()[0].stride / 2;
    let white = frame.plane(0)[middle] > 200;
    LOG.with_borrow_mut(|log| {
        log.shown.push((Instant::now(), time));
        log.last = Some((time, white));
        if let Some(tick) = log.ticks.last_mut() {
            tick.shown = Some((time, white));
        }
    });
}

pub(super) fn log_tick(at: Instant, clock: Time) {
    LOG.with_borrow_mut(|log| {
        let shown = log.last;
        log.ticks.push(Tick {
            at,
            clock,
            shown,
            number: 0,
        });
    });
}

fn take_log() -> Log {
    LOG.with_borrow_mut(|log| {
        let last = log.last;
        let taken = std::mem::take(log);
        log.last = last;
        taken
    })
}

fn last_shown() -> Option<Time> {
    LOG.with_borrow(|log| log.last.map(|(time, _)| time))
}

fn secs(seconds: i64) -> Time {
    Time::from_seconds(seconds).unwrap()
}

fn ms(time: Time) -> f64 {
    time.as_seconds_f64() * 1000.0
}

pub(super) async fn sleep(millis: u64) {
    glib::timeout_future(Duration::from_millis(millis)).await;
}

pub(super) async fn wait(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "waited for {what}"
        );
        sleep(2).await;
    }
}

pub(super) fn ffmpeg(args: &str, out: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args.split_whitespace())
        .arg(out)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args}");
}

/// When each beep starts to be heard.
pub(super) type Beeps = Arc<Mutex<Vec<Instant>>>;

/// Runs `script` in the real window, with the audio engine playing into nothing.
pub(super) fn in_the_app<F: Future<Output = ()> + 'static>(
    script: impl FnOnce(App, Ui, PathBuf, Beeps) -> F + 'static,
) {
    in_the_app_with(|_| {}, script);
}

/// Like [`in_the_app`], after `adjust` has changed the settings.
pub(super) fn in_the_app_with<F: Future<Output = ()> + 'static>(
    adjust: impl Fn(&mut Config) + 'static,
    script: impl FnOnce(App, Ui, PathBuf, Beeps) -> F + 'static,
) {
    let dir = Rc::new(TestDir::new());
    let gtk_app = gtk::Application::builder()
        .application_id("org.cutthisshitout.Test")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    gtk_app.connect_startup(|_| crate::load_style());
    let script = RefCell::new(Some(script));
    let running: Rc<RefCell<Option<App>>> = Rc::default();
    let finished = Rc::new(Cell::new(false));
    let (slot, done) = (Rc::clone(&running), Rc::clone(&finished));
    let folder = Rc::clone(&dir);
    gtk_app.connect_activate(move |gtk_app| {
        let Some(script) = script.take() else { return };
        let beeps = Beeps::default();
        let heard = Arc::clone(&beeps);
        let clock = move |on_event| {
            let empty = Timeline {
                project: Arc::new(Project::new("")),
                revision: 0,
                media_paths: Arc::default(),
                cache_dir: None,
            };
            let (heard, mut quiet) = (Arc::clone(&heard), 48_000);
            let output = NullOutput::new(512, Duration::from_millis(85)).with_tap(
                move |samples: &[f32], audible_at: Instant| {
                    for (i, frame) in (0u32..).zip(samples.chunks(2)) {
                        if frame[0].abs() < 0.01 {
                            quiet += 1;
                        } else if std::mem::take(&mut quiet) > 4800 {
                            let at = audible_at + Duration::from_secs(1) * i / 48_000;
                            heard.lock().unwrap().push(at);
                        }
                    }
                },
            );
            AudioEngine::new(Box::new(output), empty, on_event)
                .map(|engine| Box::new(engine) as Box<dyn MasterClock>)
                .map_err(|err| err.to_string())
        };
        let mut config = config(folder.path(), Arc::new(clock));
        config.engine.hardware = std::env::var_os("CTS_HW").is_some();
        adjust(&mut config);
        let app = App::new(config).unwrap();
        slot.replace(Some(app.clone()));
        let ui = window::build(gtk_app, folder.path().to_owned());
        window::install(&app, &ui);
        crate::install_features(&app, &ui);
        app.start();
        ui.window.present();
        let (gtk_app, done) = (gtk_app.clone(), Rc::clone(&done));
        let work = script(app, ui, folder.path().to_owned(), beeps);
        glib::spawn_future_local(async move {
            work.await;
            done.set(true);
            gtk_app.quit();
        });
    });
    gtk_app.run_with_args::<&str>(&[]);
    if let Some(app) = running.take() {
        app.shutdown();
    }
    // GTK keeps the closures that own the folder.
    let _ = std::fs::remove_dir_all(dir.path());
    assert!(finished.get(), "the script didn't finish");
}

/// A new project with these files one after the other, ready to play.
async fn open_with(app: &App, files: &[&Path]) {
    app.dispatch(AppAction::NewProject);
    wait("the project", || {
        app.with_state(|s| s.phase() == Phase::Open && s.clock().is_some())
    })
    .await;
    app.dispatch(AppAction::Import {
        paths: files.iter().map(|path| path.to_path_buf()).collect(),
        place_at: Some(Time::ZERO),
    });
    wait("the import", || {
        app.with_state(|s| s.imports.is_empty() && s.end() > Time::ZERO)
    })
    .await;
    sleep(500).await;
}

fn rate(app: &App) -> FrameRate {
    app.with_state(|s| s.sequence().unwrap().settings.frame_rate)
}

/// `a - b` in milliseconds.
fn difference(a: Instant, b: Instant) -> f64 {
    (a.saturating_duration_since(b).as_secs_f64() - b.saturating_duration_since(a).as_secs_f64())
        * 1000.0
}

/// Nanoseconds that this thread has spent on a processor.
fn thread_time() -> u64 {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
    stat.split_whitespace().next().unwrap().parse().unwrap()
}

fn spread(name: &str, mut values: Vec<f64>) {
    values.sort_by(f64::total_cmp);
    let at = |share: f64| values[((values.len() - 1) as f64 * share) as usize];
    println!(
        "{name}: min {:.2}, median {:.2}, p95 {:.2}, max {:.2} ({} values)",
        at(0.0),
        at(0.5),
        at(0.95),
        at(1.0),
        values.len()
    );
}

/// A white frame and a beep at every whole second.
fn flash_beep(dir: &Path, size: &str, rate: &str) -> PathBuf {
    let path = dir.join("flashbeep.mp4");
    let beep = r"if(lt(mod(t\,1)\,0.1)\,0.25*sin(2*PI*1000*t)\,0)";
    ffmpeg(
        &format!(
            r"-f lavfi -i testsrc2=s={size}:r={rate}:d=10,drawbox=c=black:t=fill,drawbox=c=white:t=fill:enable='lt(mod(t+0.0001\,1)\,1/{rate})'
              -f lavfi -i aevalsrc={beep}|{beep}:s=48000:d=10
              -c:v libx264 -preset veryfast -bf 2 -g 60 -pix_fmt yuv420p -colorspace bt709 -color_primaries bt709
              -color_trc bt709 -color_range tv -c:a aac"
        ),
        &path,
    );
    path
}

#[test]
#[ignore = "needs a display and ffmpeg"]
fn sound_and_picture_are_in_sync() {
    in_the_app(async |app, ui, dir, beeps| {
        let clip = flash_beep(&dir, "1920x1080", "30");
        open_with(&app, &[&clip]).await;
        let rate = rate(&app);
        // Full HD textures, also in a small window.
        app.dispatch(AppAction::SetPreviewSize(1920, 1080));
        sleep(500).await;
        take_log();

        // When the compositor says each refresh was on screen. Headless weston uses CLOCK_MONOTONIC_RAW, so the
        // difference to CLOCK_MONOTONIC in µs has to come from outside.
        let raw_offset = std::env::var("CTS_RAW_OFFSET_US").map_or(0, |v| v.parse().unwrap());
        let (epoch, epoch_us) = (Instant::now(), glib::monotonic_time());
        let presented: Rc<RefCell<HashMap<i64, Instant>>> = Rc::default();
        let paints: Rc<RefCell<Vec<f64>>> = Rc::default();
        let clock = ui.window.frame_clock().unwrap();
        let results = Rc::clone(&presented);
        let started = Rc::new(Cell::new(Instant::now()));
        let start = Rc::clone(&started);
        let before = clock.connect_before_paint(move |clock| {
            start.set(Instant::now());
            let number = clock.frame_counter() - 8;
            let time = clock.timings(number).map_or(0, |t| t.presentation_time());
            if time != 0 {
                let since = u64::try_from(time + raw_offset - epoch_us).unwrap_or(0);
                results
                    .borrow_mut()
                    .insert(number, epoch + Duration::from_micros(since));
            }
        });
        let results = Rc::clone(&paints);
        let after = clock.connect_after_paint(move |clock| {
            let took = started.get().elapsed().as_secs_f64() * 1000.0;
            results.borrow_mut().push(took);
            LOG.with_borrow_mut(|log| {
                if let Some(tick) = log.ticks.last_mut().filter(|tick| tick.number == 0) {
                    tick.number = clock.frame_counter();
                }
            });
        });
        let (cpu, wall) = (thread_time(), Instant::now());
        app.dispatch(AppAction::Play);
        wait("the end", || app.with_state(|s| !s.playing)).await;
        let (cpu, wall) = (thread_time() - cpu, wall.elapsed());
        sleep(300).await;
        clock.disconnect(before);
        clock.disconnect(after);
        let log = take_log();

        let renderer = ui.window.renderer().unwrap().type_().name();
        println!(
            "renderer {renderer}, {} ticks in {wall:.2?}",
            log.ticks.len()
        );
        println!("frames shown: {} of 300", log.shown.len());
        println!(
            "UI thread: {:.2} ms CPU per shown frame, {:.1} % of one core",
            cpu as f64 / 1e6 / log.shown.len() as f64,
            cpu as f64 / wall.as_nanos() as f64 * 100.0
        );
        spread("frame clock cycle (wall, ms)", paints.take());
        let presented = presented.take();
        let on_screen = |tick: &Tick| presented.get(&tick.number).copied();
        spread(
            "really on screen after the predicted time (ms)",
            log.ticks
                .iter()
                .filter_map(|tick| Some(difference(on_screen(tick)?, tick.at)))
                .collect(),
        );
        let intervals = log.ticks.windows(2);
        spread(
            "time between refreshes (ms)",
            intervals
                .map(|w| w[1].at.saturating_duration_since(w[0].at).as_secs_f64() * 1000.0)
                .collect(),
        );

        let last = Time::from_frame(299, rate).unwrap();
        let moving: Vec<&Tick> = log.ticks.iter().filter(|t| t.clock > Time::ZERO).collect();
        let wrong = moving
            .iter()
            .filter(|t| {
                let expected = Time::from_frame(t.clock.frame_floor(rate), rate).unwrap();
                t.shown.unwrap().0 != expected.min(last)
            })
            .count();
        println!(
            "ticks with another frame than the clock's: {wrong} of {}",
            moving.len()
        );
        spread(
            "clock minus shown frame's time (ms)",
            moving
                .iter()
                .filter(|t| t.clock < secs(10))
                .map(|t| ms(t.clock.checked_sub(t.shown.unwrap().0).unwrap()))
                .collect(),
        );

        let is_flash = |t: &Tick| t.shown.is_some_and(|(_, white)| white);
        let flashes: Vec<Tick> = log
            .ticks
            .windows(2)
            .filter(|w| is_flash(&w[1]) && !is_flash(&w[0]))
            .map(|w| w[1])
            .collect();
        let beeps = beeps.lock().unwrap().clone();
        println!("{} flashes, {} beeps", flashes.len(), beeps.len());
        let after_beep = |flash: Instant| {
            let offsets = beeps.iter().map(|beep| difference(flash, *beep));
            offsets.min_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap()
        };
        let planned: Vec<f64> = flashes.iter().map(|tick| after_beep(tick.at)).collect();
        println!("flash after beep, as predicted (ms): {planned:.1?}");
        let offsets: Vec<f64> = flashes
            .iter()
            .filter_map(on_screen)
            .map(after_beep)
            .collect();
        println!("flash after beep, as reported by the compositor (ms): {offsets:.1?}");
        assert!(offsets.len() >= 9);
        assert!(flashes.len() >= 9);
        assert!(offsets.iter().all(|offset| offset.abs() < 1000.0 / 30.0));
        assert!(wrong * 50 <= moving.len(), "{wrong}");
    });
}

fn picture(ui: &Ui) -> gtk::Picture {
    fn find(widget: gtk::Widget) -> Option<gtk::Picture> {
        if let Some(picture) = widget.downcast_ref::<gtk::Picture>() {
            return Some(picture.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Some(found) = find(widget) {
                return Some(found);
            }
        }
        None
    }
    find(ui.preview_slot.clone().upcast()).unwrap()
}

/// The shown texture, drawn by the window's renderer, as RGB bytes.
fn drawn(ui: &Ui) -> ((i32, i32), Vec<[u8; 3]>) {
    let paintable = picture(ui).paintable().unwrap();
    let texture = paintable
        .downcast::<FramePaintable>()
        .unwrap()
        .texture()
        .unwrap();
    let size = (texture.width(), texture.height());
    let area = graphene::Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
    let node = gsk::TextureNode::new(&texture, &area);
    let drawn = ui.window.renderer().unwrap().render_texture(&node, None);
    let mut download = gdk::TextureDownloader::new(&drawn);
    download.set_format(gdk::MemoryFormat::R8g8b8);
    download.set_color_state(&gdk::ColorState::srgb());
    let (bytes, stride) = download.download_bytes();
    let row = size.0 as usize * 3;
    let rows = bytes.chunks(stride).take(size.1 as usize);
    let pixels = rows.flat_map(|line| line[..row].as_chunks::<3>().0.to_vec());
    (size, pixels.collect())
}

#[test]
#[ignore = "needs a display and ffmpeg"]
fn colours_match_ffmpeg() {
    in_the_app(async |app, ui, dir, _| {
        let bars = "-f lavfi -i smptehdbars=s=1280x720:r=30:d=1";
        let tags = |primaries: &str, matrix: &str, range: &str| {
            format!(
                "-vf scale=out_color_matrix={matrix}:out_range={range},format=yuv420p,setparams=color_primaries={primaries} \
                 -c:v libx264 -qp 1 -colorspace {matrix} -color_primaries {primaries} \
                 -color_trc bt709 -color_range {range}"
            )
        };
        let cases = [
            ("bt709.mp4", tags("bt709", "bt709", "tv")),
            ("bt709-full.mp4", tags("bt709", "bt709", "pc")),
            ("bt601-matrix.mp4", tags("bt709", "smpte170m", "tv")),
            ("bt601.mp4", tags("smpte170m", "smpte170m", "tv")),
            ("pixels.gif", String::new()),
        ];
        for (name, args) in cases {
            let clip = dir.join(name);
            ffmpeg(&format!("{bars} {args}"), &clip);
            let raw = dir.join("reference.rgb");
            // The matrix and range come from the file's tags.
            ffmpeg(
                &format!(
                    "-i {} -frames:v 1 -vf scale=flags=accurate_rnd+full_chroma_int+full_chroma_inp:out_range=pc \
                     -pix_fmt rgb24 -f rawvideo",
                    clip.display()
                ),
                &raw,
            );
            let reference = std::fs::read(&raw).unwrap();
            let reference = reference.as_chunks::<3>().0;

            open_with(&app, &[&clip]).await;
            app.dispatch(AppAction::SetPreviewSize(1280, 720));
            sleep(700).await;
            let (size, pixels) = drawn(&ui);
            assert_eq!(size, (1280, 720));
            assert_eq!(pixels.len(), reference.len());
            let mut differences: Vec<u8> = pixels
                .iter()
                .zip(reference)
                .map(|(a, b)| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap())
                .collect();
            differences.sort_unstable();
            let at = |share: f64| differences[((differences.len() - 1) as f64 * share) as usize];
            println!(
                "{name}: difference per pixel: median {}, p95 {}, p99 {}, max {}",
                at(0.5),
                at(0.95),
                at(0.99),
                at(1.0)
            );
            for (what, x) in [
                ("yellow", 320),
                ("green", 640),
                ("red", 900),
                ("blue", 1010),
            ] {
                let i = 200 * 1280 + x;
                println!("  {what}: drawn {:?}, ffmpeg {:?}", pixels[i], reference[i]);
            }
            // GTK also converts the primaries, which ffmpeg doesn't.
            if name != "bt601.mp4" {
                assert!(at(0.95) <= 3, "{name}");
            }
        }
    });
}

#[test]
#[ignore = "needs a display and ffmpeg"]
fn seeking_dragging_and_resting() {
    in_the_app(async |app, ui, dir, _| {
        let clip = flash_beep(&dir, "1920x1080", "30");
        open_with(&app, &[&clip]).await;
        let min = |side| ui.window.measure(side, -1).0;
        let (width, height) = (gtk::Orientation::Horizontal, gtk::Orientation::Vertical);
        println!("smallest window: {} x {}", min(width), min(height));
        let rate = rate(&app);
        let frame = |number| Time::from_frame(number, rate).unwrap();
        let shows = |number| last_shown() == Some(frame(number));

        // Frames have as many pixels as they cover on the screen, also after a resize.
        for window_width in [1280, 1100] {
            ui.window.set_default_size(window_width, 720);
            sleep(800).await;
            let picture = picture(&ui);
            let scale = ui.window.surface().unwrap().scale();
            let area = (picture.width(), picture.height());
            let fitted = f64::from(area.0).min(f64::from(area.1) * 16.0 / 9.0) * scale;
            let ((width, _), _) = drawn(&ui);
            println!("window {window_width}: area {area:?} x {scale}, frame {width} wide");
            assert!((f64::from(width) - fitted).abs() <= 3.0);
        }

        // Each key press is one frame.
        app.dispatch(AppAction::Seek(frame(40)));
        wait("the seek", || shows(40)).await;
        for number in 41..61 {
            app.dispatch(AppAction::Step(1));
            wait("the step", || shows(number)).await;
            assert_eq!(app.with_state(|s| s.playhead), frame(number));
        }
        app.dispatch(AppAction::Step(-1));
        wait("the step back", || shows(59)).await;

        // A drag of the ruler: 100 positions, 60 a second.
        take_log();
        for number in 0..100 {
            app.dispatch(AppAction::Scrub(frame(100 + number)));
            sleep(16).await;
        }
        let released = Instant::now();
        wait("the last scrub", || shows(199)).await;
        let late = released.elapsed();
        println!(
            "scrub: {} of 100 shown, the last after {late:.1?}",
            take_log().shown.len()
        );
        assert!(late < Duration::from_millis(500));

        // Trimming shows the frame at the edge, and then the playhead's again.
        let project = app.with_state(|s| s.content_arc()).unwrap();
        app.dispatch(AppAction::DragPreview(Some(DragPreview {
            project,
            at: frame(33),
        })));
        wait("the edge", || shows(33)).await;
        assert_eq!(ui.timeline.playhead(), frame(199));
        app.dispatch(AppAction::DragPreview(None));
        wait("the playhead's frame", || shows(199)).await;

        // The timeline turns its pages, but not after the user has scrolled away.
        app.dispatch(AppAction::Seek(Time::ZERO));
        ui.timeline.set_scroll(Time::ZERO);
        let lanes = f64::from(ui.timeline.width()) - crate::timeline::hit::HEADER_W;
        ui.timeline.set_zoom(lanes / 2.0); // 2 s per page.
        app.dispatch(AppAction::Play);
        wait("the second page", || {
            app.with_state(|s| s.position()) > Time::from_ticks(secs(5).ticks() / 2)
        })
        .await;
        println!(
            "page after 2.5 s starts at {:.2} s",
            ui.timeline.scroll().as_seconds_f64()
        );
        assert!(ui.timeline.scroll() > secs(1));
        ui.timeline.set_scroll(secs(7));
        sleep(500).await;
        assert_eq!(ui.timeline.scroll(), secs(7));
        assert!(app.with_state(|s| s.playing));

        // After a pause the picture, the playhead and the clock agree, and nothing runs any more.
        app.dispatch(AppAction::Pause);
        sleep(700).await;
        let playhead = app.with_state(|s| s.playhead);
        assert_eq!(last_shown(), Some(frame(playhead.frame_floor(rate))));
        assert_eq!(ui.timeline.playhead(), playhead);
        let clock = ui.window.frame_clock().unwrap();
        let (count, cpu) = (clock.frame_counter(), thread_time());
        sleep(2000).await;
        let cpu = (thread_time() - cpu) as f64 / 1e6;
        println!(
            "2 s at rest: {} refreshes, {cpu:.1} ms CPU on the UI thread",
            clock.frame_counter() - count
        );
        assert!(clock.frame_counter() - count <= 2);

        app.dispatch(AppAction::Play);
        sleep(300).await;
        assert!(ui.timeline.scroll() < secs(7), "following again");
        app.dispatch(AppAction::Pause);
        sleep(300).await;

        // A lost file.
        let folder = app.with_state(|s| s.project.as_ref().unwrap().folder.path().to_owned());
        app.dispatch(AppAction::CloseProject);
        wait("the end of the project", || {
            app.with_state(|s| s.phase() == Phase::NoProject)
        })
        .await;
        for file in std::fs::read_dir(folder.join("media")).unwrap() {
            std::fs::remove_file(file.unwrap().path()).unwrap();
        }
        std::fs::remove_file(&clip).unwrap();
        app.dispatch(AppAction::OpenProject(folder));
        wait("the missing file", || {
            app.with_state(|s| !s.missing_media().is_empty())
        })
        .await;
        app.with_state(|s| {
            let missing = super::missing_at(s, s.playhead).unwrap();
            assert_eq!(missing, (MediaStatus::Missing, "flashbeep.mp4".to_owned()));
        });
        sleep(700).await;
        if let Some(path) = std::env::var_os("CTS_PNG") {
            crate::render_png(&ui.window, Path::new(&path)).unwrap();
        }
    });
}
