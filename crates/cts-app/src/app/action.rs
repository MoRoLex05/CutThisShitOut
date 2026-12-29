//! What the UI can ask for ([`AppAction`]), what it is told to redraw ([`UiUpdate`]), and notices.

use std::path::PathBuf;
use std::sync::Arc;

use cts_core::autosave::AutosaveAction;
use cts_core::edit::Command;
use cts_core::file::ImportMode;
use cts_core::id::{ClipId, MediaId};
use cts_core::model::Project;
use cts_core::time::Time;
use cts_engine::export::Preset;
use cts_engine::jobs::JobId;
use cts_engine::pictures::CardKey;

use super::pictures::TimelineWant;

/// Everything the UI can do. Send it with [`App::dispatch`](super::App::dispatch).
#[derive(Clone, Debug, PartialEq)]
// Built once per user action, so the size doesn't matter.
#[allow(clippy::large_enum_variant)]
pub enum AppAction {
    // Editing
    /// Runs one editing command as one undo step. A refusal becomes a notice.
    Edit(Command),
    Undo,
    Redo,
    /// Replaces the selection by exactly these clips. Unknown ids are ignored.
    Select(Vec<ClipId>),
    SetSnapping(bool),

    // Playback
    /// At the end of the timeline it starts again from the beginning.
    Play,
    Pause,
    /// Moves the playhead and keeps playing if it was playing.
    Seek(Time),
    /// Moves the playhead while it is dragged. Stops playback.
    Scrub(Time),
    /// Stops and moves by this many frames. The new position arrives with [`UiUpdate::Playhead`].
    Step(i32),
    /// Shows a frame of a changed project while an edge is dragged, without moving the playhead or changing
    /// anything. `None` goes back to the real project and playhead.
    DragPreview(Option<DragPreview>),
    /// The preview's size in device pixels.
    SetPreviewSize(u32, u32),
    /// Tries to open the sound device again after it failed.
    RetryAudio,

    // Pictures
    /// Replaces the pictures and waveforms the timeline wants, most important first.
    WantPictures(Vec<TimelineWant>),
    /// The same for the file browser's cards. They come after the timeline's.
    WantCards(Vec<CardKey>),

    // Importing
    /// Reads the files in the background, then adds them as one undo step. With `place_at` they are also put
    /// on the timeline from there, one after the other.
    Import {
        paths: Vec<PathBuf>,
        place_at: Option<Time>,
    },
    /// The answer to "copy or link?", for all files that wait for one. Files on another drive go on waiting
    /// if the answer is Link.
    ChooseImportMode {
        mode: ImportMode,
        remember: bool,
    },
    /// Changes or forgets (`None`) the remembered answer.
    SetImportMode(Option<ImportMode>),

    // Export
    /// Queues an export and remembers `fit_mb`.
    Export {
        preset: Preset,
        fit_mb: Option<u32>,
    },
    /// Cancels an export, a copy (it then waits for an answer again) or the reading of an import.
    CancelJob(JobId),
    /// Takes finished, failed and cancelled exports off the list.
    ClearFinishedExports,

    // Project
    /// Creates `Untitled <date time>` in the projects folder and opens it. Closes the open project first.
    NewProject,
    /// Opens a project folder. Closes the open project first.
    OpenProject(PathBuf),
    /// Saves and closes. Also the "try again" after [`AppState::close_error`](super::AppState::close_error).
    CloseProject,
    /// Closes although saving doesn't work or takes forever. Unsaved changes can be lost.
    CloseAnyway,
    /// Stay in the project after a failed close.
    StayOpen,
    /// Answers to `external_change`: take the version on disk (undoable) ...
    ReloadFromDisk,
    /// ... or overwrite it, after saving it to `backups/`.
    KeepMine,
    /// Zoom (pixels per second) or scroll changed. Only stored.
    SetView {
        zoom: f64,
        scroll: Time,
    },
    /// Closes the project, then the app. While an export is running or an outside change is undecided it only
    /// sets [`AppState::quit_blocked`](super::AppState::quit_blocked), and the user is asked.
    Quit,
    /// Cancels the running exports, then quits. An undecided outside change stays on disk, with our version
    /// in `backups/`.
    QuitAnyway,
    /// Don't quit after all.
    KeepWorking,

    // Other
    /// Looks for the `ffmpeg` program again.
    CheckFfmpeg,
    /// Shows a notice of the UI's own.
    ShowNotice {
        area: NoticeArea,
        level: NoticeLevel,
        text: String,
    },
    DismissNotice(NoticeId),
}

/// See [`AppAction::DragPreview`].
#[derive(Clone, Debug, PartialEq)]
pub struct DragPreview {
    /// The scratch copy that the drag's command was run on.
    pub project: Arc<Project>,
    /// The time whose frame to show, for example the last frame before a dragged Out edge.
    pub at: Time,
}

/// Which part of [`AppState`](super::AppState) has changed. Read the new values with
/// [`App::with_state`](super::App::with_state).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UiUpdate {
    /// `phase`, `close_error`: a project was opened or closed, or is about to be. Comes together with
    /// everything that depends on the project.
    Phase,
    /// The project's content, and with it `can_undo` and the undo labels.
    Project,
    /// `selection`
    Selection,
    /// `playhead`. Not sent for every frame during playback; read `position()` on the frame clock then.
    Playhead,
    /// `playing`
    Playback,
    /// The engine was started or replaced: get the new `clock()` and forget waiting frames.
    Engine,
    /// `media_status(..)`: badges and copy progress.
    MediaStatus,
    /// `imports`, `pending_imports()`
    Imports,
    /// `exports`, `quit_blocked`
    Exports,
    /// `notices`
    Notices,
    /// `external_change`
    ExternalChange,
    /// `ffmpeg_available`
    Tools,
    /// `snapping`, `import_mode()`, `fit_mb()`
    Settings,
    /// The project is closed: end the app.
    Quit,
}

/// Names one [`Notice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NoticeId(pub(super) u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLevel {
    /// Goes away by itself.
    Info,
    Warning,
    Error,
}

/// Where a notice appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeArea {
    /// Above the timeline.
    Timeline,
    /// At the top of the media panel.
    Media,
}

/// What a notice is about. A new notice with the same key replaces the old one, so repeated errors don't
/// stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeKey {
    Edit,
    Save(AutosaveAction),
    Outside,
    Audio,
    Media(MediaId),
    Transfer,
    Export,
    Project,
}

/// A message for the user. Shown by `bars::notices`; nobody else needs to draw them.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: NoticeId,
    pub(super) key: Option<NoticeKey>,
    pub area: NoticeArea,
    pub level: NoticeLevel,
    pub text: String,
    /// A button and what it does.
    pub action: Option<(&'static str, AppAction)>,
}
