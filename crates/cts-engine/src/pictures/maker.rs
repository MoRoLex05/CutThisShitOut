//! Reading a file and making its pictures or its waveform. Everything returns `None` when it failed or was stopped;
//! [`Shared::stopped`] tells which. Nobody needs the reason: a missing picture has no error message.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cts_core::file::{content_hash, fingerprint};
use cts_core::model::QuickHash;
use cts_core::time::Time;
use cts_media::audio::{OUTPUT_CHANNELS, OUTPUT_RATE};
use cts_media::{
    AudioDecoder, FrameFormat, FrameIndex, MediaKind, VideoDecoder, VideoOptions, jpeg, probe,
};

use super::peaks::{Peaks, VALUES_PER_ENTRY};
use super::store::{self, Key};
use super::{CardKey, Made, PICTURE_SIZE, Shared, Source, Wanted};
use crate::colour::nv12_to_rgba;
use crate::jobs::{create_cache_folder, index_path, save_index};
use crate::playback::decoders::{Stamp, load_or_build_index, stamp};
use crate::render::{Frame, blend_over, fit};

const SECOND: Time = Time::from_ticks(Time::TICKS_PER_SECOND);

/// Card pictures of videos come from here, because many videos start black.
const CARD_TIME: Time = SECOND;
/// How much of a video is read for its card.
const CARD_INDEX_END: Time = Time::from_ticks(3 * Time::TICKS_PER_SECOND);
/// The card pictures take about 10 KB each.
const CARDS_LIMIT: u64 = 200_000_000;

/// Behind transparent pictures. Black and white drawings are both visible on it.
const BACKGROUND: [u8; 3] = [0x80; 3];

/// After this many failed pictures in a row a video counts as broken.
const MAX_FAILURES_IN_A_ROW: u32 = 3;

const PARTIAL_WAVEFORM_INTERVAL: Duration = Duration::from_millis(500);

pub(super) struct Maker<'a> {
    shared: &'a Shared,
    cards_dir: PathBuf,
    /// How much is in `cards_dir`. `None` until the first picture is written there.
    cards_size: Option<u64>,
    /// The video used last: the next picture is usually from the same one.
    open: Option<OpenVideo>,
}

struct OpenVideo {
    path: PathBuf,
    stamp: Stamp,
    /// `None`: it can't be read.
    decoder: Option<VideoDecoder>,
    failures_in_a_row: u32,
}

impl Maker<'_> {
    pub(super) fn new(shared: &Shared, cards_dir: PathBuf) -> Maker<'_> {
        Maker {
            shared,
            cards_dir,
            cards_size: None,
            open: None,
        }
    }

    pub(super) fn close(&mut self) {
        self.open = None;
    }

    pub(super) fn make(&mut self, wanted: &Wanted, send: &dyn Fn(Made)) -> Option<()> {
        match wanted {
            Wanted::Slot { source, second } => self.slot(source, *second, send),
            Wanted::Waveform(source) => self.waveform(source, send),
            Wanted::Card(card) => self.card(card, send),
        }
    }

    fn slot(&mut self, source: &Source, second: u32, send: &dyn Fn(Made)) -> Option<()> {
        let folder = source
            .cache_dir
            .join("thumbs")
            .join(source.media.to_string());
        let file = folder.join(format!("{second}.jpg"));
        let key = source.fingerprint.quick_hash.as_bytes();
        if let Some(picture) = read_picture(&file, key) {
            send(Made::Picture(picture));
            return Some(());
        }
        let picture = self.picture_of(source, Time::from_seconds(second.into()).ok()?)?;
        // Shown first: writing safely takes a while. Without a cache file it is just made again next time.
        send(Made::Picture(picture.clone()));
        if create_cache_folder(&source.cache_dir, &file).is_ok() {
            write_picture(&file, key, &picture);
        }
        Some(())
    }

    fn picture_of(&mut self, source: &Source, time: Time) -> Option<Frame> {
        let now = stamp(&source.path);
        if !(self.open.as_ref()).is_some_and(|open| open.path == source.path && open.stamp == now) {
            self.open = None;
            let decoder = self.open_source(source);
            if self.shared.stopped() {
                return None;
            }
            self.open = Some(OpenVideo {
                path: source.path.clone(),
                stamp: now,
                decoder,
                failures_in_a_row: 0,
            });
        }
        let open = self.open.as_mut()?;
        let picture = picture_at(open.decoder.as_mut()?, time);
        if picture.is_some() {
            open.failures_in_a_row = 0;
        } else if !self.shared.stopped() {
            open.failures_in_a_row += 1;
            if open.failures_in_a_row >= MAX_FAILURES_IN_A_ROW {
                open.decoder = None;
            }
        }
        picture
    }

    fn open_source(&self, source: &Source) -> Option<VideoDecoder> {
        if fingerprint(&source.path).ok()? != source.fingerprint {
            return None;
        }
        let saved = index_path(&source.cache_dir, source.media);
        let (index, built) =
            load_or_build_index(&source.path, Some(&saved), &self.shared.stop).ok()?;
        if built {
            let _ = save_index(&index, &source.cache_dir, &saved);
        }
        self.open_decoder(&source.path, index)
    }

    fn open_decoder(&self, path: &Path, index: FrameIndex) -> Option<VideoDecoder> {
        let options = VideoOptions {
            hardware: false,
            max_size: VideoOptions::FULL_SIZE,
        };
        let mut decoder = VideoDecoder::open_with_index(path, Arc::new(index), options).ok()?;
        decoder.set_cancel(Arc::clone(&self.shared.stop));
        decoder.set_output_size(Some(fit(decoder.video_info().display_size(), PICTURE_SIZE)));
        // Only the first picture of an animation is needed, not all of them in memory.
        decoder.set_animation_memory_limit(0);
        Some(decoder)
    }

    fn card(&mut self, card: &CardKey, send: &dyn Fn(Made)) -> Option<()> {
        unchanged(card).then_some(())?;
        let name = [
            &card.size.to_le_bytes()[..],
            &card.modified.0.to_le_bytes(),
            &card.modified.1.to_le_bytes(),
            card.path.as_os_str().as_encoded_bytes(),
        ];
        let key = content_hash(&name.concat());
        let file = (self.cards_dir).join(format!("{}.jpg", QuickHash::from_bytes(key)));
        if let Some(picture) = read_picture(&file, &key) {
            send(Made::Picture(picture));
            return Some(());
        }
        let picture = self.card_picture(&card.path)?;
        // A picture of a file that changed meanwhile must not be kept for the old one.
        unchanged(card).then_some(())?;
        send(Made::Picture(picture.clone()));
        if fs::create_dir_all(&self.cards_dir).is_ok() {
            let written = write_picture(&file, &key, &picture);
            let size = self.cards_size.map(|size| size + written);
            self.cards_size = match size {
                Some(size) if size <= CARDS_LIMIT => Some(size),
                _ => Some(store::trim(&self.cards_dir, CARDS_LIMIT)),
            };
        }
        Some(())
    }

    fn card_picture(&self, path: &Path) -> Option<Frame> {
        let info = probe(path).ok()?;
        let stream = info.video?.stream_index;
        let stop = &self.shared.stop;
        // Reading a whole film for one picture would take too long.
        let index = FrameIndex::build_beginning(path, stream, CARD_INDEX_END, stop).ok()?;
        let time = match info.kind {
            MediaKind::Video => CARD_TIME,
            _ => Time::ZERO,
        };
        picture_at(&mut self.open_decoder(path, index)?, time)
    }

    fn waveform(&self, source: &Source, send: &dyn Fn(Made)) -> Option<()> {
        let folder = source.cache_dir.join("waveforms");
        let file = folder.join(format!("{}.peaks", source.media));
        let key = source.fingerprint.quick_hash.as_bytes();
        let send = |peaks: &Arc<Peaks>, complete| {
            let peaks = Arc::clone(peaks);
            send(Made::Waveform { peaks, complete });
        };
        if let Some(saved) = store::read(&file, key) {
            send(&Arc::new(Peaks::from_bytes(&saved)), true);
            return Some(());
        }
        if fingerprint(&source.path).ok()? != source.fingerprint {
            return None;
        }
        let stream = probe(&source.path).ok()?.audio.first()?.stream_index;
        let mut decoder = AudioDecoder::open(&source.path, stream).ok()?;
        // Without this, reading starts at the stream's first sample.
        decoder.seek(Time::ZERO).ok()?;
        let mut entries = Vec::new();
        let mut last_sent = Instant::now();
        // About a second, in whole entries.
        let second = OUTPUT_RATE as usize * OUTPUT_CHANNELS;
        let mut samples = vec![0.0; second.next_multiple_of(VALUES_PER_ENTRY)];
        loop {
            if !self.shared.go_on() {
                return None;
            }
            let count = decoder.read(&mut samples).ok()?;
            if count == 0 {
                break;
            }
            entries.extend(samples[..count].chunks(VALUES_PER_ENTRY).map(Peaks::entry));
            if last_sent.elapsed() >= PARTIAL_WAVEFORM_INTERVAL {
                send(&Arc::new(Peaks::new(entries.clone())), false);
                last_sent = Instant::now();
            }
        }
        let peaks = Arc::new(Peaks::new(entries));
        send(&peaks, true);
        if create_cache_folder(&source.cache_dir, &file).is_ok() {
            let _ = store::write(&file, key, &peaks.to_bytes());
        }
        Some(())
    }
}

/// The file is still the version that was asked for. Also false for pipes and devices, which would make the probe
/// wait forever.
fn unchanged(card: &CardKey) -> bool {
    let Ok(metadata) = fs::metadata(&card.path) else {
        return false;
    };
    let modified: Option<SystemTime> = metadata.modified().ok();
    let since = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    let since = since.unwrap_or_default();
    metadata.is_file()
        && metadata.len() == card.size
        && (since.as_secs(), since.subsec_micros()) == card.modified
}

/// The picture showing at `time`, or the first keyframe less than a second later: with one there, only one frame has to
/// be decoded instead of all since the last keyframe.
fn picture_at(decoder: &mut VideoDecoder, time: Time) -> Option<Frame> {
    let keyframes = decoder.index().keyframes();
    let after = &keyframes[keyframes.partition_point(|key| key.time < time)..];
    let keyframe = after
        .iter()
        .find(|key| !key.hidden)
        .filter(|key| key.time.ticks() - time.ticks() < SECOND.ticks());
    let time = keyframe.map_or(time, |key| key.time);
    let frame = Frame::from(decoder.seek_to(time).ok()?);
    let size = (frame.width(), frame.height());
    let pixels = match frame.format() {
        FrameFormat::Nv12 => nv12_to_rgba(&frame),
        FrameFormat::Rgba => {
            let mut pixels = frame.data().to_vec();
            blend_over(pixels.as_chunks_mut().0, BACKGROUND);
            pixels
        }
    };
    Some(Frame::rgba(size, pixels))
}

fn read_picture(file: &Path, key: &Key) -> Option<Frame> {
    let (size, pixels) = jpeg::decode(&store::read(file, key)?).ok()?;
    Some(Frame::rgba(size, pixels))
}

/// Returns how many bytes were written.
fn write_picture(file: &Path, key: &Key, picture: &Frame) -> u64 {
    let size = (picture.width(), picture.height());
    let Ok(jpeg) = jpeg::encode(size, picture.data()) else {
        return 0;
    };
    match store::write(file, key, &jpeg) {
        Ok(()) => jpeg.len() as u64,
        Err(_) => 0,
    }
}
