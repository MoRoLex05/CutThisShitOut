//! The sound of an export: the shared mixer, written to a temporary WAV file.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Arc;

use cts_core::time::{Time, TimeRange};
use cts_media::audio::{OUTPUT_CHANNELS, OUTPUT_RATE};

use super::ffmpeg_cli::{check_cancel, write_error};
use super::source::Plan;
use crate::audio::mix::{AudioSources, AudioWarning, frames_in, mix_range};
use crate::jobs::{JobContext, JobError};

const BYTES_PER_FRAME: u64 = 4 * OUTPUT_CHANNELS as u64;

/// Mixes the timeline from 0 to the end of the plan's last frame into `path`: 48 kHz stereo, 32-bit float.
/// Sound that can't be read is an error, because silence in the finished file is easy to miss.
pub(super) fn write_mix(plan: &Plan, context: &JobContext, path: &Path) -> Result<(), JobError> {
    let end = plan.end()?;
    let whole = TimeRange {
        start: Time::ZERO,
        end,
    };
    let mut file = BufWriter::new(File::create_new(path).map_err(|err| write_error(&err))?);
    let mut write = |bytes: &[u8]| file.write_all(bytes).map_err(|err| write_error(&err));
    write(&wav_header(frames_in(whole) as u64))?;

    let mut sources = AudioSources::new(Arc::clone(&plan.timeline.media_paths));
    // Small, so that a cancel is noticed quickly.
    let step = Time::from_ticks(Time::TICKS_PER_SECOND / 4);
    let mut mix = Vec::new();
    let mut bytes = Vec::new();
    let mut start = Time::ZERO;
    while start < end {
        check_cancel(context)?;
        let next = start.checked_add(step).map_or(end, |next| next.min(end));
        let range = TimeRange { start, end: next };
        mix.resize(frames_in(range) * OUTPUT_CHANNELS, 0.0);
        mix_range(&plan.timeline.project, range, &mut sources, &mut mix);
        if let Some(warning) = sources.take_warnings().into_iter().next() {
            return Err(unreadable(plan, warning));
        }
        bytes.clear();
        bytes.extend(mix.iter().flat_map(|value: &f32| value.to_le_bytes()));
        write(&bytes)?;
        start = next;
    }
    file.flush().map_err(|err| write_error(&err))
}

fn unreadable(plan: &Plan, warning: AudioWarning) -> JobError {
    let (media, reason) = match warning {
        AudioWarning::MissingFile { media } => (media, "the file is missing".to_owned()),
        AudioWarning::MissingStream { media, .. } => (media, "it has no such sound".to_owned()),
        AudioWarning::Unreadable { media, message, .. } => (media, message),
    };
    JobError::Failed(format!(
        "can't read the sound of \"{}\": {reason}",
        plan.media_name(media)
    ))
}

/// The largest size means "until the end of the file" to ffmpeg, so sound of more than 4 GB (3 hours) works.
fn wav_header(frames: u64) -> Vec<u8> {
    let data = u32::try_from(frames * BYTES_PER_FRAME).unwrap_or(u32::MAX);
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend(data.saturating_add(36).to_le_bytes());
    header.extend(b"WAVEfmt ");
    header.extend(16u32.to_le_bytes());
    header.extend(3u16.to_le_bytes()); // IEEE float
    header.extend((OUTPUT_CHANNELS as u16).to_le_bytes());
    header.extend(OUTPUT_RATE.to_le_bytes());
    header.extend((OUTPUT_RATE * BYTES_PER_FRAME as u32).to_le_bytes());
    header.extend((BYTES_PER_FRAME as u16).to_le_bytes());
    header.extend(32u16.to_le_bytes());
    header.extend(b"data");
    header.extend(data.to_le_bytes());
    header
}
