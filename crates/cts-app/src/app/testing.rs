//! Apps for tests: no sound device, no window, no main loop.

use std::cell::RefCell;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use cts_core::autosave::AutosaveTiming;
use cts_core::file::{ProjectFolder, save_bytes};
use cts_core::model::Project;
use cts_engine::playback::{EngineEvents, EngineOptions};

use super::state::{ClockFactory, silent_clock};
use super::{App, AppAction, AppEvent, AppState, Config, Input, Phase};

/// A folder that is deleted at the end of the test.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new() -> TestDir {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("cts-app-test-{}-{number}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir(&dir).unwrap();
        TestDir(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn config(dir: &Path, clock: ClockFactory) -> Config {
    let ms = Duration::from_millis;
    Config {
        projects_dir: dir.join("projects"),
        out_dir: dir.join("out"),
        cards_dir: dir.join("cards"),
        clock,
        engine: EngineOptions { hardware: false },
        autosave: AutosaveTiming {
            debounce: ms(20),
            max_delay: ms(100),
            view_debounce: ms(20),
            retry_first: ms(20),
            retry_max: ms(50),
            check_every: ms(20),
            ..AutosaveTiming::default()
        },
    }
}

/// An app whose background events are delivered by [`wait_for`](Self::wait_for).
pub struct TestApp {
    pub app: App,
    engine: RefCell<Option<(u64, EngineEvents)>>,
}

impl Deref for TestApp {
    type Target = App;
    fn deref(&self) -> &App {
        &self.app
    }
}

impl Drop for TestApp {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

impl TestApp {
    pub fn new(dir: &Path) -> TestApp {
        TestApp::with_clock(dir, silent_clock())
    }

    pub fn with_clock(dir: &Path, clock: ClockFactory) -> TestApp {
        TestApp {
            app: App::new(config(dir, clock)).unwrap(),
            engine: RefCell::default(),
        }
    }

    /// Handles one waiting event. `false` if there is none.
    pub fn deliver_one(&self) -> bool {
        if let Some(new) = self.0.state.borrow_mut().take_engine_events() {
            self.engine.replace(Some(new));
        }
        let input = {
            let inbox = self.0.inbox.borrow();
            let inbox = inbox.as_ref().expect("not started");
            let event = inbox.events.try_recv().ok().map(Input::Event);
            event.or_else(|| inbox.jobs.try_recv().ok().map(Input::Job))
        };
        if input.is_none() {
            let inbox = self.0.inbox.borrow();
            let event = inbox.as_ref().expect("not started").pictures.try_recv();
            drop(inbox);
            if let Ok(event) = event {
                self.picture_arrived(&event);
                return true;
            }
        }
        let input = input.or_else(|| {
            let engine = self.engine.borrow();
            let (no, events) = engine.as_ref()?;
            let event = events.try_recv()?;
            Some(Input::Event(AppEvent::Engine { no: *no, event }))
        });
        match input {
            Some(input) => {
                self.receive(input);
                true
            }
            None => false,
        }
    }

    /// Delivers events until `done` is true. Panics after 60 s.
    pub fn wait_for(&self, what: &str, done: impl Fn(&AppState) -> bool) {
        let start = Instant::now();
        while !self.with_state(&done) {
            if !self.deliver_one() {
                std::thread::sleep(Duration::from_millis(1));
            }
            if start.elapsed() > Duration::from_secs(60) {
                let notices = self.with_state(|s| s.notices.clone());
                panic!("waited too long for: {what}; notices: {notices:?}");
            }
        }
    }

    /// Delivers whatever arrives during this time.
    pub fn deliver_for(&self, time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            if !self.deliver_one() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    pub fn open(&self, folder: &Path) {
        self.dispatch(AppAction::OpenProject(folder.to_owned()));
        self.wait_for("open", |s| s.phase() == Phase::Open);
    }

    pub fn close(&self) {
        self.dispatch(AppAction::CloseProject);
        self.wait_for("close", |s| s.phase() == Phase::NoProject);
    }
}

/// An app with `project` open. Keep the folder until the end of the test.
pub fn app_with(project: &Project) -> (TestDir, TestApp) {
    let dir = TestDir::new();
    let folder = ProjectFolder::create(dir.path(), "test").unwrap();
    folder.write_project(&save_bytes(project).unwrap()).unwrap();
    let path = folder.path().to_owned();
    drop(folder);
    let app = TestApp::new(dir.path());
    app.open(&path);
    (dir, app)
}

/// An app that only writes down the actions. Read them with [`recorded`].
pub fn recorder() -> (TestDir, TestApp) {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    app.0.recorded.replace(Some(Vec::new()));
    (dir, app)
}

/// Takes what was dispatched to a [`recorder`] so far.
pub fn recorded(app: &App) -> Vec<AppAction> {
    app.0
        .recorded
        .borrow_mut()
        .as_mut()
        .map(std::mem::take)
        .unwrap_or_default()
}

/// Writes a sound file: mono, 48 kHz. Different seeds give different files.
pub fn write_wav(path: &Path, seconds: u32, seed: u8) {
    let samples = seconds * 48_000;
    let data = samples * 2;
    let mut bytes = Vec::with_capacity(44 + data as usize);
    bytes.extend(b"RIFF");
    bytes.extend((36 + data).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(48_000u32.to_le_bytes());
    bytes.extend(96_000u32.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data.to_le_bytes());
    for i in 0..samples {
        let value = (i % 100) as i16 * 50 + i16::from(seed);
        bytes.extend(value.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}
