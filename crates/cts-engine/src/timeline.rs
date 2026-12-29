//! The immutable view of the project that playback, audio and export work on (ADR 0003).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use cts_core::id::MediaId;
use cts_core::model::Project;

/// One revision of the project, plus where its media files are right now. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Timeline {
    pub project: Arc<Project>,
    /// Goes up with every change of the project.
    pub revision: u64,
    /// Resolved by the app. Media without an entry is missing: draw a placeholder, play silence.
    pub media_paths: Arc<HashMap<MediaId, PathBuf>>,
    /// The project's cache folder. Frame indexes are read from there instead of from the whole media file, and
    /// put there when missing. `None`: without a cache.
    pub cache_dir: Option<PathBuf>,
}

impl Timeline {
    /// An empty project, no media and no cache: what the engine has before the app gives it a project.
    pub fn empty() -> Timeline {
        Timeline {
            project: Arc::new(Project::new("")),
            revision: 0,
            media_paths: Arc::default(),
            cache_dir: None,
        }
    }
}
