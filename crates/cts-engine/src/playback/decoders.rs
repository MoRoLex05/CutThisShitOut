//! The open video decoders of one thread, shared by preview and export.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::SystemTime;

use cts_core::file::fingerprint;
use cts_core::id::MediaId;
use cts_core::model::MediaKind;
use cts_core::time::Time;
use cts_media::video::VideoOptions;
use cts_media::{FrameIndex, MediaError, VideoDecoder, probe};

use crate::jobs::{index_path, save_index};
use crate::render::{Canvas, Frame};
use crate::timeline::Timeline;

/// How many files stay open at once. More would only cost memory: one clip shows at a time.
const MAX_OPEN: usize = 4;

/// After this many failed pictures in a row a file counts as broken and is left alone until it changes. Each
/// attempt can decode a lot, so trying every frame of a damaged file would stall the thread.
const MAX_FAILURES_IN_A_ROW: u32 = 3;

/// Why a placeholder is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaProblem {
    pub media: MediaId,
    /// For the user, in English.
    pub message: String,
}

/// How exactly a picture has to be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Exactly the picture asked for.
    Exact,
    /// It may be a few pictures later, if that is faster. Only while playback is behind the clock.
    CatchUp,
}

/// Where a source time lies in its file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Spot {
    /// Position of the picture in the frame index.
    pub number: usize,
    time: Time,
    /// Upright size in pixels.
    pub size: (u32, u32),
}

struct Open {
    media: MediaId,
    path: PathBuf,
    decoder: VideoDecoder,
    output: Option<(u32, u32)>,
    /// The picture returned last. Asking for it again is common (stills, slow animations, 24 fps clips on a
    /// 30 fps timeline) and would otherwise make the decoder start over from the last keyframe.
    last: Option<(usize, Frame)>,
}

/// What a file looked like, to notice when it was repaired or replaced. `None`: not there.
pub(crate) type Stamp = Option<(u64, Option<SystemTime>)>;

pub(crate) fn stamp(path: &Path) -> Stamp {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()))
}

struct Failure {
    path: Option<PathBuf>,
    stamp: Stamp,
    in_a_row: u32,
}

/// Opens files on demand, keeps the last few open and remembers which ones are broken. Belongs to one thread.
pub struct Decoders {
    hardware: bool,
    cancel: Arc<AtomicBool>,
    /// Most recently used last.
    open: Vec<Open>,
    /// Kept after a file is closed: building one reads the whole file.
    indexes: HashMap<PathBuf, (Stamp, Arc<FrameIndex>)>,
    failures: HashMap<MediaId, Failure>,
    problems: Vec<MediaProblem>,
    pub(crate) canvas: Canvas,
}

impl Decoders {
    /// `hardware`: try VAAPI first. Falls back to software by itself.
    pub fn new(hardware: bool) -> Decoders {
        Decoders::with_cancel(hardware, Arc::default())
    }

    /// Setting `cancel` to true makes work in progress end quickly. Frames rendered after that are
    /// placeholders and must be thrown away.
    pub fn with_cancel(hardware: bool, cancel: Arc<AtomicBool>) -> Decoders {
        Decoders {
            hardware,
            cancel,
            open: Vec::new(),
            indexes: HashMap::new(),
            failures: HashMap::new(),
            problems: Vec::new(),
            canvas: Canvas::default(),
        }
    }

    /// What went wrong since the last call. A file is listed once, and again only after it worked in between or
    /// changed on disk.
    pub fn take_problems(&mut self) -> Vec<MediaProblem> {
        std::mem::take(&mut self.problems)
    }

    /// Opens the file of `media` if needed, so that its first picture comes quickly later on.
    pub(crate) fn prepare(&mut self, timeline: &Timeline, media: MediaId) {
        self.locate(timeline, media, Time::ZERO);
    }

    /// Finds the picture showing at `source_time`, opening the file if needed. `None` if that is impossible.
    pub(crate) fn locate(
        &mut self,
        timeline: &Timeline,
        media: MediaId,
        source_time: Time,
    ) -> Option<Spot> {
        let path = timeline.media_paths.get(&media);
        if let Some(failure) = self.failures.get(&media) {
            let same =
                failure.path.as_ref() == path && failure.stamp == path.and_then(|path| stamp(path));
            if !same {
                self.failures.remove(&media);
            } else if failure.in_a_row >= MAX_FAILURES_IN_A_ROW {
                return None;
            }
        }
        let Some(path) = path else {
            self.fail(media, None, "the file is missing".to_owned(), true);
            return None;
        };
        let position = self
            .open
            .iter()
            .position(|open| open.media == media && open.path == *path);
        let open = match position {
            Some(position) => self.open.remove(position),
            None => {
                self.open.retain(|open| open.media != media);
                match self.open_file(timeline, media, path) {
                    Ok(decoder) => Open {
                        media,
                        path: path.clone(),
                        decoder,
                        output: None,
                        last: None,
                    },
                    Err(err) => {
                        self.fail(media, Some(path), err.to_string(), true);
                        return None;
                    }
                }
            }
        };
        // A still has one picture; its source time means nothing.
        let still = timeline
            .project
            .media
            .get(&media)
            .is_some_and(|source| source.kind == MediaKind::Image);
        let time = if still { Time::ZERO } else { source_time };
        let spot = Spot {
            number: open.decoder.index().frame_at(time).unwrap_or(0),
            time,
            size: open.decoder.video_info().display_size(),
        };
        if self.open.len() >= MAX_OPEN {
            self.open.remove(0);
        }
        self.open.push(open);
        Some(spot)
    }

    /// Decodes the picture at `spot`, which [`Decoders::locate`] has just returned for `media`, and returns it
    /// with its number. `None` if that fails.
    pub(crate) fn picture(
        &mut self,
        media: MediaId,
        spot: Spot,
        output: Option<(u32, u32)>,
        reach: Reach,
    ) -> Option<(usize, Frame)> {
        let open = self.open.iter_mut().find(|open| open.media == media)?;
        if open.output != output {
            open.decoder.set_output_size(output);
            open.output = output;
            open.last = None;
        }
        if let Some((number, frame)) = &open.last
            && *number == spot.number
        {
            return Some((*number, frame.clone()));
        }
        match open.decode(spot, reach) {
            Ok((number, frame)) => {
                open.last = Some((number, frame.clone()));
                self.failures.remove(&media);
                Some((number, frame))
            }
            Err(err) => {
                open.last = None;
                let path = open.path.clone();
                self.fail(media, Some(&path), err.to_string(), false);
                None
            }
        }
    }

    fn open_file(
        &mut self,
        timeline: &Timeline,
        media: MediaId,
        path: &Path,
    ) -> Result<VideoDecoder, MediaError> {
        let now = stamp(path);
        let known = self.indexes.get(path).filter(|(stamp, _)| *stamp == now);
        let index = match known {
            Some((_, index)) => Arc::clone(index),
            None => {
                let saved = saved_index_file(timeline, media, path);
                let (index, built) = load_or_build_index(path, saved.as_deref(), &self.cancel)?;
                let index = Arc::new(index);
                if built && let (Some(file), Some(cache_dir)) = (saved, &timeline.cache_dir) {
                    save_in_background(&index, file, cache_dir.clone());
                }
                self.indexes
                    .insert(path.to_owned(), (now, Arc::clone(&index)));
                index
            }
        };
        let options = VideoOptions {
            hardware: self.hardware,
            max_size: VideoOptions::FULL_SIZE,
        };
        let mut decoder = VideoDecoder::open_with_index(path, index, options)?;
        decoder.set_cancel(Arc::clone(&self.cancel));
        Ok(decoder)
    }

    /// Notes a failure and reports it, unless the last attempt failed too. `broken`: trying again is pointless
    /// until the file changes.
    fn fail(&mut self, media: MediaId, path: Option<&PathBuf>, message: String, broken: bool) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        let known = self.failures.get(&media).map(|failure| failure.in_a_row);
        if known.is_none() {
            self.problems.push(MediaProblem { media, message });
        }
        let in_a_row = if broken {
            MAX_FAILURES_IN_A_ROW
        } else {
            known.unwrap_or(0) + 1
        };
        let failure = Failure {
            path: path.cloned(),
            stamp: path.and_then(|path| stamp(path)),
            in_a_row,
        };
        self.failures.insert(media, failure);
    }
}

/// The frame index of the file at `path`: the one saved at `saved` if it fits, otherwise built by reading the whole
/// file. The second value says whether it was built.
pub(crate) fn load_or_build_index(
    path: &Path,
    saved: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<(FrameIndex, bool), MediaError> {
    let info = probe(path)?;
    let Some(video) = &info.video else {
        return Err(MediaError::NoVideoStream {
            path: path.to_owned(),
        });
    };
    let index = saved
        .and_then(|file| FrameIndex::load(file).ok())
        .filter(|index| index.belongs_to(&info, video.stream_index));
    match index {
        Some(index) => Ok((index, false)),
        None => FrameIndex::build_cancellable(path, video.stream_index, cancel)
            .map(|index| (index, true)),
    }
}

/// Where the index of `media` is saved. `None` if there is no cache, or if the file at `path` isn't the one that was
/// imported: the saved index would be of another file.
fn saved_index_file(timeline: &Timeline, media: MediaId, path: &Path) -> Option<PathBuf> {
    let cache_dir = timeline.cache_dir.as_ref()?;
    let source = timeline.project.media.get(&media)?;
    let same = fingerprint(path).is_ok_and(|now| now == source.fingerprint);
    same.then(|| index_path(cache_dir, media))
}

/// Saves a rebuilt index in the background, because writing it safely can take seconds on a busy disk. It is only a
/// cache: if this fails, the whole file is read again next time.
fn save_in_background(index: &Arc<FrameIndex>, file: PathBuf, cache_dir: PathBuf) {
    let index = Arc::clone(index);
    let _ = thread::Builder::new()
        .name("save-index".to_owned())
        .spawn(move || save_index(&index, &cache_dir, &file));
}

impl Open {
    fn decode(&mut self, spot: Spot, reach: Reach) -> Result<(usize, Frame), MediaError> {
        let last = self.last.as_ref().map(|(number, _)| *number);
        if reach == Reach::CatchUp {
            let frame = self.decoder.skip_to(spot.time)?;
            // With repeated timestamps this may name a later copy, which is fine while catching up.
            let number = self.decoder.index().frame_at(frame.time).unwrap_or(0);
            return Ok((number, frame.into()));
        }
        // Playing on: a seek would start over at every keyframe, the next frame just follows.
        if last.is_some_and(|last| last + 1 == spot.number)
            && let Some(frame) = self.decoder.next_frame()?
            && frame.pts == self.decoder.index().frames()[spot.number].pts
        {
            return Ok((spot.number, frame.into()));
        }
        Ok((spot.number, self.decoder.seek_to(spot.time)?.into()))
    }
}
