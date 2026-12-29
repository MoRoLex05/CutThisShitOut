//! The light lane: reading a file for import, and checking for the `ffmpeg` program.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use cts_core::file::fingerprint;
use cts_core::id::MediaId;
use cts_core::model::{Fingerprint, MediaKind, Probe};
use cts_core::time::Time;
use cts_media::{FrameIndex, MediaError, MediaInfo, probe};

use super::{JobContext, JobError, JobResult};

/// Everything read from a file that is being imported.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// The file that was read.
    pub source: PathBuf,
    pub kind: MediaKind,
    pub probe: Probe,
    pub fingerprint: Fingerprint,
    /// The saved frame index. `None` for audio and still images.
    pub index: Option<PathBuf>,
}

/// Where the frame index of `media` is cached: `<cache_dir>/index/<media id>.idx` (ADR 0004).
pub fn index_path(cache_dir: &Path, media: MediaId) -> PathBuf {
    cache_dir.join("index").join(format!("{media}.idx"))
}

pub(super) fn import(
    context: &JobContext,
    path: &Path,
    media: MediaId,
    cache_dir: &Path,
) -> Result<JobResult, JobError> {
    context.progress(0.0);
    // First, because it refuses pipes and devices, which would make the probe wait forever.
    let fingerprint = fingerprint(path)
        .map_err(|err| JobError::Failed(format!("cannot read {}: {err}", path.display())))?;
    context.check_cancel()?;
    let info = probe(path).map_err(failed)?;
    if let Some(reason) = refusal(&info) {
        return Err(JobError::Failed(reason));
    }
    context.progress(0.1);
    context.check_cancel()?;

    let kind = info.model_kind();
    let video = info
        .video
        .as_ref()
        .filter(|_| matches!(kind, MediaKind::Video | MediaKind::AnimatedImage));
    let mut facts = info.to_probe();
    let index = match video {
        Some(video) => {
            let index =
                FrameIndex::build_cancellable(path, video.stream_index, context.cancel_flag())
                    .map_err(|err| match err {
                        MediaError::Cancelled => JobError::Cancelled,
                        err => failed(err),
                    })?;
            if index.is_empty() {
                return Err(JobError::Failed("the video has no frames".to_owned()));
            }
            if index.source_size() != fingerprint.size {
                return Err(JobError::Failed(
                    "the file changed while it was being read".to_owned(),
                ));
            }
            // Some recorders (browsers, live streams) leave the length out of the header.
            if facts.duration.is_none() {
                facts.duration = length_from_index(&index);
            }
            let file = index_path(cache_dir, media);
            save_index(&index, cache_dir, &file)?;
            Some(file)
        }
        None => None,
    };
    context.progress(1.0);
    Ok(JobResult::Imported(Box::new(Imported {
        source: path.to_owned(),
        kind,
        probe: facts,
        fingerprint,
        index,
    })))
}

/// Where the last frame ends, giving it the average length of the others. `None` for a single frame.
fn length_from_index(index: &FrameIndex) -> Option<Time> {
    let (first, last) = (index.frames().first()?.time, index.frames().last()?.time);
    let gaps = i64::try_from(index.len()).ok()?.checked_sub(1)?;
    let average = last.ticks().checked_sub(first.ticks())?.checked_div(gaps)?;
    last.checked_add(Time::from_ticks(average))
        .ok()
        .filter(|&length| length > Time::ZERO)
}

fn failed(err: MediaError) -> JobError {
    JobError::Failed(err.to_string())
}

/// Why this file can't be imported, or `None` if it can.
fn refusal(info: &MediaInfo) -> Option<String> {
    // FFmpeg reads plain text files as "ANSI art" video.
    if info.container == "tty" {
        return Some("this is a text file, not a video, picture or sound".to_owned());
    }
    if let Some(video) = &info.video {
        if !video.decodable {
            return Some(format!(
                "the video format ({}) is not supported",
                video.codec
            ));
        }
        if video.width == 0 || video.height == 0 {
            return Some("the picture size can't be read".to_owned());
        }
        if video.hdr {
            return Some("HDR video is not supported yet".to_owned());
        }
        // Only moving video: a 16-bit PNG still is an ordinary picture.
        if let Some(bits) = video.bit_depth.filter(|&bits| bits > 8)
            && info.model_kind() == MediaKind::Video
        {
            return Some(format!("{bits}-bit video is not supported yet"));
        }
    }
    // Only the first audio stream is used; iPhones add a second one FFmpeg can't decode.
    match info.audio.first() {
        Some(audio) if !audio.decodable => Some(format!(
            "the audio format ({}) is not supported",
            audio.codec
        )),
        _ => None,
    }
}

/// Saves `index` at `file` in `cache_dir`. Importing, playback and the thumbnails may do this for the same file at the
/// same time, and `atomic_write` allows only one writer. Waits for the disk, so not for the playback thread.
pub(crate) fn save_index(
    index: &FrameIndex,
    cache_dir: &Path,
    file: &Path,
) -> Result<(), JobError> {
    static ONE_WRITER: Mutex<()> = Mutex::new(());
    let _guard = ONE_WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    create_cache_folder(cache_dir, file)
        .map_err(|err| JobError::Failed(format!("cannot create the cache folder: {err}")))?;
    index.save(file).map_err(failed)
}

/// Creates the folder of `file`, which lies in `cache_dir`, if it is missing. Not `create_dir_all`: if the project
/// folder was moved away, this must not start a new one.
pub(crate) fn create_cache_folder(cache_dir: &Path, file: &Path) -> io::Result<()> {
    let inside = |folder: &&Path| folder.starts_with(cache_dir);
    let folders: Vec<&Path> = file.ancestors().skip(1).take_while(inside).collect();
    for folder in folders.into_iter().rev() {
        match fs::create_dir(folder) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
    }
    Ok(())
}

pub(super) fn check_ffmpeg(context: &JobContext) -> Result<JobResult, JobError> {
    let cannot_run = |err: io::Error| {
        JobError::Failed(match err.kind() {
            io::ErrorKind::NotFound => {
                "the ffmpeg program was not found; install FFmpeg to export".to_owned()
            }
            _ => format!("ffmpeg can't be run: {err}"),
        })
    };
    let mut child = Command::new("ffmpeg")
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(cannot_run)?;
    // The output is a few KiB and fits in the pipe, so it can be read after the program has ended.
    let status = loop {
        if let Some(status) = child.try_wait().map_err(cannot_run)? {
            break status;
        }
        if context.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(JobError::Cancelled);
        }
        thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(JobError::Failed(format!(
            "ffmpeg -version failed: {status}"
        )));
    }
    let mut output = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_end(&mut output).map_err(cannot_run)?;
    }
    let text = String::from_utf8_lossy(&output);
    let version = text.lines().next().unwrap_or_default();
    Ok(JobResult::Ffmpeg(version.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_can_be_saved_by_several_threads_at_once() {
        let folder = std::env::temp_dir().join(format!("cts-save-index-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        // Two frames of one pixel.
        let mut gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
        for _ in 0..2 {
            gif.extend(b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0");
        }
        gif.push(b';');
        let clip = folder.join("clip.gif");
        fs::write(&clip, gif).unwrap();
        let index = FrameIndex::build(&clip, 0).unwrap();
        assert_eq!(index.len(), 2);

        let file = index_path(&folder, MediaId::from_u64(1));
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..25 {
                        save_index(&index, &folder, &file).unwrap();
                    }
                });
            }
        });
        assert_eq!(FrameIndex::load(&file).unwrap(), index);
        fs::remove_dir_all(folder).unwrap();
    }
}
