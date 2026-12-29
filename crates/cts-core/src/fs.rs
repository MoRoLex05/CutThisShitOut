//! Safe file saving (ADR 0004, section 4).
//!
//! [`atomic_write`] is the one helper for every file the app rewrites as a whole: the project file, backups,
//! the frame index, session state. A crash or power cut at any moment leaves either the complete old file or
//! the complete new file on disk, never a mix or a half-written file.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Suffix added to the file name for the temporary file, e.g. `project.ctso.json.tmp`.
pub const TEMP_SUFFIX: &str = ".tmp";

/// Replaces the file at `path` with `bytes`, all or nothing.
///
/// Steps:
/// 1. Remove a leftover `<name>.tmp` from an earlier, interrupted save, if there is one.
/// 2. Create a fresh `<name>.tmp` in the same folder (a rename is only atomic within one filesystem) and write
///    `bytes` into it.
/// 3. Give it the permission bits of the file it replaces, if that file exists.
/// 4. `sync_all` the temporary file, so its contents are really on the disk.
/// 5. Rename it over `path`. This swaps old for new in one step.
/// 6. Open the folder and `sync_all` it, so the rename itself survives a power cut.
///
/// **On failure in steps 2 to 5**, the temporary file is removed (best effort) and the old file at `path` is
/// left exactly as it was. The error is returned.
///
/// **On failure in step 6**, the new content is already in place under `path`, but the rename may not survive
/// a power cut yet. The error is still returned (with the same [`io::ErrorKind`]), so the caller can save
/// again later. Filesystems that cannot sync a folder at all (the error is `InvalidInput` or `Unsupported`)
/// are accepted silently, because there is nothing more we could do there.
///
/// Decisions worth knowing:
/// - **Permissions.** If `path` is an existing regular file, its permission bits (for example `0600`) are
///   copied to the new file, so a file the user made private stays private. Owner and group are not copied
///   (that needs extra privileges); the new file belongs to the user running the app. A new file gets the
///   usual default permissions (`0666` minus the umask).
/// - **Symbolic links and hard links are not followed.** If `path` is a symlink, the link itself is replaced
///   by a regular file and the file it pointed to stays untouched. A hard-linked `path` loses its link: other
///   names for the old file keep the old content.
/// - **Leftover temporary file.** A `<name>.tmp` left by a crash is not valid data (the real file is still the
///   complete previous version), so it is deleted first. It is removed rather than opened, so a symlink placed
///   there can never make us write somewhere else. A *folder* named `<name>.tmp` is not deleted; the save
///   fails instead.
/// - **Paths without a folder part** (`project.ctso.json`) are relative to the current directory, which is then
///   the folder that gets synced. Paths with no file name (`/`, `..`, `dir/`, `dir/.`, an empty path) are
///   rejected with `InvalidInput`.
/// - **One writer at a time.** This function does no locking. Two calls for the same `path` at the same time
///   share one temporary file name and can fail or remove each other's temporary file. Callers must make sure
///   that writes to one path are serialised (the app saves from a single background thread, ADR 0006).
///   The old file is never damaged either way; the worst case is a failed save.
/// - Very long file names can fail with "file name too long" because `.tmp` makes the name four bytes longer.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_path_for(path)?;
    let dir = folder_of(path);

    // Look at the old file before touching anything, so an error here changes nothing.
    let permissions = permissions_to_keep(path)?;

    remove_stale_temp(&tmp)?;

    // `create_new` fails if the name exists again (another writer, against the rules above). In that case the
    // file is not ours, so we must not remove it.
    let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;

    if let Err(err) = write_sync_rename(file, &tmp, path, bytes, permissions) {
        // Best effort: if removing fails too, the leftover is cleaned up by the next save.
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    sync_folder(dir).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!(
                "{} was replaced, but syncing its folder failed, so the change may not survive a power cut: {err}",
                path.display()
            ),
        )
    })
}

/// The temporary file name [`atomic_write`] uses for `path`: the same folder and file name plus `.tmp`
/// (`project.ctso.json` → `project.ctso.json.tmp`). Code that opens a project can use it to find and delete a
/// leftover from an interrupted save.
///
/// Fails with `InvalidInput` if `path` has no file name (`/`, `..`, `dir/`, `dir/.`, an empty path).
pub fn temp_path_for(path: &Path) -> io::Result<PathBuf> {
    let raw = path.as_os_str().as_encoded_bytes();
    // `Path::file_name` quietly ignores a trailing `/` or `/.`, but such a path names a folder, not a file.
    let names_a_folder = raw.ends_with(b"/") || raw.ends_with(b"/.") || raw == b".";
    let name = match path.file_name() {
        Some(name) if !names_a_folder => name,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "cannot write {:?}: the path does not end in a file name",
                    path
                ),
            ));
        }
    };
    let mut tmp_name = OsString::from(name);
    tmp_name.push(TEMP_SUFFIX);
    Ok(path.with_file_name(tmp_name))
}

/// The folder that holds `path`. A bare file name lives in the current directory.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Permission bits of the file being replaced, if it is an existing regular file.
fn permissions_to_keep(path: &Path) -> io::Result<Option<Permissions>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta.permissions())),
        // A symlink gets replaced by a regular file with default permissions. A folder makes the rename fail
        // later, after the temporary file has been cleaned up.
        Ok(_) => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Deletes a leftover temporary file (or symlink) from an interrupted save. A missing file is fine.
fn remove_stale_temp(tmp: &Path) -> io::Result<()> {
    match fs::remove_file(tmp) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Steps 2 to 5 of [`atomic_write`]. Any error here means the old file is untouched.
fn write_sync_rename(
    mut file: File,
    tmp: &Path,
    path: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
) -> io::Result<()> {
    if let Some(permissions) = permissions {
        // Before writing, so a private (e.g. 0600) file's content is never readable under looser default
        // permissions, not even for a moment. Done on the open file, so it can't affect anything else that
        // appears under the same name; the descriptor stays writable even if the mode is read-only.
        file.set_permissions(permissions)?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, path)
}

/// Makes a rename inside `dir` durable by syncing the folder itself.
pub(crate) fn sync_folder(dir: &Path) -> io::Result<()> {
    match File::open(dir)?.sync_all() {
        Ok(()) => Ok(()),
        // EINVAL / ENOTSUP / ENOSYS: this filesystem cannot sync folders. Nothing more can be done.
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A fresh, empty folder under the system temp directory, deleted again when dropped.
    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let name = format!(
                "cts-core-fs-test-{}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed),
                nanos
            );
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self { path }
        }

        fn join(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }

        /// Names of everything in the folder ending in `.tmp`.
        fn temp_files(&self) -> Vec<String> {
            fs::read_dir(&self.path)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(TEMP_SUFFIX))
                .collect()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            // A test may have made the folder read-only; make it writable again so it can be removed.
            let _ = fs::set_permissions(&self.path, Permissions::from_mode(0o755));
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn creates_a_new_file() {
        let dir = TestDir::new();
        let target = dir.join("project.ctso.json");
        atomic_write(&target, b"{}\n").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{}\n");
        assert!(dir.temp_files().is_empty());
    }

    #[test]
    fn replaces_existing_content_completely() {
        let dir = TestDir::new();
        let target = dir.join("project.ctso.json");
        fs::write(&target, b"a much longer old version of the file").unwrap();
        atomic_write(&target, b"new").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        atomic_write(&target, b"").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"");
        assert!(dir.temp_files().is_empty());
    }

    #[test]
    fn writes_large_content() {
        let dir = TestDir::new();
        let target = dir.join("big.bin");
        let data: Vec<u8> = (0..5 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        atomic_write(&target, &data).unwrap();
        assert_eq!(fs::read(&target).unwrap(), data);
    }

    #[test]
    fn handles_non_ascii_file_names() {
        let dir = TestDir::new();
        let target = dir.join("Katzen Mem é (2).ctso.json");
        atomic_write(&target, b"x").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"x");
        assert!(dir.temp_files().is_empty());
    }

    #[test]
    fn stale_temp_file_is_replaced_and_gone_afterwards() {
        let dir = TestDir::new();
        let target = dir.join("project.ctso.json");
        fs::write(&target, b"old").unwrap();
        // A crash left a longer, half-written temp file behind.
        fs::write(
            dir.join("project.ctso.json.tmp"),
            b"half-written garbage from a crash, longer",
        )
        .unwrap();
        atomic_write(&target, b"new").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(dir.temp_files().is_empty());
    }

    #[test]
    fn stale_temp_symlink_is_not_followed() {
        let dir = TestDir::new();
        let outside = dir.join("precious.txt");
        fs::write(&outside, b"precious").unwrap();
        symlink(&outside, dir.join("project.ctso.json.tmp")).unwrap();
        let target = dir.join("project.ctso.json");
        atomic_write(&target, b"new").unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"precious");
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(dir.temp_files().is_empty());
    }

    #[test]
    fn stale_temp_folder_fails_without_touching_anything() {
        let dir = TestDir::new();
        let target = dir.join("project.ctso.json");
        fs::write(&target, b"old").unwrap();
        let tmp_dir = dir.join("project.ctso.json.tmp");
        fs::create_dir(&tmp_dir).unwrap();
        fs::write(tmp_dir.join("inside"), b"keep").unwrap();
        assert!(atomic_write(&target, b"new").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read(tmp_dir.join("inside")).unwrap(), b"keep");
    }

    #[test]
    fn read_only_folder_leaves_old_file_untouched_and_no_temp_file() {
        let dir = TestDir::new();
        let target = dir.join("project.ctso.json");
        fs::write(&target, b"old").unwrap();
        fs::set_permissions(&dir.path, Permissions::from_mode(0o555)).unwrap();

        // Root (or a user with CAP_DAC_OVERRIDE) can write into a read-only folder, so the test means nothing.
        let probe = dir.join("probe");
        if fs::write(&probe, b"").is_ok() {
            let _ = fs::remove_file(&probe);
            eprintln!("skipping: this user can write into read-only folders (running as root?)");
            return;
        }

        let err = atomic_write(&target, b"new").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(dir.temp_files().is_empty());
    }

    #[test]
    fn failed_rename_removes_the_temp_file() {
        // The target is a folder, so writing the temp file works but the rename fails.
        let dir = TestDir::new();
        let target = dir.join("project.ctso.json");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inside"), b"keep").unwrap();
        assert!(atomic_write(&target, b"new").is_err());
        assert!(target.is_dir());
        assert_eq!(fs::read(target.join("inside")).unwrap(), b"keep");
        assert!(dir.temp_files().is_empty());
    }

    #[test]
    fn missing_folder_is_an_error() {
        let dir = TestDir::new();
        let target = dir.join("no-such-folder").join("project.ctso.json");
        let err = atomic_write(&target, b"new").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!dir.join("no-such-folder").exists());
    }

    #[test]
    fn keeps_permission_bits_of_the_old_file() {
        let dir = TestDir::new();
        let target = dir.join("private.json");
        for mode in [0o600, 0o640, 0o444] {
            // 0o444 comes last, because this setup write needs a writable file.
            fs::write(&target, b"old").unwrap();
            fs::set_permissions(&target, Permissions::from_mode(mode)).unwrap();
            atomic_write(&target, b"new").unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"new");
            assert_eq!(mode_of(&target), mode, "mode {mode:o} was not kept");
        }
    }

    #[test]
    fn symlink_target_is_replaced_not_followed() {
        let dir = TestDir::new();
        let real = dir.join("real.json");
        fs::write(&real, b"real").unwrap();
        let link = dir.join("project.ctso.json");
        symlink(&real, &link).unwrap();
        atomic_write(&link, b"new").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_file());
        assert_eq!(fs::read(&link).unwrap(), b"new");
        assert_eq!(fs::read(&real).unwrap(), b"real");
    }

    #[test]
    fn paths_without_a_file_name_are_rejected() {
        for bad in ["", "/", "..", ".", "some/dir/", "some/dir/.", "some/.."] {
            let err = atomic_write(Path::new(bad), b"x").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn temp_path_is_next_to_the_target() {
        assert_eq!(
            temp_path_for(Path::new("/a/b/project.ctso.json")).unwrap(),
            Path::new("/a/b/project.ctso.json.tmp")
        );
        assert_eq!(
            temp_path_for(Path::new("project.ctso.json")).unwrap(),
            Path::new("project.ctso.json.tmp")
        );
        assert_eq!(
            temp_path_for(Path::new("./x")).unwrap(),
            Path::new("./x.tmp")
        );
    }

    #[test]
    fn bare_file_name_syncs_the_current_folder() {
        assert_eq!(folder_of(Path::new("project.ctso.json")), Path::new("."));
        assert_eq!(folder_of(Path::new("./project.ctso.json")), Path::new("."));
        assert_eq!(
            folder_of(Path::new("/a/b/project.ctso.json")),
            Path::new("/a/b")
        );
        assert_eq!(folder_of(Path::new("/project.ctso.json")), Path::new("/"));
    }
}
