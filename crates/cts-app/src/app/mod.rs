//! The app's state and the one way to change it.
//!
//! ```text
//! widget ──App::dispatch(AppAction)──► AppState ──UiUpdate──► App::subscribe callbacks ──► widgets read AppState
//!                                         ▲
//!        jobs, saver, engine, workers ────┘ (AppEvent, on the main loop)
//! ```
//!
//! # For widgets
//!
//! A feature module has one function `install(app: &App, ui: &Ui)`, called once from `main.rs`. It puts its
//! widgets into a slot of [`Ui`](crate::window::Ui), connects them, and subscribes:
//!
//! ```ignore
//! pub fn install(app: &App, ui: &Ui) {
//!     let button = gtk::Button::with_label("Undo");
//!     ui.toolbar.append(&button);
//!     let on_click = app.clone();
//!     button.connect_clicked(move |_| on_click.dispatch(AppAction::Undo));
//!     app.subscribe(&[UiUpdate::Project, UiUpdate::Phase], move |app| {
//!         button.set_sensitive(app.with_state(|s| s.can_undo()));
//!     });
//! }
//! ```
//!
//! - [`App::dispatch`] never fails and never waits. It may be called from anywhere, also from inside a
//!   subscriber or [`App::with_state`]: such nested actions are queued and run right afterwards. So read the
//!   result in a subscriber, not in the line after `dispatch`.
//! - [`App::with_state`] reads. Return what you need and use it outside the closure.
//! - [`App::subscribe`] runs its callback once at once, then after every action or event that changed one of the
//!   given things (once, even if several changed). Don't dispatch unconditionally in it: that loops.
//! - Refused edits, failed saves, missing sound and so on become [`Notice`]s, which `bars::notices` shows. Your own
//!   messages: [`AppAction::ShowNotice`]. Questions with special buttons are an
//!   [`InlineBar`](crate::widgets::inline_bar::InlineBar) of your own, appended to `ui.timeline_bars` or
//!   `ui.media_bars` and shown or hidden from a subscriber.
//! - Keep file and device access off the main thread (`gio::spawn_blocking`).
//!
//! # What to use for what
//!
//! | Task | Actions | State | Updates |
//! |---|---|---|---|
//! | lifecycle | `NewProject`, `OpenProject`, `CloseProject`, `CloseAnyway`, `StayOpen`, `ReloadFromDisk`, `KeepMine`, `CheckFfmpeg` | `phase()`, `project.folder.path()`, `external_change`, `close_error`, `ffmpeg_available` | `Phase`, `ExternalChange`, `Tools` |
//! | import | `Import`, `ChooseImportMode`, `CancelJob` | `imports`, `pending_imports()`, `media_status(id)` | `Imports`, `MediaStatus` |
//! | transport | `Play`, `Pause`, `Step`, `Seek` | `playing`, `position()`, `end()`, `missing_media()` | `Playback`, `Playhead`, `Project` |
//! | pictures | `WantPictures`, `WantCards`; results: [`App::subscribe_pictures`] | | |
//! | frames | `Scrub`, `SetPreviewSize` | `clock()`, `position()`; frames: [`App::set_frame_sink`] | `Engine`, `Playhead`, `Playback` |
//! | editing | `Edit(Command)`, `Undo`, `Redo`, `Select`, `SetSnapping`, `Pause` | `selection`, `position()`, `can_undo()`, `undo_label()`, `snapping` | `Project`, `Selection`, `Settings` |
//! | right panel | `Edit(SetSequenceSettings)`, `SetImportMode`, `Export`, `CancelJob`, `ClearFinishedExports` | `content()`, `sequence()`, `exports`, `fit_mb()`, `import_mode()`, `missing_media()`, `ffmpeg_available` | `Project`, `Selection`, `Exports`, `Settings`, `Tools`, `MediaStatus` |
//! | dragging | `Edit(Move/Trim/AddToTimeline)`, `Import { place_at }`, `DragPreview` | `content_arc()`, `snapping`, `position()` | `Project` |
//!
//! Who does what already: `timeline::bind` keeps the timeline widget's project, selection, playhead (while it
//! stands), missing media, zoom and scroll up to date. `window` switches between start view and editor and sets
//! the title and the browser's "Project media" place.
//!
//! # Rules worth knowing
//!
//! - During playback `playhead` is out of date and no `Playhead` update is sent per frame: read `position()`
//!   on the frame clock. After `Pause` or `Step` the exact position follows with a `Playhead` update.
//! - The engine may be replaced (sound device lost): on `UiUpdate::Engine` get `clock()` anew and drop waiting
//!   frames. The frame sink stays. The engine already leaves out outdated frames.
//! - `DragPreview(Some(..))` shows a scratch project while dragging. End every drag with
//!   `DragPreview(None)`, also a cancelled one; after `Edit` if it was a success.
//! - A media file that is still being copied is played from where it came from. `Missing` and `Changed` media can't
//!   be played or exported.
//! - `Import` with `place_at` puts files on the timeline from that time on. There is no track to choose: a
//!   project has none before its first clip, and `AddToTimeline` uses the first ones.
//!
//! # Where the code is
//!
//! | File | What |
//! |---|---|
//! | `dispatch.rs` | [`dispatch`]: which action goes where; editing, undo and selection |
//! | `events.rs` | [`AppEvent`], [`handle_event`] and [`handle_job_event`]: which event goes where |
//! | `lifecycle.rs` | new, open, close, quit, the saver, reload and "keep mine" |
//! | `playback.rs` | play, seek, drag preview, the clock and what the engine reports |
//! | `exports.rs` | export jobs |
//! | `pictures.rs` | thumbnails and waveforms: the wish list, pausing, closing |
//! | `imports.rs`, `media_status.rs` | reading new files; where each media file is, copying and linking |
//!
//! A flow is mostly in one file: what starts it and what comes back from the background. A few short starters are
//! still in the `match` in `dispatch.rs`.
//!
//! # Tests
//!
//! `testing::recorder()` is an [`App`] that only writes down what is dispatched.
//! `testing::app_with(project)` opens a real project in a temporary folder, without sound. Neither needs GTK
//! to be initialised.

mod action;
mod dispatch;
mod events;
mod exports;
#[cfg(test)]
mod flow_tests;
mod imports;
mod lifecycle;
mod media_status;
mod pictures;
mod playback;
mod state;
#[cfg(test)]
pub mod testing;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use cts_core::time::Time;
use cts_engine::jobs::JobEvent;
use cts_engine::pictures::PicturesEvent;
use cts_engine::playback::{EngineEvent, EngineEvents};
use cts_engine::render::Frame;
use gtk::glib;

pub use action::{AppAction, DragPreview, Notice, NoticeArea, NoticeLevel, UiUpdate};
pub use dispatch::dispatch;
pub use events::{AppEvent, handle_event, handle_job_event};
pub use media_status::{MediaStatus, PendingImports};
pub use pictures::TimelineWant;
pub use state::{AppState, Config, ExportEntry, ExportState, INFO_TIME, Inbox, Phase};

/// Something that changes the state.
enum Input {
    Action(AppAction),
    Event(AppEvent),
    Job(JobEvent),
}

type FrameSink = Rc<dyn Fn(u64, Time, Frame)>;
type PictureSink = Rc<dyn Fn(&PicturesEvent)>;

#[derive(Clone)]
struct Subscriber {
    updates: Rc<[UiUpdate]>,
    callback: Rc<dyn Fn(&App)>,
}

struct Inner {
    state: RefCell<AppState>,
    /// Waiting for their turn. Filled by nested calls.
    queue: RefCell<VecDeque<Input>>,
    /// An input is being handled or its subscribers are being called.
    busy: Cell<bool>,
    /// `with_state` calls that are running.
    readers: Cell<usize>,
    subscribers: RefCell<Vec<Subscriber>>,
    frame_sink: RefCell<Option<FrameSink>>,
    picture_sinks: RefCell<Vec<PictureSink>>,
    /// The event sources, until [`App::start`].
    inbox: RefCell<Option<Inbox>>,
    #[cfg(test)]
    recorded: RefCell<Option<Vec<AppAction>>>,
}

/// The handle that every widget gets. Cheap to clone; all clones are the same app. See the
/// [module documentation](self).
#[derive(Clone)]
pub struct App(Rc<Inner>);

impl App {
    pub fn new(config: Config) -> std::io::Result<App> {
        let (state, inbox) = AppState::new(config)?;
        Ok(App(Rc::new(Inner {
            state: RefCell::new(state),
            queue: RefCell::default(),
            busy: Cell::new(false),
            readers: Cell::new(0),
            subscribers: RefCell::default(),
            frame_sink: RefCell::default(),
            picture_sinks: RefCell::default(),
            inbox: RefCell::new(Some(inbox)),
            #[cfg(test)]
            recorded: RefCell::default(),
        })))
    }

    /// Starts listening to the background threads, on the main loop. Call it once, on the main thread.
    pub fn start(&self) {
        let Some(Inbox {
            events,
            jobs,
            pictures,
        }) = self.0.inbox.take()
        else {
            return;
        };
        let app = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                app.receive(Input::Event(event));
            }
        });
        let app = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = jobs.recv().await {
                app.receive(Input::Job(event));
            }
        });
        let app = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = pictures.recv().await {
                app.picture_arrived(&event);
            }
        });
    }

    /// Asks for something to be done. See the [module documentation](self).
    pub fn dispatch(&self, action: AppAction) {
        #[cfg(test)]
        if let Some(recorded) = &mut *self.0.recorded.borrow_mut() {
            recorded.push(action);
            return;
        }
        self.receive(Input::Action(action));
    }

    /// Reads the state.
    pub fn with_state<R>(&self, read: impl FnOnce(&AppState) -> R) -> R {
        self.0.readers.set(self.0.readers.get() + 1);
        let result = read(&self.0.state.borrow());
        self.0.readers.set(self.0.readers.get() - 1);
        self.work(); // What `read` dispatched.
        result
    }

    /// Calls `callback` now, and whenever one of `updates` has happened. For widgets that live as long as the
    /// app: there is no way to unsubscribe.
    pub fn subscribe(&self, updates: &[UiUpdate], callback: impl Fn(&App) + 'static) {
        let subscriber = Subscriber {
            updates: updates.into(),
            callback: Rc::new(callback),
        };
        self.0.subscribers.borrow_mut().push(subscriber.clone());
        // Busy, so that what the callback dispatches can't call it again while it is running.
        let was_busy = self.0.busy.replace(true);
        (subscriber.callback)(self);
        self.0.busy.set(was_busy);
        self.work();
    }

    /// Where the engine's pictures go: generation, timeline time and picture. Called on the main loop as soon as a
    /// frame arrives, without going through the state. There is one sink; a new one replaces it.
    pub fn set_frame_sink(&self, sink: impl Fn(u64, Time, Frame) + 'static) {
        self.0.frame_sink.replace(Some(Rc::new(sink)));
    }

    /// Where finished pictures and waveforms go, like frames: straight to the widgets.
    pub fn subscribe_pictures(&self, sink: impl Fn(&PicturesEvent) + 'static) {
        self.0.picture_sinks.borrow_mut().push(Rc::new(sink));
    }

    fn picture_arrived(&self, event: &PicturesEvent) {
        if self.0.state.borrow_mut().picture_made(event) {
            let sinks = self.0.picture_sinks.borrow().clone();
            for sink in sinks {
                sink(event);
            }
        }
    }

    /// Ends all background work and waits for it. Call it after the main loop.
    pub fn shutdown(&self) {
        self.0.state.borrow_mut().shutdown();
    }

    fn receive(&self, input: Input) {
        self.0.queue.borrow_mut().push_back(input);
        self.work();
    }

    /// Handles what is waiting, unless that has to wait for a caller further up the stack.
    fn work(&self) {
        if self.0.busy.get() || self.0.readers.get() > 0 {
            return;
        }
        self.0.busy.set(true);
        loop {
            // Not in the `while` condition: the borrow would last through the body.
            let Some(input) = self.0.queue.borrow_mut().pop_front() else {
                break;
            };
            let (updates, engine) = {
                let state = &mut *self.0.state.borrow_mut();
                let updates = match input {
                    Input::Action(action) => dispatch(state, action),
                    Input::Event(event) => handle_event(state, event),
                    Input::Job(event) => handle_job_event(state, event),
                };
                state.update_picture_pause();
                // Without a running main loop (in tests) they stay where they are.
                let started = self.0.inbox.borrow().is_none();
                (updates, started.then(|| state.take_engine_events()))
            };
            if let Some((no, events)) = engine.flatten() {
                self.listen_to_engine(no, events);
            }
            self.notify(&updates);
        }
        self.0.busy.set(false);
    }

    fn notify(&self, updates: &[UiUpdate]) {
        if updates.is_empty() {
            return;
        }
        let subscribers = self.0.subscribers.borrow().clone();
        for subscriber in subscribers {
            if subscriber.updates.iter().any(|u| updates.contains(u)) {
                (subscriber.callback)(self);
            }
        }
    }

    /// Runs until the engine is replaced.
    fn listen_to_engine(&self, no: u64, events: EngineEvents) {
        let app = self.clone();
        glib::spawn_future_local(async move {
            while let Some(event) = events.recv().await {
                if app.with_state(AppState::engine_number) != no {
                    break;
                }
                match event {
                    EngineEvent::Frame {
                        generation,
                        time,
                        frame,
                    } => {
                        let sink = app.0.frame_sink.borrow().clone();
                        if let Some(sink) = sink {
                            sink(generation, time, frame);
                        }
                    }
                    event => app.receive(Input::Event(AppEvent::Engine { no, event })),
                }
            }
        });
    }
}
