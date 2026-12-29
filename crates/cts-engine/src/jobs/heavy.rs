//! The heavy lane: long work such as export, one job at a time. The work itself comes from the caller.

use std::path::PathBuf;

use super::{JobContext, JobError, JobResult};

/// The body of a heavy job. See [`Job::heavy`](super::Job::heavy) for what it must do on cancel.
pub type HeavyWork = Box<dyn FnOnce(&JobContext) -> Result<HeavyOutput, JobError> + Send>;

/// What a heavy job made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeavyOutput {
    /// The finished file, if the job writes one.
    pub file: Option<PathBuf>,
    /// A line for the user, such as "fit 8 MB: 720p, 2 attempts".
    pub summary: Option<String>,
}

pub(super) fn run(context: &JobContext, work: HeavyWork) -> Result<JobResult, JobError> {
    // Cancelled between leaving the queue and starting.
    context.check_cancel()?;
    work(context).map(JobResult::Heavy)
}
