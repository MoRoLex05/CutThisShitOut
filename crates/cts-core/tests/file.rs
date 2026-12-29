//! Project folder and file I/O on real temporary folders (ADR 0004, ADR 0006).

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cts_core::file::*;
use cts_core::id::{MediaId, SequentialIds};
use cts_core::model::{Fingerprint, MediaKind, MediaSource, Probe, Project, RelPath};
use cts_core::time::Time;

const EXAMPLE: &str = include_str!("fixtures/adr0004-example.ctso.json");

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> TestDir {
        TestDir::inside(&std::env::temp_dir())
    }

    fn inside(parent: &Path) -> TestDir {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            "cts-core-file-test-{}-{count}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        TestDir(path)
    }

    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn project(&self) -> ProjectFolder {
        ProjectFolder::create(&self.0, "cat meme").unwrap()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn media(ids: &mut SequentialIds, path: &str, fingerprint: Fingerprint) -> MediaSource {
    MediaSource {
        id: MediaId::generate(ids),
        name: path.to_owned(),
        path: RelPath::new(path),
        imported_from: None,
        fingerprint,
        kind: MediaKind::Video,
        probe: Probe::default(),
    }
}

fn copy(src: &Path, dest: &Path) -> Result<(), ImportError> {
    copy_into(src, dest, |_| {}, &AtomicBool::new(false))
}

// --- Creating, opening, locking ---------------------------------------------------------------------------

#[test]
fn a_new_project_has_the_adr_layout_and_loads() {
    let dir = TestDir::new();
    // The parent (~/Videos/CutThisShitOut) may not exist on the first run.
    let folder = ProjectFolder::create(&dir.0.join("a/b"), "cat meme").unwrap();
    assert_eq!(folder.path(), dir.0.join("a/b/cat meme"));
    assert_eq!(
        names_in(folder.path()),
        [
            "backups",
            "cache",
            "media",
            "project.ctso.json",
            "project.lock",
            "proxies"
        ]
    );
    assert_eq!(
        names_in(&folder.cache_dir()),
        ["index", "thumbs", "waveforms"]
    );
    let (project, report) = load(&folder).unwrap();
    assert_eq!(project, Project::new("cat meme"));
    assert_eq!(report.migrated_from, None);
}

#[test]
fn creating_never_reuses_an_existing_folder() {
    let dir = TestDir::new();
    fs::create_dir(dir.0.join("cat meme")).unwrap();
    dir.file("cat meme (2)", b"a file");
    let folder = dir.project();
    assert_eq!(folder.path(), dir.0.join("cat meme (3)"));
    assert!(names_in(&dir.0.join("cat meme")).is_empty());
}

#[test]
fn a_second_open_is_refused_until_the_first_is_closed() {
    let dir = TestDir::new();
    let first = dir.project();
    let path = first.path().to_owned();
    let err = ProjectFolder::open(&path).unwrap_err();
    assert!(matches!(err, FolderError::AlreadyOpen));
    assert!(err.to_string().contains("already open"));
    // The failed attempt must not have broken the lock.
    assert!(ProjectFolder::open(&path).is_err());
    drop(first);
    assert!(!path.join(LOCK_FILE).exists());
    drop(ProjectFolder::open(&path).unwrap());

    // A lock file left by a crash doesn't get in the way.
    File::create(path.join(LOCK_FILE)).unwrap();
    ProjectFolder::open(&path).unwrap();
}

#[test]
fn a_foreign_lock_file_with_content_is_kept() {
    let dir = TestDir::new();
    let path = dir.project().path().to_owned();
    fs::write(path.join(LOCK_FILE), b"not ours").unwrap();
    drop(ProjectFolder::open(&path).unwrap());
    assert_eq!(fs::read(path.join(LOCK_FILE)).unwrap(), b"not ours");
}

#[test]
fn a_folder_without_a_project_is_left_untouched() {
    let dir = TestDir::new();
    dir.file("notes.tmp", b"mine");
    for path in [
        dir.0.clone(),
        dir.0.join("nothing"),
        dir.0.join("notes.tmp"),
    ] {
        let err = ProjectFolder::open(&path).unwrap_err();
        assert!(matches!(err, FolderError::NotAProject(_)), "{err}");
    }
    assert_eq!(names_in(&dir.0), ["notes.tmp"]);
}

#[test]
fn opening_removes_only_our_leftovers() {
    let dir = TestDir::new();
    let outside = TestDir::new();
    let precious = outside.file("precious.tmp", b"x");
    let path = dir.project().path().to_owned();
    fs::create_dir_all(path.join("proxies/8c1f")).unwrap();
    fs::create_dir_all(path.join("cache/thumbs/8c1f")).unwrap();
    fs::create_dir_all(path.join("media/lapse")).unwrap();
    let backup = "backups/project.2026-12-28T10-15-30-123Z.ctso.json";
    let ours = [
        "project.ctso.json.tmp",
        "cache/session.json.tmp",
        "cache/index/1.idx.tmp",
        "cache/thumbs/8c1f/1.tmp",
        "proxies/8c1f/540p.mp4.tmp",
        "media/clip.mp4.cts-copy.tmp",
        "media/lapse/1.jpg.cts-copy.tmp",
        &format!("{backup}.tmp"),
    ];
    let theirs = [
        "notes.tmp",
        "media/clip.tmp",
        "media/clip.mp4",
        "backups/mine.tmp",
        "cache/index/1.idx",
        backup,
    ];
    for name in ours.iter().chain(&theirs) {
        fs::write(path.join(name), b"x").unwrap();
    }
    symlink(&outside.0, path.join("cache/link")).unwrap();
    fs::create_dir(path.join("cache/folder.tmp")).unwrap();

    // Not while someone else has it open.
    {
        let _open = ProjectFolder::open(&path).unwrap();
        fs::write(path.join(ours[0]), b"x").unwrap();
        assert!(ProjectFolder::open(&path).is_err());
        assert!(path.join(ours[0]).exists());
    }
    let _open = ProjectFolder::open(&path).unwrap();
    for name in ours {
        assert!(!path.join(name).exists(), "{name} should be gone");
    }
    for name in theirs {
        assert!(path.join(name).exists(), "{name} should still be there");
    }
    assert!(precious.exists());
    assert!(path.join("cache/folder.tmp").is_dir());
}

#[test]
fn opening_recreates_deleted_generated_folders() {
    let dir = TestDir::new();
    let path = dir.project().path().to_owned();
    fs::remove_dir_all(path.join("cache")).unwrap();
    fs::remove_dir_all(path.join("proxies")).unwrap();
    let folder = ProjectFolder::open(&path).unwrap();
    assert!(folder.cache_dir().join("index").is_dir());
    assert!(path.join("proxies").is_dir());
}

// --- Loading and saving -----------------------------------------------------------------------------------

fn load_text(text: &str) -> Result<(Project, LoadReport), LoadError> {
    let dir = TestDir::new();
    let folder = dir.project();
    fs::write(folder.project_file(), text).unwrap();
    let result = load(&folder);
    // Loading never changes the file.
    assert_eq!(fs::read_to_string(folder.project_file()).unwrap(), text);
    result
}

#[test]
fn save_load_save_is_byte_identical() {
    let dir = TestDir::new();
    let folder = dir.project();
    fs::write(folder.project_file(), EXAMPLE).unwrap();
    let (project, _) = load(&folder).unwrap();
    let bytes = save_bytes(&project).unwrap();
    assert_eq!(bytes.last(), Some(&b'\n'));
    let written = folder.write_project(&bytes).unwrap();
    let (again, report) = load(&folder).unwrap();
    assert_eq!(again, project);
    assert_eq!(report.stamp, written);
    assert_eq!(save_bytes(&again).unwrap(), bytes);
}

#[test]
fn newer_files_are_refused_with_a_clear_message() {
    let err =
        load_text(r#"{"format":"cutthisshitout-project","version":4,"new":true}"#).unwrap_err();
    assert!(matches!(err, LoadError::NewerVersion { found: 4, .. }));
    assert_eq!(
        err.to_string(),
        "made with a newer CutThisShitOut, format version 4; this app reads up to 1"
    );
}

#[test]
fn other_json_is_not_a_project() {
    for text in [
        "[]",
        "{}",
        r#"{"format":"x","version":1}"#,
        r#"{"format":"cutthisshitout-project","version":"1"}"#,
    ] {
        assert!(
            matches!(load_text(text), Err(LoadError::NotAProject)),
            "{text}"
        );
    }
}

#[test]
fn errors_in_the_text_have_a_line_number() {
    for broken in [
        EXAMPLE.replacen("\"name\"", "\"nmae\"", 1),
        EXAMPLE.replacen("1,", "1", 1),
    ] {
        let Err(LoadError::Json(err)) = load_text(&broken) else {
            panic!("expected a JSON error");
        };
        assert!(err.line().is_some());
    }
}

#[test]
fn paths_out_of_the_folder_are_refused() {
    let dir = TestDir::new();
    let folder = dir.project();
    let good = "\"path\": \"media/PXL_20261130_101500.mp4\"";
    assert!(EXAMPLE.contains(good));
    for bad in [
        "../x.mp4",
        "media/../../x",
        "/etc/passwd",
        "",
        "media//x",
        "./x",
        "media/",
        "a\0b",
    ] {
        let json = serde_json::to_string(bad).unwrap();
        let text = EXAMPLE.replace(good, &format!("\"path\": {json}"));
        let err = load_text(&text).unwrap_err();
        assert!(
            matches!(err, LoadError::UnsafePath { .. }),
            "{bad:?}: {err}"
        );
        assert!(folder.resolve(&RelPath::new(bad)).is_err(), "{bad:?}");
    }
    assert_eq!(
        folder.resolve(&RelPath::new("media/a..b.mp4")).unwrap(),
        folder.media_dir().join("a..b.mp4")
    );
}

#[test]
fn a_file_that_breaks_a_model_rule_is_refused() {
    let text = EXAMPLE.replacen("\"start\": \"5\"", "\"start\": \"1\"", 1);
    assert!(matches!(load_text(&text), Err(LoadError::Invalid(_))));
}

#[test]
fn rounded_times_are_reported() {
    let text = EXAMPLE.replacen("\"14.957\"", "\"1000/11\"", 1);
    let (_, report) = load_text(&text).unwrap();
    assert_eq!(report.rounding.len(), 1);
}

#[test]
fn outside_edits_are_noticed_by_content() {
    let dir = TestDir::new();
    let folder = dir.project();
    let stamp = load(&folder).unwrap().1.stamp;
    let file = folder.project_file();
    let state = || folder.check_project_file(&stamp).unwrap();
    assert_eq!(state(), ProjectFileState::Unchanged);

    // Same content, new time: not an edit.
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, &text).unwrap();
    assert_eq!(state(), ProjectFileState::Unchanged);

    // Same size, same time, other content: an edit.
    fs::write(&file, text.replace("cat meme", "dog meme")).unwrap();
    File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(stamp.modified.unwrap())
        .unwrap();
    assert!(matches!(state(), ProjectFileState::Changed(now) if now.size == stamp.size));

    fs::remove_file(&file).unwrap();
    assert_eq!(state(), ProjectFileState::Missing);
}

#[test]
fn a_failed_save_says_that_the_old_file_is_untouched() {
    let dir = TestDir::new();
    let folder = dir.project();
    let old = fs::read(folder.project_file()).unwrap();
    fs::create_dir(folder.path().join("project.ctso.json.tmp")).unwrap();
    let err = folder.write_project(b"new").unwrap_err();
    assert_eq!(err.written, None);
    assert_eq!(fs::read(folder.project_file()).unwrap(), old);
}

#[test]
fn saving_into_a_moved_folder_fails_instead_of_recreating_it() {
    let dir = TestDir::new();
    let folder = dir.project();
    fs::rename(folder.path(), dir.0.join("moved")).unwrap();
    assert!(folder.write_project(b"x").is_err());
    assert!(folder.write_session(&SessionState::default()).is_err());
    assert!(folder.write_backup(b"x", SystemTime::now()).is_err());
    assert!(!folder.path().exists());
}

// --- Session state ----------------------------------------------------------------------------------------

#[test]
fn session_state_round_trips_and_falls_back_to_defaults() {
    let dir = TestDir::new();
    let folder = dir.project();
    let file = folder.cache_dir().join("session.json");
    assert_eq!(folder.read_session(), SessionState::default());

    let session = SessionState {
        playhead: serde_json::from_str("\"2.5\"").unwrap(),
        zoom: Some(120.5),
        scroll: serde_json::from_str("\"1\"").unwrap(),
        preview_original: true,
        import_mode: Some(ImportMode::Link),
        fit_mb: Some(8),
    };
    folder.write_session(&session).unwrap();
    assert_eq!(folder.read_session(), session);

    // The whole cache may be deleted while the project is open.
    fs::remove_dir_all(folder.cache_dir()).unwrap();
    assert_eq!(folder.read_session(), SessionState::default());
    folder.write_session(&session).unwrap();
    assert_eq!(folder.read_session(), session);

    for broken in ["", "{", "[]", r#"{"zoom":"big"}"#] {
        fs::write(&file, broken).unwrap();
        assert_eq!(folder.read_session(), SessionState::default(), "{broken}");
    }
    fs::write(&file, r#"{"playhead":"-1","zoom":0,"fit_mb":8,"future":1}"#).unwrap();
    let read = folder.read_session();
    assert_eq!((read.playhead, read.zoom), (Time::default(), None));
    assert_eq!(read.fit_mb, Some(8));
}

// --- Backups ----------------------------------------------------------------------------------------------

#[test]
fn pruning_keeps_the_newest_and_everything_foreign() {
    let dir = TestDir::new();
    let folder = dir.project();
    let backups = folder.path().join("backups");
    fs::write(backups.join("project.before-party.ctso.json"), b"mine").unwrap();
    let old = "project.v1.2020-01-01T00-00-00-000Z.ctso.json";
    fs::write(backups.join(old), b"migration").unwrap();

    let start = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    for i in 0..5u8 {
        let time = start + Duration::from_secs(600 * u64::from(i));
        assert_eq!(folder.write_backup(&[i], time).unwrap().time, time);
    }
    let list = folder.list_backups().unwrap();
    assert_eq!(list.len(), 5);
    let deleted = folder.prune_backups(2).unwrap();
    assert_eq!(deleted.len(), 3);
    let left: Vec<Vec<u8>> = folder
        .list_backups()
        .unwrap()
        .iter()
        .map(|backup| fs::read(&backup.path).unwrap())
        .collect();
    assert_eq!(left, [[3], [4]]);
    assert_eq!(names_in(&backups).len(), 4);
    folder.prune_backups(0).unwrap();
    assert_eq!(folder.list_backups().unwrap().len(), 1);
}

#[test]
fn a_backup_never_replaces_another_even_if_the_clock_jumps_back() {
    let dir = TestDir::new();
    let folder = dir.project();
    let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    folder.write_backup(b"1", now).unwrap();
    folder.write_backup(b"2", now).unwrap();
    folder
        .write_backup(b"3", now - Duration::from_secs(3600))
        .unwrap();
    let contents: Vec<Vec<u8>> = folder
        .list_backups()
        .unwrap()
        .iter()
        .map(|backup| fs::read(&backup.path).unwrap())
        .collect();
    assert_eq!(contents, [b"1", b"2", b"3"]);
}

// --- Fingerprints and media checks ------------------------------------------------------------------------

#[test]
fn the_fingerprint_covers_size_start_and_end() {
    const MIB: usize = 1024 * 1024;
    let dir = TestDir::new();
    let mut data = vec![7u8; 3 * MIB];
    let of = |data: &[u8]| fingerprint(&dir.file("f", data)).unwrap();
    let base = of(&data);
    assert_eq!(base.size, 3 * MIB as u64);

    // The documented recipe; changing it would make every existing project's media look "changed".
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(3 * MIB as u64).to_le_bytes());
    hasher.update(&data[..MIB]);
    hasher.update(&data[2 * MIB..]);
    assert_eq!(base.quick_hash.as_bytes(), hasher.finalize().as_bytes());

    for (position, noticed) in [
        (0, true),
        (MIB - 1, true),
        (MIB, false),
        (2 * MIB, true),
        (3 * MIB - 1, true),
    ] {
        data[position] = 8;
        assert_eq!(of(&data) != base, noticed, "byte {position}");
        data[position] = 7;
    }
    assert_eq!(of(b"").size, 0);
    assert_ne!(of(b"a"), of(b"b"));
    assert!(fingerprint(&dir.0).is_err());
    assert!(fingerprint(&dir.0.join("missing")).is_err());
}

#[test]
fn media_states() {
    let dir = TestDir::new();
    let folder = dir.project();
    let original = dir.file("orig.mp4", b"original");
    let print = fingerprint(&original).unwrap();
    let ids = &mut SequentialIds::new();
    let from = Some(original.to_str().unwrap().to_owned());

    let ok = media(ids, "media/ok.mp4", print.clone());
    let mut changed_size = media(ids, "media/size.mp4", print.clone());
    changed_size.imported_from = from.clone(); // must not count as pending: something else is there
    let changed_content = media(ids, "media/content.mp4", print.clone());
    let missing = media(ids, "media/missing.mp4", print.clone());
    let mut pending = media(ids, "media/pending.mp4", print.clone());
    pending.imported_from = from.clone();
    let mut other = media(
        ids,
        "media/other.mp4",
        fingerprint(&dir.file("o", b"o")).unwrap(),
    );
    other.imported_from = from;
    let mut lapse = media(ids, "media/lapse", print);
    lapse.kind = MediaKind::ImageSequence {
        frame_rate: serde_json::from_str("\"30\"").unwrap(),
        count: 2,
    };
    fs::create_dir(folder.media_dir().join("lapse")).unwrap();
    fs::write(folder.media_dir().join("ok.mp4"), b"original").unwrap();
    fs::write(folder.media_dir().join("size.mp4"), b"longer than before").unwrap();
    fs::write(folder.media_dir().join("content.mp4"), b"0riginal").unwrap();

    let expected = [
        (ok, MediaState::Ok),
        (changed_size, MediaState::Changed),
        (changed_content, MediaState::Changed),
        (missing, MediaState::Missing),
        (pending, MediaState::PendingImport),
        (other, MediaState::Missing),
        (lapse, MediaState::Ok),
    ];
    let mut project = Project::new("p");
    let mut states = Vec::new();
    for (item, state) in expected {
        states.push((item.id, state));
        project.media.insert(item.id, item);
    }
    assert_eq!(check_media(&project, &folder), states);
}

// --- Importing --------------------------------------------------------------------------------------------

#[test]
fn planned_names_avoid_the_disk_and_promised_names() {
    let dir = TestDir::new();
    let folder = dir.project();
    let mut taken = BTreeSet::new();
    let original = Path::new("/somewhere/clip.mp4");
    let plan = |taken: &BTreeSet<RelPath>| plan_media_name(&folder, taken, original).unwrap();
    assert_eq!(plan(&taken).as_str(), "media/clip.mp4");
    fs::write(folder.media_dir().join("clip.mp4"), b"x").unwrap();
    assert_eq!(plan(&taken).as_str(), "media/clip (2).mp4");
    // Still waiting for the copy/link answer, so not on disk.
    taken.insert(RelPath::new("media/clip (2).mp4"));
    assert_eq!(plan(&taken).as_str(), "media/clip (3).mp4");
    symlink("/nowhere", folder.media_dir().join("clip (3).mp4")).unwrap();
    assert_eq!(plan(&taken).as_str(), "media/clip (4).mp4");
}

#[test]
fn copying_reports_progress_and_keeps_the_content() {
    let dir = TestDir::new();
    let data: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
    let src = dir.file("src", &data);
    fs::set_permissions(&src, fs::Permissions::from_mode(0o400)).unwrap();
    let dest = dir.0.join("dest");
    let mut seen = Vec::new();
    copy_into(&src, &dest, |n| seen.push(n), &AtomicBool::new(false)).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(seen.is_sorted() && seen.len() > 1);
    assert_eq!(seen.last(), Some(&700_000));
    assert_eq!(fs::metadata(&dest).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&dest).unwrap().nlink(), 1);
    assert_eq!(names_in(&dir.0), ["dest", "src"]);
}

#[test]
fn a_cancelled_copy_leaves_nothing_behind() {
    let dir = TestDir::new();
    let src = dir.file("src", &vec![1; 2_000_000]);
    let dest = dir.0.join("dest");
    let cancel = AtomicBool::new(false);
    let mut temp_existed = false;
    let result = copy_into(
        &src,
        &dest,
        |_| {
            temp_existed = names_in(&dir.0).len() == 2 && !dest.exists();
            cancel.store(true, Ordering::Relaxed);
        },
        &cancel,
    );
    assert!(matches!(result, Err(ImportError::Cancelled)));
    assert!(temp_existed);
    assert_eq!(names_in(&dir.0), ["src"]);
}

#[test]
fn imports_never_replace_a_file() {
    let dir = TestDir::new();
    let src = dir.file("src", b"new");
    let dest = dir.file("dest", b"old");
    let exists = |result| matches!(result, Err(ImportError::DestinationExists(_)));
    assert!(exists(copy(&src, &dest)));
    assert!(exists(hard_link_into(&src, &dest)));
    assert!(exists(copy(&src, &src)));
    assert_eq!(fs::read(&dest).unwrap(), b"old");

    // The file appears while the copy is running.
    let late = dir.0.join("late");
    let result = copy_into(
        &src,
        &late,
        |_| fs::write(&late, b"theirs").unwrap(),
        &AtomicBool::new(false),
    );
    assert!(exists(result));
    assert_eq!(fs::read(&late).unwrap(), b"theirs");
    assert_eq!(names_in(&dir.0), ["dest", "late", "src"]);
}

#[test]
fn a_source_that_grows_during_the_copy_is_refused() {
    let dir = TestDir::new();
    let src = dir.file("src", b"start");
    let mut writer = File::options().append(true).open(&src).unwrap();
    let mut once = true;
    let result = copy_into(
        &src,
        &dir.0.join("dest"),
        |_| {
            if std::mem::take(&mut once) {
                writer.write_all(b" more").unwrap();
            }
        },
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(ImportError::SourceChanged(_))));
    assert_eq!(names_in(&dir.0), ["src"]);
}

#[test]
fn another_running_copy_is_not_disturbed() {
    let dir = TestDir::new();
    let src = dir.file("src", b"x");
    let temp = dir.file("dest.cts-copy.tmp", b"half");
    assert!(copy(&src, &dir.0.join("dest")).is_err());
    assert_eq!(fs::read(temp).unwrap(), b"half");
}

#[test]
fn linking_shares_the_data_and_resolves_symlinks() {
    let dir = TestDir::new();
    let src = dir.file("src", b"data");
    let link = dir.0.join("symlink");
    symlink(&src, &link).unwrap();
    let dest = dir.0.join("dest");
    assert!(same_filesystem(&src, &dir.0));
    hard_link_into(&link, &dest).unwrap();
    assert!(fs::symlink_metadata(&dest).unwrap().is_file());
    assert_eq!(
        fs::metadata(&dest).unwrap().ino(),
        fs::metadata(&src).unwrap().ino()
    );
    fs::remove_file(&src).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"data");
}

#[test]
fn folders_and_missing_files_are_not_imported() {
    let dir = TestDir::new();
    let dest = dir.0.join("dest");
    let sub = dir.0.join("sub");
    fs::create_dir(&sub).unwrap();
    assert!(matches!(copy(&sub, &dest), Err(ImportError::NotAFile(_))));
    assert!(matches!(
        hard_link_into(&sub, &dest),
        Err(ImportError::NotAFile(_))
    ));
    assert!(copy(&dir.0.join("no"), &dest).is_err());
    assert!(hard_link_into(&dir.0.join("no"), &dest).is_err());
    assert_eq!(names_in(&dir.0), ["sub"]);
}

#[test]
fn linking_across_filesystems_is_reported() {
    let dir = TestDir::new();
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() || same_filesystem(shm, &dir.0) {
        eprintln!("skipping: no second filesystem to test with");
        return;
    }
    let other = TestDir::inside(shm);
    let src = other.file("src", b"x");
    let dest = dir.0.join("dest");
    assert!(!same_filesystem(&src, &dir.0));
    assert!(matches!(
        hard_link_into(&src, &dest),
        Err(ImportError::OtherFilesystem)
    ));
    assert!(!dest.exists());
    copy(&src, &dest).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"x");
}
