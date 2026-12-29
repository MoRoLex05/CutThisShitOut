//! The project as a whole, and its JSON text (`project.ctso.json`, ADR 0004, section 2).

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use super::media::MediaSource;
use super::sequence::Sequence;
use super::{deserialize_unique, map_from_list};
use crate::id::{MediaId, SequenceId};

/// The marker in the `"format"` field that says "this JSON is a CutThisShitOut project".
pub const FILE_FORMAT: &str = "cutthisshitout-project";

/// The format version this build reads and writes. Every change to the file's shape bumps it (ADR 0004).
pub const FILE_VERSION: u32 = 1;

/// Written to the `"saved_by"` field: the program name and version, e.g. `"cutthisshitout 0.1.0"`.
pub const SAVED_BY: &str = concat!("cutthisshitout ", env!("CARGO_PKG_VERSION"));

/// Everything that goes into `project.ctso.json`, and everything that undo can change.
///
/// In memory, media and sequences are maps keyed by id. In the file they are lists: media sorted by path
/// (then id), sequences sorted by id. Each map key must equal the id inside its value; only the value's id is
/// written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(into = "ProjectFile", from = "ProjectFile")]
pub struct Project {
    /// The project's name, shown in the app. Independent of the folder name.
    pub name: String,
    /// Every imported media item.
    pub media: BTreeMap<MediaId, MediaSource>,
    /// The timelines. Exactly one for now (owner decision); a map so that more are possible later.
    pub sequences: BTreeMap<SequenceId, Sequence>,
}

impl Project {
    /// An empty project: no media, no sequences.
    pub fn new(name: impl Into<String>) -> Project {
        Project {
            name: name.into(),
            media: BTreeMap::new(),
            sequences: BTreeMap::new(),
        }
    }

    /// The timeline. `None` before the first clip was added.
    pub fn sequence(&self) -> Option<&Sequence> {
        self.sequences.values().next()
    }

    pub fn sequence_mut(&mut self) -> Option<&mut Sequence> {
        self.sequences.values_mut().next()
    }

    /// The text of `project.ctso.json`: pretty-printed JSON with two-space indent and a trailing newline. The
    /// same project always gives the same text.
    ///
    /// Fails if something cannot be read back: a number that is NaN or infinite (JSON cannot store it), or a
    /// speed or time base that is not greater than 0.
    pub fn to_json_string(&self) -> Result<String, ProjectJsonError> {
        let mut text = serde_json::to_string_pretty(self).map_err(ProjectJsonError::Write)?;
        text.push('\n');
        Ok(text)
    }

    /// Reads a project from the text of `project.ctso.json`, in the current format version.
    ///
    /// The error names the line and column of the problem. Times that are not a whole number of ticks are
    /// rounded; wrap the call in [`crate::time::collect_rounding_warnings`] to get the warnings. This does
    /// not validate the project (overlaps, references) and does not migrate older versions.
    ///
    /// Migrations work on an untyped `serde_json::Value` and then convert it with `serde_json::from_value`.
    /// That path accepts the same files and gives the same `Project`, but its errors carry **no line
    /// numbers**: a `Value` no longer knows where in the text it came from. When no migration was needed,
    /// read the text with this function instead, so the user gets the line number.
    pub fn from_json_str(text: &str) -> Result<Project, ProjectJsonError> {
        serde_json::from_str(text).map_err(ProjectJsonError::Read)
    }
}

/// Reading or writing the project JSON failed.
#[derive(Debug, thiserror::Error)]
pub enum ProjectJsonError {
    /// The text is not a valid project file: broken JSON, an unknown or missing field, a wrong value, two
    /// items with the same id, or another format version. The message ends with the line and column.
    #[error("the project file is not valid: {0}")]
    Read(serde_json::Error),
    /// The project could not be turned into JSON (a number is NaN or infinite, or a speed or time base is not
    /// greater than 0).
    #[error("the project could not be written: {0}")]
    Write(serde_json::Error),
}

impl ProjectJsonError {
    /// The line (starting at 1) where reading failed, if known.
    pub fn line(&self) -> Option<usize> {
        match self {
            ProjectJsonError::Read(error) if error.line() > 0 => Some(error.line()),
            _ => None,
        }
    }

    /// The column (starting at 1) where reading failed, if known.
    pub fn column(&self) -> Option<usize> {
        match self {
            ProjectJsonError::Read(error) if error.line() > 0 => Some(error.column()),
            _ => None,
        }
    }
}

/// The shape of a [`Project`] in the file. Serde reads and writes this struct, and the `From` conversions
/// below turn it into a `Project` and back. `format` and `version` come first (ADR 0004, section 3).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectFile {
    format: FormatMarker,
    version: CurrentVersion,
    /// Which program wrote the file. Information only: read but not kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_by: Option<String>,
    name: String,
    #[serde(deserialize_with = "deserialize_unique")]
    media: Vec<MediaSource>,
    #[serde(deserialize_with = "deserialize_unique")]
    sequences: Vec<Sequence>,
}

/// The `"format"` field. Its only value is [`FILE_FORMAT`]; any other text is refused.
#[derive(Serialize, Deserialize)]
enum FormatMarker {
    #[serde(rename = "cutthisshitout-project")]
    CutThisShitOutProject,
}

/// The `"version"` field. Writes [`FILE_VERSION`] and refuses to read any other number. Older files are
/// migrated before they get here (ADR 0004, section 3).
struct CurrentVersion;

impl Serialize for CurrentVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(FILE_VERSION)
    }
}

impl<'de> Deserialize<'de> for CurrentVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<CurrentVersion, D::Error> {
        let version = u32::deserialize(deserializer)?;
        if version == FILE_VERSION {
            Ok(CurrentVersion)
        } else {
            Err(de::Error::custom(format!(
                "format version {version} is not supported here; this code reads version {FILE_VERSION}"
            )))
        }
    }
}

impl From<Project> for ProjectFile {
    fn from(project: Project) -> ProjectFile {
        let mut media: Vec<MediaSource> = project.media.into_values().collect();
        media.sort_by(|a, b| a.path.cmp(&b.path).then(a.id.cmp(&b.id)));
        ProjectFile {
            format: FormatMarker::CutThisShitOutProject,
            version: CurrentVersion,
            saved_by: Some(SAVED_BY.to_owned()),
            name: project.name,
            media,
            sequences: project.sequences.into_values().collect(),
        }
    }
}

impl From<ProjectFile> for Project {
    fn from(file: ProjectFile) -> Project {
        Project {
            name: file.name,
            media: map_from_list(file.media),
            sequences: map_from_list(file.sequences),
        }
    }
}
