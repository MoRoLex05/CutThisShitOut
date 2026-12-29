//! Autosave policy with a fake clock, and the saver thread on real temporary folders (ADR 0006, section 4).

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cts_core::autosave::AutosaveAction::*;
use cts_core::autosave::AutosaveEvent::*;
use cts_core::autosave::*;
use cts_core::file::{FolderError, ProjectFolder, SessionState, content_hash, load, save_bytes};
use cts_core::fs::atomic_write;
use cts_core::model::Project;

// --- Policy ------------------------------------------------------------------------------------------------

const MS: Duration = Duration::from_millis(1);
const SEC: Duration = Duration::from_secs(1);
const MIN: Duration = Duration::from_secs(60);

/// Drives a policy with a clock that only moves when told to.
struct Clock {
    policy: AutosavePolicy,
    start: Instant,
    now: Duration,
}

impl Clock {
    fn new() -> Clock {
        Clock {
            policy: AutosavePolicy::new(AutosaveTiming::default()),
            start: Instant::now(),
            now: Duration::ZERO,
        }
    }

    fn event(&mut self, event: AutosaveEvent) -> Vec<AutosaveAction> {
        self.policy.on_event(event, self.start + self.now)
    }

    fn failed(&mut self, action: AutosaveAction) {
        self.policy.failed(action, self.start + self.now);
    }

    /// Ticks every 10 ms up to and including `end`, sending `event` every `every`. Returns what was done when.
    fn run(
        &mut self,
        end: Duration,
        event: Option<(AutosaveEvent, Duration)>,
    ) -> Vec<(Duration, AutosaveAction)> {
        let mut done = Vec::new();
        while self.now < end {
            self.now += 10 * MS;
            if let Some((event, every)) = event
                && self.now.as_millis().is_multiple_of(every.as_millis())
            {
                self.event(event);
            }
            let now = self.now;
            done.extend(self.event(Tick).into_iter().map(|action| (now, action)));
        }
        done
    }
}

#[test]
fn the_project_is_written_one_second_after_the_last_change() {
    let mut clock = Clock::new();
    assert_eq!(clock.policy.next_due(), None);
    clock.event(Changed);
    clock.now = 600 * MS;
    clock.event(Changed);
    assert_eq!(clock.policy.next_due(), Some(clock.start + 1600 * MS));
    assert_eq!(clock.run(9 * SEC, None), [(1600 * MS, WriteProject)]);
    // A single later change waits a full second again.
    clock.event(Changed);
    assert_eq!(clock.run(20 * SEC, None), [(10 * SEC, WriteProject)]);
}

#[test]
fn constant_changes_are_written_every_five_seconds() {
    let mut clock = Clock::new();
    let done = clock.run(60 * SEC, Some((Changed, 100 * MS)));
    assert!(done.iter().all(|(_, action)| *action == WriteProject));
    assert!(done.len() >= 11, "{done:?}");
    assert!(done[0].0 <= 5100 * MS); // the first change is at 100 ms
    for pair in done.windows(2) {
        assert!(pair[1].0 - pair[0].0 <= 5 * SEC, "{done:?}");
    }
}

#[test]
fn the_session_is_written_one_second_after_the_last_view_change() {
    let mut clock = Clock::new();
    clock.event(ViewChanged);
    clock.now = 500 * MS;
    clock.event(ViewChanged);
    assert_eq!(clock.run(MIN, None), [(1500 * MS, WriteSession)]);
}

#[test]
fn closing_writes_what_is_unsaved_at_once() {
    let mut clock = Clock::new();
    assert_eq!(clock.event(Closing), []);
    clock.event(Changed);
    clock.event(ViewChanged);
    assert_eq!(clock.event(Closing), [WriteProject, WriteSession]);
    assert_eq!(clock.event(Closing), []);
}

#[test]
fn a_backup_every_ten_minutes_only_when_changed() {
    let backups = |done: Vec<(Duration, AutosaveAction)>| -> Vec<(Duration, AutosaveAction)> {
        done.into_iter()
            .filter(|(_, action)| matches!(action, WriteBackup | PruneBackups))
            .collect()
    };
    let mut clock = Clock::new();
    clock.event(Changed);
    let done = clock.run(35 * MIN, None);
    assert_eq!(
        backups(done),
        [(10 * MIN, WriteBackup), (10 * MIN, PruneBackups)]
    );
    let done = clock.run(60 * MIN, Some((Changed, 10 * SEC)));
    assert_eq!(backups(done).len(), 4); // about 45 and 55 minutes
    // Looking around is not a change.
    clock.run(75 * MIN, None);
    let done = clock.run(120 * MIN, Some((ViewChanged, MIN)));
    assert_eq!(backups(done), []);
}

#[test]
fn failed_writes_are_retried_with_growing_pauses() {
    let mut clock = Clock::new();
    clock.event(Changed);
    let mut times = Vec::new();
    for _ in 0..7 {
        // Changes that keep coming don't shorten the pause.
        while clock.event(Tick) != [WriteProject] {
            clock.now += 10 * MS;
            clock.event(Changed);
        }
        times.push(clock.now);
        clock.failed(WriteProject);
    }
    let pauses: Vec<u64> = times.windows(2).map(|t| (t[1] - t[0]).as_secs()).collect();
    assert_eq!(pauses, [2, 4, 8, 16, 30, 30]);

    // Closing doesn't wait, and after a success the pauses start small again.
    assert_eq!(clock.event(Closing), [WriteProject]);
    clock.policy.succeeded(WriteProject);
    clock.failed(WriteProject);
    assert_eq!(
        clock.policy.next_due(),
        Some(clock.start + clock.now + 2 * SEC)
    );
}

#[test]
fn a_paused_project_is_not_written_but_the_rest_is() {
    let mut clock = Clock::new();
    clock.policy.pause_project();
    clock.event(Changed);
    clock.event(ViewChanged);
    assert_eq!(
        clock.run(11 * MIN, None),
        [
            (SEC, WriteSession),
            (10 * MIN, WriteBackup),
            (10 * MIN, PruneBackups)
        ]
    );
    clock.event(Changed);
    assert_eq!(clock.event(Closing), []);

    let now = clock.start + clock.now;
    clock.policy.resume_and_write(now);
    assert_eq!(clock.event(Tick), [WriteProject]);
    clock.policy.pause_project();
    clock.event(Changed);
    clock.policy.resume_clean(now);
    assert_eq!(clock.event(Closing), []);
}

// --- Saver -------------------------------------------------------------------------------------------------

const WAIT: Duration = Duration::from_secs(20);

const FAST: AutosaveTiming = AutosaveTiming {
    debounce: Duration::from_millis(20),
    max_delay: Duration::from_millis(100),
    view_debounce: Duration::from_millis(20),
    backup_every: Duration::from_secs(3600),
    retry_first: Duration::from_millis(30),
    retry_max: Duration::from_millis(60),
    check_every: Duration::from_millis(30),
};

/// Nothing happens by itself: only `close`, `keep_mine` and dropping write anything.
const NEVER: AutosaveTiming = AutosaveTiming {
    debounce: Duration::from_secs(3600),
    max_delay: Duration::from_secs(3600),
    view_debounce: Duration::from_secs(3600),
    backup_every: Duration::from_secs(3600),
    retry_first: Duration::from_secs(3600),
    retry_max: Duration::from_secs(3600),
    check_every: Duration::from_secs(3600),
};

struct Setup {
    root: PathBuf,
    folder: Arc<ProjectFolder>,
    saver: Option<Saver>,
    events: Receiver<SaverEvent>,
}

impl Setup {
    fn new(timing: AutosaveTiming) -> Setup {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cts-core-autosave-test-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let folder = Arc::new(ProjectFolder::create(&root, "cat meme").unwrap());
        let (loaded, report) = load(&folder).unwrap();
        let (sender, events) = channel();
        let saver = Saver::start_with_timing(
            Arc::clone(&folder),
            Arc::new(loaded),
            0,
            report.stamp,
            timing,
            move |event| {
                let _ = sender.send(event);
            },
        )
        .unwrap();
        Setup {
            root,
            folder,
            saver: Some(saver),
            events,
        }
    }

    fn saver(&self) -> &Saver {
        self.saver.as_ref().unwrap()
    }

    fn close(&mut self) -> Result<CloseReport, CloseError> {
        self.saver.take().unwrap().close()
    }

    fn change(&self, name: &str, revision: u64) {
        self.saver().changed(project(name), revision);
    }

    fn next(&self) -> SaverEvent {
        self.events.recv_timeout(WAIT).expect("no event")
    }

    fn expect_saved(&self, revision: u64) {
        match self.next() {
            SaverEvent::Saved { revision: r, stamp } => {
                assert_eq!(r, revision);
                assert_eq!(stamp.hash, content_hash(&self.disk()));
            }
            other => panic!("{other:?}"),
        }
    }

    fn expect_external(&self) -> ExternalChange {
        match self.next() {
            SaverEvent::ExternalChange(change) => change,
            other => panic!("{other:?}"),
        }
    }

    fn expect_silence(&self) {
        if let Ok(event) = self.events.recv_timeout(Duration::from_millis(300)) {
            panic!("{event:?}");
        }
    }

    fn disk(&self) -> Vec<u8> {
        fs::read(self.folder.project_file()).unwrap()
    }

    /// In one step: `fs::write` would let the saver see (and report) an empty file in between.
    fn edit_outside(&self, name: &str) {
        atomic_write(&self.folder.project_file(), &bytes(name)).unwrap();
    }

    /// Answers as the app does: about the version that is there now.
    fn keep_mine(&self) {
        let (_, seen) = self.folder.read_project().unwrap();
        self.saver().keep_mine(Some(seen));
    }

    fn set_mode(&self, mode: u32) {
        fs::set_permissions(self.folder.path(), Permissions::from_mode(mode)).unwrap();
    }

    /// False if this user can write into read-only folders (root), which makes the test meaningless.
    fn make_read_only(&self) -> bool {
        self.set_mode(0o555);
        let probe = self.folder.path().join("probe");
        let works = fs::write(&probe, b"").is_err();
        let _ = fs::remove_file(probe);
        works
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.folder.path(), Permissions::from_mode(0o755));
        self.saver = None;
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn project(name: &str) -> Arc<Project> {
    Arc::new(Project::new(name))
}

fn bytes(name: &str) -> Vec<u8> {
    save_bytes(&project(name)).unwrap()
}

fn backup_contents(folder: &ProjectFolder) -> Vec<Vec<u8>> {
    let backups = folder.list_backups().unwrap();
    backups
        .iter()
        .map(|backup| fs::read(&backup.path).unwrap())
        .collect()
}

#[test]
fn changes_reach_the_disk_and_closing_releases_the_project() {
    let mut setup = Setup::new(FAST);
    setup.change("one", 1);
    setup.expect_saved(1);
    assert_eq!(setup.disk(), bytes("one"));

    let session = SessionState {
        fit_mb: Some(8),
        ..SessionState::default()
    };
    setup.saver().view_changed(session.clone());
    let end = Instant::now() + WAIT;
    while setup.folder.read_session() != session {
        assert!(Instant::now() < end);
        std::thread::sleep(5 * MS);
    }
    assert_eq!(setup.close().unwrap(), CloseReport::default());
    // The thread has let go of the folder: ours is the last reference, and it holds the lock.
    assert_eq!(Arc::strong_count(&setup.folder), 1);
    assert!(matches!(
        ProjectFolder::open(setup.folder.path()),
        Err(FolderError::AlreadyOpen)
    ));
    setup.expect_silence();
}

#[test]
fn close_writes_unsaved_changes_and_session() {
    let mut setup = Setup::new(NEVER);
    let session = SessionState {
        fit_mb: Some(8),
        ..SessionState::default()
    };
    setup.change("one", 1);
    setup.change("two", 2);
    setup.saver().view_changed(session.clone());
    assert_eq!(setup.close().unwrap(), CloseReport::default());
    setup.expect_saved(2);
    assert_eq!(setup.disk(), bytes("two"));
    assert_eq!(setup.folder.read_session(), session);
}

#[test]
fn dropping_the_saver_also_writes() {
    let mut setup = Setup::new(NEVER);
    setup.change("one", 1);
    setup.saver = None;
    assert_eq!(setup.disk(), bytes("one"));
}

#[test]
fn closing_without_changes_writes_nothing() {
    let mut setup = Setup::new(NEVER);
    let modified = |setup: &Setup| {
        let meta = fs::metadata(setup.folder.project_file()).unwrap();
        meta.modified().unwrap()
    };
    let before = modified(&setup);
    setup.close().unwrap();
    assert_eq!(modified(&setup), before);
    assert!(setup.events.try_recv().is_err());
}

#[test]
fn an_outside_edit_is_noticed_without_any_change_in_the_app() {
    let setup = Setup::new(FAST);
    // A `touch` is not an edit.
    let file = fs::File::open(setup.folder.project_file()).unwrap();
    file.set_modified(UNIX_EPOCH).unwrap();
    setup.expect_silence();

    setup.edit_outside("outside");
    let change = setup.expect_external();
    assert!(
        matches!(change, ExternalChange::Changed(stamp) if stamp.hash == content_hash(&bytes("outside")))
    );
    // Reported once, and never overwritten while it is undecided.
    setup.change("mine", 1);
    setup.expect_silence();
    assert_eq!(setup.disk(), bytes("outside"));

    // A second outside edit is news again.
    setup.edit_outside("outside 2");
    setup.expect_external();
}

#[test]
fn the_check_before_a_write_catches_an_outside_edit() {
    let timing = AutosaveTiming {
        debounce: Duration::from_millis(20),
        ..NEVER
    };
    let setup = Setup::new(timing);
    setup.edit_outside("outside");
    setup.change("mine", 1);
    setup.expect_external();
    assert_eq!(setup.disk(), bytes("outside"));
}

#[test]
fn keep_mine_overwrites_the_outside_edit() {
    let setup = Setup::new(FAST);
    setup.edit_outside("outside");
    setup.expect_external();
    setup.change("mine", 1);
    setup.keep_mine();
    setup.expect_saved(1);
    assert_eq!(setup.disk(), bytes("mine"));
    setup.change("mine 2", 2);
    setup.expect_saved(2);
}

#[test]
fn keep_mine_does_not_overwrite_a_newer_outside_edit() {
    let setup = Setup::new(AutosaveTiming {
        debounce: Duration::from_millis(20),
        ..NEVER
    });
    setup.edit_outside("outside");
    setup.change("mine", 1);
    setup.expect_external();
    let (_, seen) = setup.folder.read_project().unwrap();
    setup.edit_outside("outside 2");
    setup.saver().keep_mine(Some(seen));
    setup.expect_external();
    assert_eq!(setup.disk(), bytes("outside 2"));
    setup.keep_mine();
    setup.expect_saved(1);
}

/// The answer can be about a newer version than the report, or about our own one that was put back.
#[test]
fn keep_mine_ends_the_question_whatever_was_reported() {
    for put_back in [false, true] {
        let setup = Setup::new(AutosaveTiming {
            debounce: Duration::from_millis(20),
            ..NEVER
        });
        let ours = setup.disk();
        setup.edit_outside("outside");
        setup.change("mine", 1);
        setup.expect_external();
        if put_back {
            atomic_write(&setup.folder.project_file(), &ours).unwrap();
        } else {
            setup.edit_outside("outside 2");
        }
        setup.keep_mine();
        setup.expect_saved(1);
        assert_eq!(setup.disk(), bytes("mine"));
    }
}

#[test]
fn keep_mine_for_a_deleted_file_does_not_overwrite_one_that_came_back() {
    let setup = Setup::new(FAST);
    fs::remove_file(setup.folder.project_file()).unwrap();
    assert_eq!(setup.expect_external(), ExternalChange::Missing);
    setup.edit_outside("restored");
    assert!(matches!(
        setup.expect_external(),
        ExternalChange::Changed(_)
    ));
    setup.saver().keep_mine(None);
    assert!(matches!(
        setup.expect_external(),
        ExternalChange::Changed(_)
    ));
    assert_eq!(setup.disk(), bytes("restored"));
}

#[test]
fn after_a_reload_saving_goes_on_from_the_outside_version() {
    let setup = Setup::new(FAST);
    setup.change("mine", 1);
    setup.expect_saved(1);
    setup.edit_outside("outside");
    setup.expect_external();
    setup.change("unsaved", 2);

    let (loaded, report) = load(&setup.folder).unwrap();
    let loaded = Arc::new(loaded);
    setup.saver().reloaded(report.stamp, Arc::clone(&loaded), 3);
    // The app may announce the reloaded project like any other change; that needs no write.
    setup.saver().changed(loaded, 3);
    setup.expect_silence();
    assert_eq!(setup.disk(), bytes("outside"));

    setup.change("next", 4);
    setup.expect_saved(4);
    assert_eq!(setup.disk(), bytes("next"));
}

#[test]
fn a_deleted_project_file_is_only_recreated_when_asked() {
    let setup = Setup::new(FAST);
    fs::remove_file(setup.folder.project_file()).unwrap();
    assert_eq!(setup.expect_external(), ExternalChange::Missing);
    setup.change("mine", 1);
    setup.expect_silence();
    assert!(!setup.folder.project_file().exists());
    setup.saver().keep_mine(None);
    setup.expect_saved(1);
    assert_eq!(setup.disk(), bytes("mine"));
}

#[test]
fn closing_with_an_undecided_outside_edit_keeps_both_versions() {
    let mut setup = Setup::new(NEVER);
    setup.edit_outside("outside");
    setup.change("mine", 1);
    let report = setup.close().unwrap();
    assert!(matches!(
        report.external_change,
        Some(ExternalChange::Changed(_))
    ));
    assert_eq!(setup.disk(), bytes("outside"));
    assert_eq!(
        fs::read(report.backup.unwrap().path).unwrap(),
        bytes("mine")
    );
    assert_eq!(backup_contents(&setup.folder), [bytes("mine")]);
}

#[test]
fn closing_needs_no_backup_if_the_outside_edit_equals_ours() {
    let mut setup = Setup::new(NEVER);
    setup.edit_outside("same");
    setup.change("same", 1);
    let report = setup.close().unwrap();
    assert!(report.external_change.is_some());
    assert_eq!(report.backup, None);
    assert!(backup_contents(&setup.folder).is_empty());
}

#[test]
fn closing_fails_if_the_project_folder_is_gone() {
    let mut setup = Setup::new(NEVER);
    let moved = setup.root.join("moved");
    fs::rename(setup.folder.path(), &moved).unwrap();
    setup.change("mine", 1);
    let error = setup.close().unwrap_err();
    assert_eq!(error.error.action, WriteBackup);
    assert!(!setup.folder.path().exists());

    fs::rename(&moved, setup.folder.path()).unwrap();
    let report = error.saver.close().unwrap();
    assert_eq!(report.external_change, Some(ExternalChange::Missing));
    assert_eq!(backup_contents(&setup.folder), [bytes("mine")]);
}

#[test]
fn write_errors_are_reported_and_retried() {
    let setup = Setup::new(FAST);
    if !setup.make_read_only() {
        eprintln!("skipping: this user can write into read-only folders (running as root?)");
        return;
    }
    let before = setup.disk();
    setup.change("mine", 1);
    for _ in 0..3 {
        match setup.next() {
            SaverEvent::Error(error) => assert_eq!(error.action, WriteProject),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(setup.disk(), before);
    setup.set_mode(0o755);
    let end = Instant::now() + WAIT;
    while !matches!(setup.next(), SaverEvent::Saved { revision: 1, .. }) {
        assert!(Instant::now() < end);
    }
    assert_eq!(setup.disk(), bytes("mine"));
}

#[test]
fn a_failed_close_hands_the_saver_back() {
    let mut setup = Setup::new(NEVER);
    if !setup.make_read_only() {
        eprintln!("skipping: this user can write into read-only folders (running as root?)");
        return;
    }
    setup.change("mine", 1);
    let error = setup.close().unwrap_err();
    assert_eq!(error.error.action, WriteProject);
    setup.set_mode(0o755);
    assert_eq!(error.saver.close().unwrap(), CloseReport::default());
    assert_eq!(setup.disk(), bytes("mine"));
}

#[test]
fn a_write_that_only_failed_to_sync_is_not_taken_for_an_outside_edit() {
    let setup = Setup::new(FAST);
    // Files can be created and renamed, but the folder can't be opened to sync it.
    setup.set_mode(0o333);
    if fs::read_dir(setup.folder.path()).is_ok() {
        eprintln!("skipping: this user can read every folder (running as root?)");
        return;
    }
    setup.change("mine", 1);
    for _ in 0..3 {
        assert!(matches!(setup.next(), SaverEvent::Error(_)));
    }
    assert_eq!(setup.disk(), bytes("mine"));
    setup.set_mode(0o755);
    loop {
        match setup.next() {
            SaverEvent::Error(_) => {}
            SaverEvent::Saved { revision: 1, .. } => break,
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn backups_are_written_and_only_the_newest_twenty_kept() {
    let mut setup = Setup::new(AutosaveTiming {
        backup_every: Duration::from_millis(20),
        ..NEVER
    });
    let start = SystemTime::now() - 60 * MIN;
    for index in 0..KEEP_BACKUPS as u32 {
        let old = bytes(&format!("old {index}"));
        setup
            .folder
            .write_backup(&old, start + index * SEC)
            .unwrap();
    }
    setup.change("mine", 1);
    assert!(matches!(setup.next(), SaverEvent::BackedUp(_)));
    setup.close().unwrap();
    let contents = backup_contents(&setup.folder);
    assert_eq!(contents.len(), KEEP_BACKUPS);
    assert_eq!(contents[0], bytes("old 1"));
    assert_eq!(contents[KEEP_BACKUPS - 1], bytes("mine"));
}

#[test]
fn a_panicking_event_handler_does_not_stop_saving() {
    let setup = Setup::new(NEVER);
    let folder = Arc::new(ProjectFolder::create(&setup.root, "second").unwrap());
    let (loaded, report) = load(&folder).unwrap();
    let saver = Saver::start_with_timing(
        Arc::clone(&folder),
        Arc::new(loaded),
        0,
        report.stamp,
        FAST,
        |_| panic!("expected in this test"),
    )
    .unwrap();
    for name in ["one", "two"] {
        saver.changed(project(name), 1);
        let end = Instant::now() + WAIT;
        while fs::read(folder.project_file()).unwrap() != bytes(name) {
            assert!(Instant::now() < end);
            std::thread::sleep(5 * MS);
        }
    }
    saver.close().unwrap();
}
