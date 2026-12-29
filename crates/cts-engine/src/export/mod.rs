//! Export to MP4 and GIF (ADR 0002, "Export").
//!
//! [`export_job`] checks a request and gives a job for the heavy lane. The job renders the timeline with
//! [`render_frame`](crate::render::render_frame), the function behind the preview, always from the original
//! files, and pipes the pictures into the `ffmpeg` program. Sound goes through the shared mixer into a
//! temporary WAV file.
//!
//! Everything unfinished lives in one temporary folder inside the output folder. It is deleted however the job
//! ends, and a file only gets its real name when it is complete, without ever replacing another one. Media
//! that can't be read makes the export fail; nothing is silently left out.

mod audio;
mod colour;
mod ffmpeg_cli;
mod gif;
mod mp4;
mod naming;
mod preset;
mod queue;
mod size_target;
mod source;

pub use naming::output_path;
pub use preset::Preset;
pub use queue::{ExportOptions, ExportRefusal, ExportRequest, export_job, export_job_with};

use crate::jobs::{HeavyOutput, JobContext, JobError};
use source::{Plan, Renderer, SizeLimit, clock_text};

/// The whole export, on the heavy lane's thread.
fn run(plan: &Plan, context: &JobContext) -> Result<HeavyOutput, JobError> {
    let write_error = |err| ffmpeg_cli::write_error(&err);
    let work = naming::WorkDir::create(&plan.out_dir).map_err(write_error)?;
    let renderer = Renderer::new(plan, context, context.shared_cancel_flag());
    let (file, summary) = if plan.preset.is_gif() {
        gif::export(plan, context, &work, renderer)?
    } else {
        let mut encoder = mp4::Mp4Encoder::new(plan, context, &work, renderer)?;
        match plan.limit {
            Some(limit) => encoder.export_within(limit)?,
            None => encoder.export()?,
        }
    };
    ffmpeg_cli::check_cancel(context)?;
    let path = naming::publish(&file, &plan.out_dir, &plan.project_name, plan.preset)
        .map_err(write_error)?;
    drop(work);
    context.progress(1.0);
    Ok(HeavyOutput {
        file: Some(path),
        summary: Some(summary),
    })
}

/// Even the lowest settings gave a file over the limit.
fn impossible(plan: &Plan, limit: SizeLimit) -> JobError {
    let (what, advice) = if plan.preset.is_gif() {
        ("GIF", "shortening it or exporting MP4")
    } else {
        ("video", "shortening it or a higher limit")
    };
    JobError::Failed(format!(
        "Can't fit {} of {what} under {} MB; try {advice}",
        // "0:00 of video" would look wrong.
        clock_text(plan.seconds().max(1.0)),
        limit.mb
    ))
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}
