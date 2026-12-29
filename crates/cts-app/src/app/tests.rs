//! Scripted action sequences against real project folders, without any widget.

use std::cell::{Cell, RefCell};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cts_core::autosave::ExternalChange;
use cts_core::edit::Command;
use cts_core::file::{ImportMode, ProjectFolder};
use cts_core::id::MediaId;
use cts_core::model::Project;
use cts_core::time::Time;
use cts_engine::audio::output::NullOutput;
use cts_engine::audio::{AudioEngine, AudioError, AudioEvent};
use cts_engine::clock::MasterClock;
use cts_engine::export::Preset;
use cts_engine::playback::SystemClock;
use cts_engine::timeline::Timeline;

use super::events::FolderResult;
use super::testing::*;
use super::*;

const COPY: AppAction = AppAction::ChooseImportMode {
    mode: ImportMode::Copy,
    remember: false,
};
const LINK: AppAction = AppAction::ChooseImportMode {
    mode: ImportMode::Link,
    remember: false,
};

fn secs(seconds: i64) -> Time {
    Time::from_seconds(seconds).unwrap()
}

/// An app with a new, empty project, and a folder with sound files outside of it.
fn new_project() -> (TestDir, TestApp) {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    app.dispatch(AppAction::NewProject);
    app.wait_for("the new project", |s| s.phase() == Phase::Open);
    (dir, app)
}

fn folder_of(app: &App) -> PathBuf {
    app.with_state(|s| s.project.as_ref().unwrap().folder.path().to_owned())
}

fn clip_count(state: &AppState) -> usize {
    state.sequence().map_or(0, |s| s.clips.len())
}

/// Imports files and waits until they are in the project.
fn import(app: &TestApp, paths: &[&Path], place_at: Option<Time>) {
    app.dispatch(AppAction::Import {
        paths: paths.iter().map(|p| (*p).to_owned()).collect(),
        place_at,
    });
    app.wait_for("the import", |s| s.imports.is_empty());
}

fn only_media(app: &App) -> MediaId {
    app.with_state(|s| {
        let media = &s.content().unwrap().media;
        assert_eq!(media.len(), 1);
        *media.keys().next().unwrap()
    })
}

fn wait_ready(app: &TestApp, media: MediaId) {
    app.wait_for("the file to be ready", |s| {
        s.media_status(media) == Some(MediaStatus::Ready)
    });
}

fn played_file(app: &App, media: MediaId) -> Option<PathBuf> {
    app.with_state(|s| s.timeline().unwrap().media_paths.get(&media).cloned())
}

fn files_in(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).unwrap();
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn has_notice(state: &AppState, text: &str) -> bool {
    state.notices.iter().any(|n| n.text.contains(text))
}

// The handle ----------------------------------------------------------------------------------------------

#[test]
fn nested_dispatches_wait_for_their_turn() {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    let calls = Cell::new(0);
    app.subscribe(&[UiUpdate::Settings], move |app| {
        // Would panic if the callback were called again while it is running.
        let mut seen = seen.borrow_mut();
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            app.dispatch(AppAction::SetSnapping(true));
        }
        seen.push(app.with_state(|s| s.snapping));
    });
    app.dispatch(AppAction::SetSnapping(false));
    assert_eq!(*log.borrow(), [true, false, true]);

    // From inside `with_state` too.
    let inside = app.with_state(|s| {
        app.dispatch(AppAction::SetSnapping(false));
        s.snapping
    });
    assert!(inside);
    assert!(!app.with_state(|s| s.snapping));
}

#[test]
fn subscribers_are_called_once_per_action() {
    let (_dir, app) = new_project();
    let calls = Rc::new(Cell::new(0));
    let counter = calls.clone();
    app.subscribe(&[UiUpdate::Phase, UiUpdate::Project], move |_| {
        counter.set(counter.get() + 1);
    });
    app.dispatch(AppAction::SetSnapping(false));
    assert_eq!(calls.get(), 1);
    app.dispatch(AppAction::CloseProject);
    app.wait_for("close", |s| s.phase() == Phase::NoProject);
    assert_eq!(calls.get(), 3); // closing, closed
}

#[test]
fn recorder_only_records() {
    let (_dir, app) = recorder();
    app.dispatch(AppAction::Play);
    app.dispatch(AppAction::SetSnapping(false));
    assert!(app.with_state(|s| s.snapping));
    assert_eq!(
        recorded(&app),
        [AppAction::Play, AppAction::SetSnapping(false)]
    );
}

// Open, close, reopen -------------------------------------------------------------------------------------

#[test]
fn reopening_shows_the_same_project_and_view() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 3, 1);
    import(&app, &[&wav], Some(Time::ZERO));
    app.dispatch(COPY);
    wait_ready(&app, only_media(&app));
    app.dispatch(AppAction::Seek(secs(2)));
    app.dispatch(AppAction::SetView {
        zoom: 33.0,
        scroll: secs(1),
    });
    let before = app.with_state(|s| s.content().unwrap().clone());
    let path = folder_of(&app);
    app.close();
    app.with_state(|s| {
        assert!(s.content().is_none() && s.playhead == Time::ZERO && s.selection.is_empty());
    });

    app.open(&path);
    app.with_state(|s| {
        assert_eq!(*s.content().unwrap(), before);
        assert_eq!(s.playhead, secs(2));
        let session = s.session().unwrap();
        assert_eq!((session.zoom, session.scroll), (Some(33.0), secs(1)));
        assert!(!s.can_undo());
    });
    wait_ready(&app, *before.media.keys().next().unwrap());
}

#[test]
fn an_open_project_is_refused_until_it_is_closed() {
    let (dir, app) = new_project();
    let path = folder_of(&app);
    let other = TestApp::new(dir.path());
    other.dispatch(AppAction::OpenProject(path.clone()));
    other.wait_for("the refusal", |s| has_notice(s, "already open"));
    assert_eq!(other.with_state(|s| s.phase()), Phase::NoProject);

    app.close();
    other.open(&path);
    assert!(!other.with_state(|s| has_notice(s, "already open")));
}

#[test]
fn opening_another_project_and_quitting_close_the_first() {
    let (_dir, app) = new_project();
    let first = folder_of(&app);
    app.dispatch(AppAction::NewProject);
    app.wait_for("the second project", |s| {
        s.phase() == Phase::Open && s.project.as_ref().unwrap().folder.path() != first
    });
    assert!(ProjectFolder::open(&first).is_ok());
    let second = folder_of(&app);
    app.dispatch(AppAction::Quit);
    assert!(!app.with_state(|s| s.quit));
    app.wait_for("the end", |s| s.quit);
    assert!(ProjectFolder::open(&second).is_ok());
}

#[test]
fn a_moved_folder_can_be_closed_anyway() {
    let (dir, app) = new_project();
    let path = folder_of(&app);
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    std::fs::rename(&path, dir.path().join("moved")).unwrap();
    app.wait_for("the saver to notice", |s| s.external_change.is_some());

    app.dispatch(AppAction::Quit);
    assert!(app.with_state(|s| s.quit_blocked)); // Because of the missing file.
    app.dispatch(AppAction::QuitAnyway);
    app.wait_for("the failure", |s| s.close_error.is_some());
    assert_eq!(app.with_state(|s| s.phase()), Phase::Open);
    // Trying again still means quitting.
    app.dispatch(AppAction::CloseProject);
    app.wait_for("the second failure", |s| s.close_error.is_some());
    app.dispatch(AppAction::CloseAnyway);
    app.with_state(|s| assert!(s.quit && s.project.is_none()));
    assert!(!path.exists());
}

#[test]
fn staying_open_after_a_failed_close_keeps_the_project_usable() {
    let (dir, app) = new_project();
    let path = folder_of(&app);
    let moved = dir.path().join("moved");
    std::fs::rename(&path, &moved).unwrap();
    app.wait_for("the saver to notice", |s| s.external_change.is_some());
    app.dispatch(AppAction::Quit);
    assert!(app.with_state(|s| s.quit_blocked)); // Because of the missing file.
    app.dispatch(AppAction::QuitAnyway);
    app.wait_for("the failure", |s| s.close_error.is_some());
    app.dispatch(AppAction::StayOpen);
    std::fs::rename(&moved, &path).unwrap();
    app.dispatch(AppAction::KeepMine);
    app.wait_for("the answer", |s| s.external_change.is_none());
    app.close();
    assert!(!app.with_state(|s| s.quit));
}

#[test]
fn repeated_save_errors_are_one_notice() {
    let (dir, app) = new_project();
    let folder = folder_of(&app);
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    // A folder in the way of the temporary file makes every write fail.
    let blocker = folder.join("project.ctso.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    import(&app, &[&wav], None);
    app.wait_for("the error", |s| has_notice(s, "saving the project"));
    let id = app.with_state(|s| s.notices[0].id);
    app.deliver_for(Duration::from_millis(200));
    app.with_state(|s| {
        assert_eq!(s.notices.len(), 1);
        assert_eq!(s.notices[0].id, id);
    });
    std::fs::remove_dir(&blocker).unwrap();
    app.wait_for("the save", |s| s.notices.is_empty());
}

// Import --------------------------------------------------------------------------------------------------

#[test]
fn import_copy_undo_redo() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 2, 1);
    import(&app, &[&wav], Some(secs(1)));
    let media = only_media(&app);
    // Usable at once, from where it is.
    assert_eq!(
        app.with_state(|s| s.media_status(media)),
        Some(MediaStatus::Pending)
    );
    assert_eq!(played_file(&app, media), Some(wav.clone()));
    app.with_state(|s| {
        assert_eq!(clip_count(s), 1);
        assert_eq!(s.selection.len(), 1);
        assert_eq!(s.end(), secs(3));
        assert_eq!(s.undo_label(), Some("Import a.wav"));
    });
    app.wait_for("the link check", |s| {
        s.pending_imports().is_some_and(|p| p.can_link)
    });

    app.dispatch(COPY);
    assert!(app.with_state(|s| s.pending_imports().is_none()));
    wait_ready(&app, media);
    let copy = folder_of(&app).join("media/a.wav");
    assert_eq!(played_file(&app, media), Some(copy.clone()));
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&wav).unwrap());

    // One undo step for the file and its clip. The finished copy stays for the redo.
    app.dispatch(AppAction::Undo);
    app.with_state(|s| {
        assert!(s.content().unwrap().media.is_empty() && clip_count(s) == 0);
        assert!(s.selection.is_empty() && !s.can_undo());
    });
    std::fs::remove_file(&wav).unwrap();
    app.dispatch(AppAction::Redo);
    wait_ready(&app, media);
    assert_eq!(app.with_state(clip_count), 1);
}

#[test]
fn import_link_takes_no_space() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    import(&app, &[&wav], None);
    app.dispatch(LINK);
    wait_ready(&app, only_media(&app));
    let linked = std::fs::metadata(folder_of(&app).join("media/a.wav")).unwrap();
    assert_eq!(linked.ino(), std::fs::metadata(&wav).unwrap().ino());
}

#[test]
fn a_remembered_choice_is_used_without_asking() {
    let (dir, app) = new_project();
    let (a, b) = (dir.path().join("a.wav"), dir.path().join("b.wav"));
    write_wav(&a, 1, 1);
    write_wav(&b, 1, 2);
    import(&app, &[&a], None);
    app.dispatch(AppAction::ChooseImportMode {
        mode: ImportMode::Link,
        remember: true,
    });
    import(&app, &[&b], None);
    app.with_state(|s| {
        assert!(s.pending_imports().is_none());
        assert_eq!(s.import_mode(), Some(ImportMode::Link));
    });
    let path = folder_of(&app);
    app.close();
    assert_eq!(files_in(&path.join("media")), ["a.wav", "b.wav"]);
    app.open(&path);
    assert_eq!(app.with_state(|s| s.import_mode()), Some(ImportMode::Link));
    app.dispatch(AppAction::SetImportMode(None));
    assert_eq!(app.with_state(|s| s.import_mode()), None);
}

#[test]
fn an_unanswered_import_asks_again_after_reopening() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    import(&app, &[&wav], None);
    let path = folder_of(&app);
    app.close();
    app.open(&path);
    app.wait_for("the question", |s| {
        s.pending_imports()
            .is_some_and(|p| p.can_link && p.files.len() == 1)
    });
    assert_eq!(played_file(&app, only_media(&app)), Some(wav.clone()));
    app.close();

    std::fs::remove_file(&wav).unwrap();
    app.open(&path);
    app.wait_for("the missing file", |s| s.missing_media().len() == 1);
    assert_eq!(played_file(&app, only_media(&app)), None);
}

/// A sound file that takes a moment to copy. Mostly a hole, so making it is quick.
fn write_big_wav(path: &Path) {
    write_wav(path, 1, 7);
    let size: u32 = 400_000_000;
    let mut bytes = std::fs::read(path).unwrap();
    bytes[4..8].copy_from_slice(&(size - 8).to_le_bytes());
    bytes[40..44].copy_from_slice(&(size - 44).to_le_bytes());
    std::fs::write(path, bytes).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_len(u64::from(size)).unwrap();
}

#[test]
fn undo_stops_a_running_copy_and_redo_starts_it_again() {
    let (dir, app) = new_project();
    let wav = dir.path().join("big.wav");
    write_big_wav(&wav);
    import(&app, &[&wav], None);
    let media = only_media(&app);
    app.dispatch(COPY);
    app.wait_for("the copy to start", |s| !s.transfers.is_empty());
    app.dispatch(AppAction::Undo);
    app.wait_for("the copy to stop", |s| s.transfers.is_empty());
    let media_dir = folder_of(&app).join("media");
    app.wait_for("the clean-up", |s| {
        s.project.as_ref().unwrap().folder_users == 0
    });
    assert!(files_in(&media_dir).is_empty());

    app.dispatch(AppAction::Redo);
    wait_ready(&app, media);
    assert_eq!(files_in(&media_dir), ["big.wav"]);
}

#[test]
fn a_copy_that_finishes_after_the_undo_is_removed() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    let media_dir = folder_of(&app).join("media");
    for foreign in [false, true] {
        import(&app, &[&wav], None);
        app.dispatch(COPY);
        // Finished, but the app doesn't know yet.
        while !media_dir.join("a.wav").exists() {
            std::thread::sleep(Duration::from_millis(1));
        }
        app.dispatch(AppAction::Undo);
        if foreign {
            std::fs::write(media_dir.join("a.wav"), b"something else").unwrap();
        }
        app.wait_for("the job's end", |s| s.transfers.is_empty());
        app.wait_for("the clean-up", |s| {
            s.project.as_ref().unwrap().folder_users == 0
        });
        assert_eq!(media_dir.join("a.wav").exists(), foreign);
    }
}

#[test]
fn redo_right_after_the_undo_ends_with_a_complete_file() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    import(&app, &[&wav], None);
    let media = only_media(&app);
    app.dispatch(COPY);
    for _ in 0..5 {
        app.dispatch(AppAction::Undo);
        app.dispatch(AppAction::Redo);
        app.deliver_one();
    }
    wait_ready(&app, media);
    app.wait_for("quiet", |s| {
        s.transfers.is_empty() && s.project.as_ref().unwrap().folder_users == 0
    });
    assert_eq!(
        app.with_state(|s| s.media_status(media)),
        Some(MediaStatus::Ready)
    );
    assert_eq!(files_in(&folder_of(&app).join("media")), ["a.wav"]);
}

#[test]
fn several_files_are_placed_one_after_the_other_in_one_step() {
    let (dir, app) = new_project();
    let (a, b) = (dir.path().join("a.wav"), dir.path().join("b.wav"));
    write_wav(&a, 1, 1);
    write_wav(&b, 2, 2);
    // `a` twice: one media item, two clips.
    import(&app, &[&a, &b, &a], Some(Time::ZERO));
    app.with_state(|s| {
        assert_eq!(s.content().unwrap().media.len(), 2);
        assert_eq!(clip_count(s), 3);
        assert_eq!(s.end(), secs(4));
    });
    app.dispatch(AppAction::Undo);
    assert!(app.with_state(|s| s.content().unwrap().media.is_empty()));
}

#[test]
fn the_same_file_again_and_the_same_name_again() {
    let (dir, app) = new_project();
    let a = dir.path().join("a.wav");
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let other = dir.path().join("sub/a.wav");
    write_wav(&a, 1, 1);
    write_wav(&other, 1, 2);
    import(&app, &[&a], None);
    import(&app, &[&a], None);
    only_media(&app);
    assert!(app.with_state(|s| has_notice(s, "Already in the project: a.wav")));
    // Nothing is on the disk yet, so only the project knows that the name is taken.
    import(&app, &[&other], None);
    app.dispatch(COPY);
    app.wait_for("both copies", |s| s.transfers.is_empty());
    let media_dir = folder_of(&app).join("media");
    assert_eq!(files_in(&media_dir), ["a (2).wav", "a.wav"]);
}

#[test]
fn unreadable_files_become_a_notice() {
    let (dir, app) = new_project();
    let (good, bad) = (dir.path().join("a.wav"), dir.path().join("bad.mp4"));
    write_wav(&good, 1, 1);
    std::fs::write(&bad, b"not a video").unwrap();
    import(&app, &[&bad, &good], Some(Time::ZERO));
    app.with_state(|s| {
        assert!(has_notice(s, "bad.mp4"));
        assert_eq!(clip_count(s), 1);
    });
}

#[test]
fn a_failed_copy_asks_again_even_if_the_choice_is_remembered() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    import(&app, &[&wav], None);
    let media_dir = folder_of(&app).join("media");
    let leftover = media_dir.join("a.wav.cts-copy.tmp");
    std::fs::write(&leftover, b"").unwrap(); // Makes the copy fail.
    app.dispatch(AppAction::ChooseImportMode {
        mode: ImportMode::Copy,
        remember: true,
    });
    app.wait_for("the question", |s| s.pending_imports().is_some());
    assert!(app.with_state(|s| has_notice(s, "a.wav")));
    std::fs::remove_file(&leftover).unwrap();
    app.dispatch(COPY);
    wait_ready(&app, only_media(&app));
}

#[test]
fn closing_during_a_copy_stops_it_and_reopening_goes_on() {
    let (dir, app) = new_project();
    let wav = dir.path().join("big.wav");
    write_big_wav(&wav);
    import(&app, &[&wav], None);
    app.dispatch(AppAction::ChooseImportMode {
        mode: ImportMode::Copy,
        remember: true,
    });
    let path = folder_of(&app);
    app.close();
    let media_dir = path.join("media");
    assert!(files_in(&media_dir).iter().all(|name| name == "big.wav"));
    app.open(&path);
    wait_ready(&app, only_media(&app));
    assert_eq!(files_in(&media_dir), ["big.wav"]);
}

// Changes from outside ------------------------------------------------------------------------------------

/// Renames the project in its file, as a text editor would.
fn rename_outside(folder: &Path, name: &str) -> Vec<u8> {
    let file = folder.join("project.ctso.json");
    let mut json: Vec<String> = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let line = json
        .iter_mut()
        .find(|l| l.starts_with("  \"name\""))
        .unwrap();
    *line = format!("  \"name\": \"{name}\",");
    let text = json.join("\n");
    std::fs::write(&file, &text).unwrap();
    text.into_bytes()
}

fn saved_project(folder: &Path) -> Project {
    let bytes = std::fs::read(folder.join("project.ctso.json")).unwrap();
    Project::from_json_str(std::str::from_utf8(&bytes).unwrap()).unwrap()
}

fn name(app: &App) -> String {
    app.with_state(|s| s.content().unwrap().name.clone())
}

#[test]
fn reload_takes_the_outside_version_and_can_be_undone() {
    let (dir, app) = new_project();
    let folder = folder_of(&app);
    let old_name = name(&app);
    rename_outside(&folder, "outside");
    app.wait_for("the question", |s| s.external_change.is_some());
    app.dispatch(AppAction::ReloadFromDisk);
    app.wait_for("the reload", |s| s.external_change.is_none());
    assert_eq!(name(&app), "outside");

    app.dispatch(AppAction::Undo);
    assert_eq!(name(&app), old_name);
    app.dispatch(AppAction::Redo);
    // Saving goes on.
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    import(&app, &[&wav], None);
    app.close();
    let saved = saved_project(&folder);
    assert_eq!((saved.name.as_str(), saved.media.len()), ("outside", 1));
}

#[test]
fn a_broken_file_is_not_loaded_and_the_question_stays() {
    let (_dir, app) = new_project();
    let folder = folder_of(&app);
    std::fs::write(folder.join("project.ctso.json"), b"{ oops").unwrap();
    app.wait_for("the question", |s| s.external_change.is_some());
    let old_name = name(&app);
    app.dispatch(AppAction::ReloadFromDisk);
    app.wait_for("the error", |s| has_notice(s, "Can't reload"));
    assert!(app.with_state(|s| s.external_change.is_some()));
    assert_eq!(name(&app), old_name);
    // The other answer still works.
    app.dispatch(AppAction::KeepMine);
    app.wait_for("the answer", |s| s.external_change.is_none());
    app.close();
    assert_eq!(saved_project(&folder).name, old_name);
}

#[test]
fn keep_mine_backs_up_the_outside_version_first() {
    let (_dir, app) = new_project();
    let folder = folder_of(&app);
    let old_name = name(&app);
    let outside = rename_outside(&folder, "outside");
    app.wait_for("the question", |s| s.external_change.is_some());
    app.dispatch(AppAction::KeepMine);
    app.dispatch(AppAction::KeepMine); // A double click does nothing more.
    app.wait_for("the answer", |s| s.external_change.is_none());
    app.close();
    assert_eq!(saved_project(&folder).name, old_name);
    let backups = files_in(&folder.join("backups"));
    assert_eq!(backups.len(), 1);
    let kept = std::fs::read(folder.join("backups").join(&backups[0])).unwrap();
    assert_eq!(kept, outside);
}

#[test]
fn closing_without_an_answer_keeps_both_versions() {
    let (_dir, app) = new_project();
    let folder = folder_of(&app);
    rename_outside(&folder, "outside");
    app.wait_for("the question", |s| s.external_change.is_some());
    app.close();
    assert!(app.with_state(|s| has_notice(s, "Your version is in")));
    assert_eq!(saved_project(&folder).name, "outside");
    assert_eq!(files_in(&folder.join("backups")).len(), 1);
}

// Editing, playback, export -------------------------------------------------------------------------------

/// A project with one clip of `seconds`, copied into the project.
fn with_clip(app: &TestApp, dir: &Path, seconds: u32) {
    app.dispatch(AppAction::NewProject);
    app.wait_for("the new project", |s| s.phase() == Phase::Open);
    app.wait_for("the engine", |s| s.clock().is_some());
    let wav = dir.join("clip.wav");
    write_wav(&wav, seconds, 1);
    import(app, &[&wav], Some(Time::ZERO));
    app.dispatch(COPY);
    wait_ready(app, only_media(app));
}

#[test]
fn edits_save_and_refusals_are_notices() {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    with_clip(&app, dir.path(), 4);
    let clip = app.with_state(|s| *s.selection.iter().next().unwrap());
    let updates = {
        let state = &mut *app.app.0.state.borrow_mut();
        dispatch(state, AppAction::Edit(Command::Split { clip, at: secs(1) }))
    };
    assert!(updates.contains(&UiUpdate::Project));
    assert_eq!(app.with_state(clip_count), 2);

    app.dispatch(AppAction::Edit(Command::Split { clip, at: secs(9) }));
    app.with_state(|s| assert_eq!((clip_count(s), s.notices.len()), (2, 1)));
    // The next edit that works takes the notice back, and deleted clips leave the selection.
    app.dispatch(AppAction::Select(vec![clip]));
    app.dispatch(AppAction::Edit(Command::Delete { clips: vec![clip] }));
    app.with_state(|s| {
        assert!(s.notices.is_empty() && s.selection.is_empty());
        assert_eq!(s.redo_label(), None);
    });
    let folder = folder_of(&app);
    app.close();
    let saved = saved_project(&folder);
    assert_eq!(saved.sequences.values().next().unwrap().clips.len(), 1);
}

/// The real audio engine, playing into nothing.
fn null_audio() -> state::ClockFactory {
    Arc::new(|on_event| {
        let empty = Timeline {
            project: Arc::new(Project::new("")),
            revision: 0,
            media_paths: Arc::default(),
            cache_dir: None,
        };
        let output = NullOutput::new(480, Duration::from_millis(10));
        AudioEngine::new(Box::new(output), empty, on_event)
            .map(|engine| Box::new(engine) as Box<dyn MasterClock>)
            .map_err(|err| err.to_string())
    })
}

#[test]
fn playback_with_the_audio_engine() {
    let dir = TestDir::new();
    let app = TestApp::with_clock(dir.path(), null_audio());
    with_clip(&app, dir.path(), 6);

    app.dispatch(AppAction::Play);
    assert!(app.with_state(|s| s.playing));
    app.wait_for("playback", |s| {
        s.position() > Time::from_ticks(secs(1).ticks() / 2)
    });

    // Seeking goes on playing.
    app.dispatch(AppAction::Seek(secs(3)));
    assert_eq!(app.with_state(|s| s.position()), secs(3));
    app.wait_for("playback after the seek", |s| s.position() > secs(3));
    assert!(app.with_state(|s| s.playing && s.position() < secs(5)));

    // An edit doesn't stop it.
    let clip = app.with_state(|s| *s.sequence().unwrap().clips.keys().next().unwrap());
    let before = app.with_state(|s| s.position());
    app.dispatch(AppAction::Edit(Command::Split { clip, at: secs(5) }));
    app.wait_for("playback after the edit", |s| {
        s.position().ticks() > before.ticks() + secs(1).ticks() / 5
    });
    assert!(app.with_state(|s| s.playing));

    app.dispatch(AppAction::Pause);
    assert!(app.with_state(|s| !s.playing));
    app.deliver_for(Duration::from_millis(300));
    let paused = app.with_state(|s| s.position());
    assert!(paused > secs(3) && paused < secs(6), "{paused}");
    app.deliver_for(Duration::from_millis(100));
    assert_eq!(app.with_state(|s| s.position()), paused);

    // To the end, and from there from the beginning again.
    app.dispatch(AppAction::Seek(Time::from_ticks(secs(11).ticks() / 2)));
    app.dispatch(AppAction::Play);
    app.wait_for("the end", |s| !s.playing);
    assert_eq!(app.with_state(|s| s.position()), secs(6));
    app.dispatch(AppAction::Play);
    app.wait_for("playback from the start", |s| {
        s.playing && s.position() > Time::ZERO && s.position() < secs(5)
    });
    assert!(app.with_state(|s| s.notices.is_empty()));
}

#[test]
fn stepping_scrubbing_and_drag_previews() {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    with_clip(&app, dir.path(), 4);
    app.dispatch(AppAction::Scrub(secs(2)));
    app.dispatch(AppAction::Step(3));
    app.wait_for("the step", |s| s.playhead > secs(2));
    let stepped = app.with_state(|s| s.playhead);
    let rate = app.with_state(|s| s.sequence().unwrap().settings.frame_rate);
    assert_eq!(stepped.frame_floor(rate), secs(2).frame_floor(rate) + 3);

    let project = app.with_state(|s| s.content_arc().unwrap());
    app.dispatch(AppAction::DragPreview(Some(DragPreview {
        project,
        at: secs(1),
    })));
    app.deliver_for(Duration::from_millis(50));
    assert_eq!(app.with_state(|s| s.playhead), stepped);
    app.dispatch(AppAction::DragPreview(None));
    app.deliver_for(Duration::from_millis(50));
    assert_eq!(app.with_state(|s| s.playhead), stepped);

    app.dispatch(AppAction::Seek(secs(100)));
    assert_eq!(app.with_state(|s| s.playhead), secs(4));
}

#[test]
fn without_a_sound_device_it_plays_silently_and_can_try_again() {
    let dir = TestDir::new();
    let attempts = Arc::new(Mutex::new(0));
    let counter = attempts.clone();
    let clock: state::ClockFactory = Arc::new(move |_| {
        let mut attempts = counter.lock().unwrap();
        *attempts += 1;
        if *attempts < 3 {
            Err("no device".to_owned())
        } else {
            Ok(Box::new(SystemClock::new()))
        }
    });
    let app = TestApp::with_clock(dir.path(), clock);
    with_clip(&app, dir.path(), 4);
    let retry = app.with_state(|s| s.notices[0].action.clone().unwrap().1);
    app.dispatch(AppAction::Play);
    app.wait_for("silent playback", |s| s.position() > Time::ZERO);

    app.dispatch(retry.clone());
    app.wait_for("the second failure", |s| has_notice(s, "no device"));
    assert!(app.with_state(|s| s.playing));
    app.dispatch(retry);
    let old = app.with_state(AppState::engine_number);
    app.wait_for("the new engine", |s| s.engine_number() != old);
    assert!(app.with_state(|s| s.notices.is_empty()));
}

#[test]
fn a_lost_sound_device_is_replaced_by_the_silent_clock() {
    let dir = TestDir::new();
    type OnEvent = Box<dyn FnMut(AudioEvent) + Send>;
    let slot: Arc<Mutex<Option<OnEvent>>> = Arc::default();
    let keep = slot.clone();
    let clock: state::ClockFactory = Arc::new(move |on_event| {
        *keep.lock().unwrap() = Some(on_event);
        Ok(Box::new(SystemClock::new()))
    });
    let app = TestApp::with_clock(dir.path(), clock);
    with_clip(&app, dir.path(), 4);
    app.dispatch(AppAction::Seek(secs(1)));
    let old = app.with_state(AppState::engine_number);
    let failed = || AudioEvent::OutputFailed(AudioError::Stream("unplugged".to_owned()));
    let mut on_event = slot.lock().unwrap().take().unwrap();
    on_event(failed());
    on_event(failed());
    app.wait_for("the new engine", |s| s.engine_number() != old);
    app.deliver_for(Duration::from_millis(50));
    app.with_state(|s| {
        assert_eq!(s.engine_number(), old + 1);
        assert_eq!(s.notices.len(), 1);
        assert_eq!(s.playhead, secs(1));
    });
    app.dispatch(AppAction::Play);
    app.wait_for("playback", |s| s.position() > secs(1));
}

#[test]
fn exports_are_listed_and_the_size_is_remembered() {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    app.dispatch(AppAction::NewProject);
    app.wait_for("the new project", |s| s.phase() == Phase::Open);
    app.wait_for("the tool check", |s| s.ffmpeg_available.is_some());
    with_clip(&app, dir.path(), 1);
    app.dispatch(AppAction::Export {
        preset: Preset::Mp4Original,
        fit_mb: Some(8),
    });
    app.dispatch(AppAction::Export {
        preset: Preset::Mp4Original,
        fit_mb: None,
    });
    let second = app.with_state(|s| {
        assert_eq!((s.exports.len(), s.fit_mb()), (2, None));
        s.exports[1].id
    });
    app.dispatch(AppAction::CancelJob(second));
    app.wait_for("both to end", |s| {
        s.exports.iter().all(ExportEntry::is_finished)
    });
    app.dispatch(AppAction::ClearFinishedExports);
    assert!(app.with_state(|s| s.exports.is_empty()));
}

#[test]
fn quitting_during_an_export_asks_first() {
    let (dir, app) = new_project();
    let sound = dir.path().join("a.wav");
    write_wav(&sound, 1, 1);
    import(&app, &[&sound], Some(Time::ZERO));
    app.dispatch(AppAction::Export {
        preset: Preset::Mp4Original,
        fit_mb: None,
    });
    assert_eq!(app.with_state(|s| s.exports.len()), 1);

    // Nothing is delivered in between, so the export counts as unfinished.
    app.dispatch(AppAction::Quit);
    assert!(app.with_state(|s| s.quit_blocked && !s.quit && s.phase() == Phase::Open));
    app.dispatch(AppAction::KeepWorking);
    assert!(app.with_state(|s| !s.quit_blocked && s.phase() == Phase::Open));

    app.dispatch(AppAction::Quit);
    app.dispatch(AppAction::QuitAnyway);
    app.wait_for("the app to end", |s| s.quit);
}

#[test]
fn quitting_with_an_undecided_outside_change_asks_first() {
    let (_dir, app) = new_project();
    let folder = folder_of(&app);
    rename_outside(&folder, "outside");
    app.wait_for("the question", |s| s.external_change.is_some());
    app.dispatch(AppAction::Quit);
    assert!(app.with_state(|s| s.quit_blocked && !s.quit && s.phase() == Phase::Open));
    // Deciding takes the question back ...
    app.dispatch(AppAction::KeepMine);
    app.wait_for("the answer", |s| s.external_change.is_none());
    assert!(!app.with_state(|s| s.quit_blocked));

    // ... and quitting anyway keeps both versions.
    app.deliver_for(Duration::from_millis(200));
    rename_outside(&folder, "again");
    app.wait_for("the second question", |s| s.external_change.is_some());
    app.dispatch(AppAction::Quit);
    app.dispatch(AppAction::QuitAnyway);
    app.wait_for("the app to end", |s| s.quit);
    assert_eq!(saved_project(&folder).name, "again");
    assert_eq!(files_in(&folder.join("backups")).len(), 2);
}

#[test]
fn the_notice_about_the_backup_survives_switching_projects() {
    let (_dir, app) = new_project();
    let folder = folder_of(&app);
    rename_outside(&folder, "outside");
    app.wait_for("the question", |s| s.external_change.is_some());
    app.dispatch(AppAction::NewProject);
    app.wait_for("the next project", |s| {
        s.phase() == Phase::Open && s.project.as_ref().unwrap().folder.path() != folder
    });
    assert_eq!(files_in(&folder.join("backups")).len(), 1);
    assert!(app.with_state(|s| has_notice(s, "Your version is in")));
}

/// Shows a drag's scratch project of 1 s, does `middle`, cancels the drag, and says whether the real project
/// of 4 s plays from 2 s on.
fn plays_the_real_project_after(middle: Option<AppAction>) -> bool {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    with_clip(&app, dir.path(), 4);
    let clip = app.with_state(|s| *s.selection.iter().next().unwrap());
    let mut scratch = app.with_state(|s| Project::clone(s.content().unwrap()));
    let sequence = scratch.sequences.values_mut().next().unwrap();
    sequence.clips.get_mut(&clip).unwrap().duration = secs(1);
    app.dispatch(AppAction::DragPreview(Some(DragPreview {
        project: Arc::new(scratch),
        at: Time::ZERO,
    })));
    if let Some(action) = middle {
        app.dispatch(action);
    }
    app.dispatch(AppAction::DragPreview(None));
    app.dispatch(AppAction::Pause);
    app.deliver_for(Duration::from_millis(200));
    app.dispatch(AppAction::Seek(secs(2)));
    app.dispatch(AppAction::Play);
    app.deliver_for(Duration::from_millis(500));
    app.with_state(|s| s.playing && s.position() > secs(2))
}

#[test]
fn a_cancelled_drag_leaves_the_real_project_in_the_engine() {
    assert!(plays_the_real_project_after(None));
    assert!(plays_the_real_project_after(Some(AppAction::Seek(
        Time::ZERO
    ))));
    assert!(plays_the_real_project_after(Some(AppAction::Play)));
}

#[test]
fn playing_during_a_drag_starts_at_the_playhead() {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    with_clip(&app, dir.path(), 6);
    app.dispatch(AppAction::Seek(secs(1)));
    let project = app.with_state(|s| s.content_arc().unwrap());
    app.dispatch(AppAction::DragPreview(Some(DragPreview {
        project,
        at: secs(5),
    })));
    app.deliver_for(Duration::from_millis(50));
    app.dispatch(AppAction::Play);
    app.wait_for("playback", |s| s.position() > secs(1));
    assert!(app.with_state(|s| s.playing && s.position() < secs(4)));
}

#[test]
fn a_seek_just_after_the_end_goes_on_playing() {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    with_clip(&app, dir.path(), 4);
    app.dispatch(AppAction::Seek(Time::from_ticks(secs(39).ticks() / 10)));
    app.dispatch(AppAction::Play);
    // The engine reaches the end, but the app hasn't heard of it yet.
    std::thread::sleep(Duration::from_millis(500));
    assert!(app.with_state(|s| s.playing));
    app.dispatch(AppAction::Seek(secs(1)));
    app.wait_for("playback", |s| s.playing && s.position() > secs(1));
    app.dispatch(AppAction::Seek(secs(4)));
    app.wait_for("the end", |s| !s.playing);
}

#[test]
fn a_warning_that_replaces_an_info_gets_its_own_id() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    import(&app, &[&wav], None);
    import(&app, &[&wav], None);
    let info = app.with_state(|s| {
        let info = s.notices.iter().find(|n| n.text.contains("Already"));
        info.unwrap().id
    });
    let bad = dir.path().join("bad.mp4");
    std::fs::write(&bad, b"nonsense").unwrap();
    import(&app, &[&bad], None);
    assert!(app.with_state(|s| has_notice(s, "Not imported")));
    app.dispatch(AppAction::DismissNotice(info)); // What the info's old timer does.
    assert!(app.with_state(|s| has_notice(s, "Not imported")));
}

#[test]
fn the_quit_question_is_forgotten_when_the_export_ends() {
    let (dir, app) = new_project();
    let sound = dir.path().join("a.wav");
    write_wav(&sound, 1, 1);
    import(&app, &[&sound], Some(Time::ZERO));
    let export = AppAction::Export {
        preset: Preset::Mp4Original,
        fit_mb: None,
    };
    app.dispatch(export.clone());
    app.dispatch(AppAction::Quit);
    assert!(app.with_state(|s| s.quit_blocked));
    app.wait_for("the export", |s| {
        s.exports.iter().all(ExportEntry::is_finished)
    });
    app.dispatch(export);
    assert!(!app.with_state(|s| s.quit_blocked));
}

#[test]
fn keep_mine_asks_again_if_a_deleted_file_came_back() {
    let (_dir, app) = new_project();
    let folder = folder_of(&app);
    let file = folder.join("project.ctso.json");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    app.wait_for("the question", |s| {
        s.external_change == Some(ExternalChange::Missing)
    });
    let no = {
        // "Keep mine" was clicked, and the worker found no file ...
        let state = &mut *app.app.0.state.borrow_mut();
        let project = state.project.as_mut().unwrap();
        project.deciding = true;
        project.folder_users += 1;
        project.no
    };
    // ... but it came back before the answer arrived.
    let line = text.lines().find(|l| l.starts_with("  \"name\"")).unwrap();
    let outside = text.replace(line, "  \"name\": \"restored\",");
    std::fs::write(&file, &outside).unwrap();
    app.wait_for("the change", |s| {
        matches!(s.external_change, Some(ExternalChange::Changed(_)))
    });
    let result = FolderResult::OutsideSaved(Ok(None));
    handle_event(
        &mut app.app.0.state.borrow_mut(),
        AppEvent::Folder { no, result },
    );
    // It has no backup yet, so it must not be overwritten: the question comes back.
    app.wait_for("the question again", |s| s.external_change.is_some());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), outside);
    app.dispatch(AppAction::KeepMine);
    app.wait_for("the answer", |s| s.external_change.is_none());
    app.close();
    assert_ne!(saved_project(&folder).name, "restored");
    let backups = files_in(&folder.join("backups"));
    assert_eq!(backups.len(), 1);
    let kept = std::fs::read_to_string(folder.join("backups").join(&backups[0])).unwrap();
    assert_eq!(kept, outside);
}

#[test]
fn keep_mine_ends_after_an_outside_change_was_put_back() {
    let (_dir, app) = new_project();
    let folder = folder_of(&app);
    let file = folder.join("project.ctso.json");
    let ours = std::fs::read(&file).unwrap();
    rename_outside(&folder, "outside");
    app.wait_for("the question", |s| s.external_change.is_some());
    std::fs::write(&file, &ours).unwrap();
    app.dispatch(AppAction::KeepMine);
    app.wait_for("the answer", |s| s.external_change.is_none());
    app.close();
    assert_eq!(std::fs::read(&file).unwrap(), ours);
    assert_eq!(files_in(&folder.join("backups")).len(), 1);
}

#[test]
fn closing_says_which_imports_were_dropped() {
    let (dir, app) = new_project();
    let wav = dir.path().join("a.wav");
    write_wav(&wav, 1, 1);
    app.dispatch(AppAction::Import {
        paths: vec![wav],
        place_at: None,
    });
    app.close(); // Nothing was delivered yet, so the file counts as being read.
    let said = |s: &AppState| {
        let about = s.notices.iter().filter(|n| n.text.contains("a.wav"));
        about.map(|n| n.text.clone()).collect::<Vec<_>>()
    };
    assert_eq!(
        app.with_state(said),
        ["a.wav was not imported, because the project was closed first"]
    );
}

#[test]
fn a_project_that_cannot_be_created_says_so() {
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    std::fs::write(dir.path().join("projects"), b"in the way").unwrap();
    app.dispatch(AppAction::NewProject);
    app.wait_for("the error", |s| has_notice(s, "Can't create a project: "));
    assert_eq!(app.with_state(|s| s.phase()), Phase::NoProject);
    app.dispatch(AppAction::OpenProject(dir.path().join("nowhere")));
    app.wait_for("the other error", |s| has_notice(s, "Can't open nowhere: "));
}
