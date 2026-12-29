//! The I/O lane: copies into the project's `media/` folder.

use std::fs;
use std::path::{Path, PathBuf};

use cts_core::file::{ImportError, copy_into};

use super::{JobContext, JobError, JobResult};

pub(super) fn copy(
    context: &JobContext,
    source: &Path,
    dest: PathBuf,
) -> Result<JobResult, JobError> {
    let failed = |err: &dyn std::fmt::Display| {
        JobError::Failed(format!("cannot copy {}: {err}", source.display()))
    };
    context.progress(0.0);
    let total = fs::metadata(source)
        .map_err(|err| failed(&err))?
        .len()
        .max(1);
    copy_into(
        source,
        &dest,
        // Never 1.0 here: the copy still has to be flushed to disk and renamed.
        |copied| context.progress((copied as f64 / total as f64).min(0.999) as f32),
        context.cancel_flag(),
    )
    .map_err(|err| match err {
        ImportError::Cancelled => JobError::Cancelled,
        err => failed(&err),
    })?;
    context.progress(1.0);
    Ok(JobResult::Copied(dest))
}
