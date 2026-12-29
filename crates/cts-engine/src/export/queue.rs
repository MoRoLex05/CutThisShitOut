//! From a request to a job for the heavy lane, which runs exports one at a time in the order submitted.

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use cts_core::id::MediaId;
use cts_core::model::{ClipContent, Sequence};

use super::preset::Preset;
use super::source::{Plan, SizeLimit, enabled_clips, frame_count, is_audible, media_name};
use crate::jobs::Job;
use crate::timeline::Timeline;

/// One export.
#[derive(Clone, Debug)]
pub struct ExportRequest {
    /// The job keeps this snapshot, so later edits don't change its output.
    pub timeline: Timeline,
    /// Used for the file name.
    pub project_name: String,
    pub preset: Preset,
    /// The file must not be larger than this many MB of 1,000,000 bytes.
    pub fit_mb: Option<u32>,
    /// Created if missing.
    pub out_dir: PathBuf,
}

/// Why an export was not even started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportRefusal {
    /// No clip on an enabled track.
    EmptyTimeline,
    /// Files the export needs that are not there, with their names.
    MissingMedia(Vec<(MediaId, String)>),
}

impl fmt::Display for ExportRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportRefusal::EmptyTimeline => f.write_str("the timeline is empty"),
            ExportRefusal::MissingMedia(files) => {
                let names: Vec<&str> = files.iter().map(|(_, name)| name.as_str()).collect();
                write!(f, "missing media: {}", names.join(", "))
            }
        }
    }
}

impl std::error::Error for ExportRefusal {}

/// How to encode. The default is right for the app.
#[derive(Clone, Debug)]
pub struct ExportOptions {
    /// The `ffmpeg` program: a name to look up in `PATH`, or a path.
    pub ffmpeg: PathBuf,
    /// Don't try to encode on the GPU.
    pub software_encoder: bool,
}

impl Default for ExportOptions {
    fn default() -> ExportOptions {
        ExportOptions {
            ffmpeg: PathBuf::from("ffmpeg"),
            software_encoder: false,
        }
    }
}

/// Checks the request and makes a job for the heavy lane. Doesn't render or write anything yet; the only
/// thing it touches on disk is a look whether the media files are there.
pub fn export_job(request: ExportRequest) -> Result<Job, ExportRefusal> {
    export_job_with(request, ExportOptions::default())
}

/// [`export_job`] with other encoding options.
pub fn export_job_with(
    request: ExportRequest,
    options: ExportOptions,
) -> Result<Job, ExportRefusal> {
    let plan = plan(request, options)?;
    Ok(Job::heavy(move |context| super::run(&plan, context)))
}

fn plan(request: ExportRequest, options: ExportOptions) -> Result<Plan, ExportRefusal> {
    let ExportRequest {
        timeline,
        project_name,
        preset,
        fit_mb,
        out_dir,
    } = request;
    let project = Arc::clone(&timeline.project);
    let sequence = project
        .sequences
        .values()
        .next()
        .ok_or(ExportRefusal::EmptyTimeline)?;
    let rate = preset.frame_rate(sequence.settings.frame_rate);
    // An end beyond the largest time can't come out of the editor.
    let frames = frame_count(sequence, rate).unwrap_or(0);
    if frames < 1 {
        return Err(ExportRefusal::EmptyTimeline);
    }
    let missing = missing_media(&timeline, sequence, preset);
    if !missing.is_empty() {
        return Err(ExportRefusal::MissingMedia(missing));
    }
    Ok(Plan {
        size: preset.size((sequence.settings.width, sequence.settings.height)),
        has_audio: !preset.is_gif() && enabled_clips(sequence).any(is_audible),
        limit: fit_mb.map(|mb| SizeLimit { mb }),
        timeline,
        project_name,
        preset,
        out_dir,
        options,
        rate,
        frames,
    })
}

/// The media that would be seen or heard, but isn't there. In the order of its first use, each file once.
fn missing_media(
    timeline: &Timeline,
    sequence: &Sequence,
    preset: Preset,
) -> Vec<(MediaId, String)> {
    let mut used: Vec<_> = enabled_clips(sequence)
        .filter_map(|clip| match clip.content {
            ClipContent::Visual { media, .. } => Some((clip.start, media)),
            ClipContent::Audio { media, .. } if !preset.is_gif() && is_audible(clip) => {
                Some((clip.start, media))
            }
            _ => None,
        })
        .collect();
    used.sort();
    let mut seen = HashSet::new();
    used.retain(|(_, media)| seen.insert(*media));
    used.into_iter()
        .map(|(_, media)| media)
        .filter(|media| {
            let path = timeline.media_paths.get(media);
            !path.is_some_and(|path| path.exists())
        })
        .map(|media| (media, media_name(timeline, media)))
        .collect()
}
