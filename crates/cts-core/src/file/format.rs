//! Turning a project into file bytes and back: version check, migrations, path safety and validation.

use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

use super::folder::{FileStamp, ProjectFolder};
use super::migrate::{MIGRATIONS, MigrationError, Migrations};
use crate::model::{FILE_FORMAT, Project, ProjectJsonError, RelPath};
use crate::time::{RoundingWarning, collect_rounding_warnings};
use crate::validate::ValidationError;

/// The exact bytes of `project.ctso.json` for this project. The same project always gives the same bytes,
/// ending with a newline.
pub fn save_bytes(project: &Project) -> Result<Vec<u8>, ProjectJsonError> {
    project.to_json_string().map(String::into_bytes)
}

/// What happened while loading, for notices in the UI and for the saver.
#[derive(Clone, Debug)]
pub struct LoadReport {
    /// The file as it was read. The saver compares against this before its first write.
    pub stamp: FileStamp,
    /// Set if the file had an older format version. It is upgraded in memory only, until the next save.
    pub migrated_from: Option<u32>,
    /// The copy of the old file made before migrating.
    pub migration_backup: Option<PathBuf>,
    /// Times in the file that had to be rounded to whole ticks.
    pub rounding: Vec<RoundingWarning>,
}

/// Why a project file could not be loaded. Loading never changes the project file.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("the project file could not be read: {0}")]
    Io(#[from] io::Error),
    #[error("this file is not a CutThisShitOut project")]
    NotAProject,
    #[error(
        "made with a newer CutThisShitOut, format version {found}; this app reads up to {supported}"
    )]
    NewerVersion { found: u64, supported: u32 },
    #[error("format version {found} is not known to this app")]
    UnknownVersion { found: u64 },
    #[error("the old project file could not be backed up before upgrading it: {0}")]
    MigrationBackup(io::Error),
    #[error("upgrading the project file from format version {from} failed: {source}")]
    Migration { from: u32, source: MigrationError },
    #[error(transparent)]
    Json(#[from] ProjectJsonError),
    #[error("the media path {path:?} is not allowed: {source}")]
    UnsafePath { path: String, source: PathError },
    #[error("the project file breaks {} rule(s): {}", .0.len(), join(.0))]
    Invalid(Vec<ValidationError>),
}

fn join(errors: &[ValidationError]) -> String {
    let texts: Vec<String> = errors.iter().map(ToString::to_string).collect();
    texts.join("; ")
}

/// Loads the project file of an open project. Can be called again to reload it.
///
/// An older file is first copied to `backups/`, then upgraded in memory.
pub fn load(folder: &ProjectFolder) -> Result<(Project, LoadReport), LoadError> {
    load_with(folder, &MIGRATIONS)
}

fn load_with(
    folder: &ProjectFolder,
    migrations: &Migrations,
) -> Result<(Project, LoadReport), LoadError> {
    let (bytes, stamp) = folder.read_project()?;
    let mut file: Value = serde_json::from_slice(&bytes).map_err(ProjectJsonError::Read)?;

    if file.get("format").and_then(Value::as_str) != Some(FILE_FORMAT) {
        return Err(LoadError::NotAProject);
    }
    let found = file
        .get("version")
        .and_then(Value::as_u64)
        .ok_or(LoadError::NotAProject)?;
    let supported = migrations.newest();
    if found > u64::from(supported) {
        return Err(LoadError::NewerVersion { found, supported });
    }
    let version = u32::try_from(found)
        .ok()
        .filter(|version| *version >= migrations.oldest)
        .ok_or(LoadError::UnknownVersion { found })?;

    let mut report = LoadReport {
        stamp,
        migrated_from: None,
        migration_backup: None,
        rounding: Vec::new(),
    };
    let (project, rounding) = if version == supported {
        // From the bytes instead of `file`, so that errors have line numbers.
        collect_rounding_warnings(|| serde_json::from_slice::<Project>(&bytes))
    } else {
        let backup = folder
            .write_migration_backup(&bytes, version, SystemTime::now())
            .map_err(LoadError::MigrationBackup)?;
        report.migrated_from = Some(version);
        report.migration_backup = Some(backup);
        migrations
            .run(&mut file, version)
            .map_err(|(from, source)| LoadError::Migration { from, source })?;
        collect_rounding_warnings(|| serde_json::from_value::<Project>(file))
    };
    let project = project.map_err(ProjectJsonError::Read)?;
    report.rounding = rounding;

    for media in project.media.values() {
        check_rel_path(&media.path).map_err(|source| LoadError::UnsafePath {
            path: media.path.as_str().to_owned(),
            source,
        })?;
    }
    project.validate().map_err(LoadError::Invalid)?;
    Ok((project, report))
}

/// Why a path in the project file is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("it is empty")]
    Empty,
    #[error("it must be relative to the project folder")]
    Absolute,
    #[error("it must not contain empty, \".\" or \"..\" parts")]
    BadPart,
    #[error("it contains a NUL character")]
    Nul,
}

/// Checks that a path stays inside the project folder: relative, and every part a plain name.
pub fn check_rel_path(path: &RelPath) -> Result<(), PathError> {
    let text = path.as_str();
    if text.is_empty() {
        Err(PathError::Empty)
    } else if text.starts_with('/') {
        Err(PathError::Absolute)
    } else if text.contains('\0') {
        Err(PathError::Nul)
    } else if text.split('/').any(|part| matches!(part, "" | "." | "..")) {
        Err(PathError::BadPart)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::PROJECT_FILE;
    use std::fs;

    /// The fake version 0 called the project's name "title".
    fn v0_to_v1(file: &mut Value) -> Result<(), MigrationError> {
        let fields = file
            .as_object_mut()
            .ok_or_else(|| MigrationError("not an object".to_owned()))?;
        let title = fields
            .remove("title")
            .ok_or_else(|| MigrationError("no title".to_owned()))?;
        fields.insert("name".to_owned(), title);
        Ok(())
    }

    const FAKE: Migrations = Migrations {
        oldest: 0,
        steps: &[v0_to_v1],
    };

    struct TestDir(PathBuf);
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn project_with(label: &str, text: &str) -> (TestDir, ProjectFolder) {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cts-core-format-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        let folder = ProjectFolder::create(&dir, "p").unwrap();
        fs::write(folder.path().join(PROJECT_FILE), text).unwrap();
        (TestDir(dir), folder)
    }

    const V0: &str = r#"{"format":"cutthisshitout-project","version":0,"title":"old","media":[],"sequences":[]}"#;

    #[test]
    fn migration_backs_up_the_old_file_first() {
        let (_dir, folder) = project_with("ok", V0);
        let (project, report) = load_with(&folder, &FAKE).unwrap();
        assert_eq!(project.name, "old");
        assert_eq!(report.migrated_from, Some(0));
        let backup = report.migration_backup.unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), V0);
        let name = backup.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("project.v0.") && name.ends_with(".ctso.json"));
        // Only upgraded in memory.
        assert_eq!(
            fs::read_to_string(folder.path().join(PROJECT_FILE)).unwrap(),
            V0
        );

        // Loading again without a save in between doesn't pile up identical backups.
        let (_, again) = load_with(&folder, &FAKE).unwrap();
        assert_eq!(again.migration_backup, Some(backup));
        // Migration backups are never rotated away.
        assert!(folder.prune_backups(1).unwrap().is_empty());
        assert_eq!(
            fs::read_dir(folder.path().join("backups")).unwrap().count(),
            1
        );
    }

    #[test]
    fn failed_migration_still_leaves_a_backup() {
        let text = r#"{"format":"cutthisshitout-project","version":0}"#;
        let (_dir, folder) = project_with("fail", text);
        let err = load_with(&folder, &FAKE).unwrap_err();
        assert!(matches!(err, LoadError::Migration { from: 0, .. }), "{err}");
        assert_eq!(
            fs::read_dir(folder.path().join("backups")).unwrap().count(),
            1
        );
    }

    #[test]
    fn no_migration_without_a_backup() {
        let (_dir, folder) = project_with("nobackup", V0);
        let backups = folder.path().join("backups");
        fs::remove_dir(&backups).unwrap();
        fs::write(&backups, b"a file in the way").unwrap();
        let err = load_with(&folder, &FAKE).unwrap_err();
        assert!(matches!(err, LoadError::MigrationBackup(_)), "{err}");
    }

    #[test]
    fn version_before_the_chain_is_refused() {
        let (_dir, folder) = project_with("v0", V0);
        let err = load(&folder).unwrap_err();
        assert!(matches!(err, LoadError::UnknownVersion { found: 0 }));
    }
}
