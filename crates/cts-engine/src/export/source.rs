//! What an export renders: length, size, frame grid, and the frames themselves.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use cts_core::id::MediaId;
use cts_core::model::{Clip, ClipContent, MediaKind, Sequence};
use cts_core::time::{FrameRate, Time, TimeError};
use cts_media::FrameFormat;
use cts_media::probe::ColourInfo;

use super::colour::{BT709, PixelFormat, Pixels, convert};
use super::preset::Preset;
use super::queue::ExportOptions;
use crate::jobs::{JobContext, JobError};
use crate::render::{Decoders, Frame, render_frame};
use crate::timeline::Timeline;

/// A checked request, ready to run.
pub(super) struct Plan {
    pub timeline: Timeline,
    pub project_name: String,
    pub preset: Preset,
    pub limit: Option<SizeLimit>,
    pub out_dir: PathBuf,
    pub options: ExportOptions,
    /// Both sides even.
    pub size: (u32, u32),
    pub rate: FrameRate,
    /// Pictures at `rate`, numbered from timeline time 0.
    pub frames: i64,
    /// Whether anything can be heard.
    pub has_audio: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SizeLimit {
    pub mb: u32,
}

impl SizeLimit {
    /// The smaller of the two common meanings of MB, so the file fits either way (ADR 0002).
    pub(super) fn bytes(self) -> u64 {
        u64::from(self.mb) * 1_000_000
    }
}

impl Plan {
    /// The end of the last frame. The sound ends here too.
    pub(super) fn end(&self) -> Result<Time, JobError> {
        Time::from_frame(self.frames, self.rate).map_err(|err| JobError::Failed(err.to_string()))
    }

    /// For bitrates and messages, not for positions.
    pub(super) fn seconds(&self) -> f64 {
        let rate = self.rate.as_rational();
        self.frames as f64 * *rate.denom() as f64 / *rate.numer() as f64
    }

    pub(super) fn media_name(&self, media: MediaId) -> String {
        media_name(&self.timeline, media)
    }
}

pub(super) fn media_name(timeline: &Timeline, media: MediaId) -> String {
    match timeline.project.media.get(&media) {
        Some(source) if !source.name.is_empty() => source.name.clone(),
        Some(source) => source.path.to_string(),
        None => format!("media {media}"),
    }
}

/// The clips on enabled tracks.
pub(super) fn enabled_clips(sequence: &Sequence) -> impl Iterator<Item = &Clip> {
    let tracks = || sequence.video_tracks.iter().chain(&sequence.audio_tracks);
    sequence
        .clips
        .values()
        .filter(move |clip| tracks().any(|track| track.id == clip.track && track.enabled))
}

/// True for an audio clip that makes a sound.
pub(super) fn is_audible(clip: &Clip) -> bool {
    matches!(&clip.content, ClipContent::Audio { mix, .. } if !mix.muted && mix.volume != 0.0)
}

/// The number of frames that start before the end of the last enabled clip.
pub(super) fn frame_count(sequence: &Sequence, rate: FrameRate) -> Result<i64, TimeError> {
    let mut end = Time::ZERO;
    for clip in enabled_clips(sequence) {
        end = end.max(clip.start.checked_add(clip.duration)?);
    }
    let number = end.frame_floor(rate);
    Ok(if Time::from_frame(number, rate)? < end {
        number + 1
    } else {
        number
    })
}

/// Renders the frames of a plan. One is enough for all attempts: it keeps the frame indexes.
pub(super) struct Renderer<'a> {
    plan: &'a Plan,
    context: &'a JobContext,
    decoders: Decoders,
    /// Stills, gaps and slow animations repeat a frame.
    last: Option<(Frame, Pixels)>,
}

impl<'a> Renderer<'a> {
    pub(super) fn new(plan: &'a Plan, context: &'a JobContext, cancel: Arc<AtomicBool>) -> Self {
        Renderer {
            plan,
            context,
            decoders: Decoders::with_cancel(true, cancel),
            last: None,
        }
    }

    /// Frame `number` on the grid of the plan.
    fn render(&mut self, number: i64, size: (u32, u32)) -> Result<Frame, JobError> {
        let time = Time::from_frame(number, self.plan.rate)
            .map_err(|err| JobError::Failed(err.to_string()))?;
        let frame = render_frame(&self.plan.timeline, time, size, &mut self.decoders);
        // After a cancel the frame is a placeholder.
        if self.context.cancelled() {
            return Err(JobError::Cancelled);
        }
        // The preview shows a placeholder card; a finished video must not contain one.
        if let Some(problem) = self.decoders.take_problems().first() {
            return Err(JobError::Failed(format!(
                "can't read \"{}\" at {}: {}",
                self.plan.media_name(problem.media),
                clock_text(time.as_seconds_f64()),
                problem.message
            )));
        }
        Ok(frame)
    }

    /// The colour space for the whole video: the one of the video files if they agree, so that their pixels
    /// stay untouched, and BT.709 otherwise.
    pub(super) fn colour(&mut self) -> Result<ColourInfo, JobError> {
        let plan = self.plan;
        let Some(sequence) = plan.timeline.project.sequences.values().next() else {
            return Ok(BT709);
        };
        let mut clips: Vec<(MediaId, &Clip)> = enabled_clips(sequence)
            .filter_map(|clip| match clip.content {
                ClipContent::Visual { media, .. } => Some((media, clip)),
                _ => None,
            })
            .filter(|(media, _)| {
                let source = plan.timeline.project.media.get(media);
                source.is_some_and(|source| source.kind == MediaKind::Video)
            })
            .collect();
        clips.sort_by_key(|(media, clip)| (*media, clip.start));
        clips.dedup_by_key(|(media, _)| *media);
        clips.sort_by_key(|(_, clip)| clip.start);
        let mut found: Option<ColourInfo> = None;
        for (_, clip) in clips {
            let number = clip.start.frame_floor(plan.rate);
            let frame = self.render(number, plan.size)?;
            if frame.format() != FrameFormat::Nv12 {
                continue;
            }
            let colour = frame.colour();
            match found {
                Some(first) if first != colour => return Ok(BT709),
                _ => found = Some(colour),
            }
        }
        // Every other matrix is drawn with the BT.709 numbers (see `luma_weights`).
        Ok(match found {
            Some(colour) if matches!(colour.matrix.code, 1 | 4..=7 | 9 | 10) => colour,
            _ => BT709,
        })
    }

    /// The bytes of frame `number`, scaled to `size`.
    pub(super) fn pixels(
        &mut self,
        number: i64,
        size: (u32, u32),
        format: PixelFormat,
    ) -> Result<Pixels, JobError> {
        let frame = self.render(number, size)?;
        if let Some((last, pixels)) = &self.last
            && last.ptr_eq(&frame)
        {
            return Ok(pixels.clone());
        }
        let pixels = convert(&frame, format);
        self.last = Some((frame, pixels.clone()));
        Ok(pixels)
    }

    /// Forgets the last frame. Needed when the pixel format changes.
    pub(super) fn restart(&mut self) {
        self.last = None;
    }
}

/// `2:03`, or `1:02:03`.
pub(super) fn clock_text(seconds: f64) -> String {
    let seconds = seconds.round() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}
