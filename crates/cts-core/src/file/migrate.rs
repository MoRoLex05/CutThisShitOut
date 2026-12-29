//! Upgrading older project files, one version at a time (ADR 0004, section 3).

use serde_json::Value;

use crate::model::FILE_VERSION;

/// A migration step could not make sense of the file.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MigrationError(pub String);

/// Upgrades the untyped file by one version. The `"version"` field is updated by [`Migrations::run`].
pub(super) type Migration = fn(&mut Value) -> Result<(), MigrationError>;

/// A chain of migrations without holes: `steps[0]` upgrades version `oldest` to `oldest + 1`, and so on.
pub(super) struct Migrations {
    pub(super) oldest: u32,
    pub(super) steps: &'static [Migration],
}

/// The app's migrations. **Never edit an existing step**; add a new one, with a test fixture, whenever
/// [`FILE_VERSION`] goes up.
pub(super) const MIGRATIONS: Migrations = Migrations {
    oldest: 1,
    steps: &[],
};

// A version bump without its migration doesn't compile.
const _: () = assert!(MIGRATIONS.oldest as usize + MIGRATIONS.steps.len() == FILE_VERSION as usize);

impl Migrations {
    /// The version the chain ends at.
    pub(super) fn newest(&self) -> u32 {
        self.oldest + self.steps.len() as u32
    }

    /// Upgrades `file` from version `from` to [`newest`](Self::newest). `from` must be in range.
    /// On an error, returns the version whose upgrade failed as well.
    pub(super) fn run(&self, file: &mut Value, from: u32) -> Result<(), (u32, MigrationError)> {
        for version in from..self.newest() {
            self.steps[(version - self.oldest) as usize](file).map_err(|err| (version, err))?;
            match file.as_object_mut() {
                Some(fields) => fields.insert("version".to_owned(), Value::from(version + 1)),
                None => {
                    let err = MigrationError("the result is not a JSON object".to_owned());
                    return Err((version, err));
                }
            };
        }
        Ok(())
    }
}
