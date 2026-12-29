//! The mixer, shared by playback and export: adds up the audible clips of a project (ADR 0003).
//!
//! # The sample grid
//!
//! Output sample `n` belongs to timeline time `n / 48000` s, whatever range is asked for, and its value depends
//! only on the project and `n`. So mixing a range in one go or in small blocks gives the same samples, and
//! touching ranges fit together without a gap or a repeat. A clip sounds on the samples whose time lies in
//! `[start, start + duration)`; its source sample is the one playing at the clip's exact source time.
//!
//! Source time is the time inside the file, the same for picture and sound. A sound stream that starts late
//! in its file is therefore silent up to its start ([`AudioDecoder::start`]) and stays in sync with the
//! picture.
//!
//! The mix is always 48 kHz stereo, the only format [`AudioDecoder`] delivers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use cts_core::id::MediaId;
use cts_core::model::{Clip, ClipContent, Motion, Project, Sequence};
use cts_core::time::{Time, TimeRange};
use cts_media::AudioDecoder;
use cts_media::audio::OUTPUT_CHANNELS;

use super::TICKS_PER_SAMPLE;
use super::clock::{sample_at_or_after, sample_time};

/// The number of stereo samples (frames) that [`mix_range`] produces for `range`.
pub fn frames_in(range: TimeRange) -> usize {
    let frames = sample_at_or_after(range.end) - sample_at_or_after(range.start);
    usize::try_from(frames).unwrap_or(0)
}

/// Mixes `range` of the project's timeline into `out`: 48 kHz, stereo, interleaved, limited to ±1.
///
/// `out` needs `2 * frames_in(range)` values; if it is longer, the rest becomes silence. Muted clips,
/// disabled tracks and gaps are silent, and so is media that can't be read (see
/// [`AudioSources::take_warnings`]). Decodes on the calling thread.
pub fn mix_range(project: &Project, range: TimeRange, sources: &mut AudioSources, out: &mut [f32]) {
    let wanted = frames_in(range).saturating_mul(OUTPUT_CHANNELS);
    let (mix, rest) = out.split_at_mut(wanted.min(out.len()));
    rest.fill(0.0);
    mix_samples(project, sample_at_or_after(range.start), sources, mix);
}

/// Like [`mix_range`], from sample number `first`, as much as fits into `out`.
pub(super) fn mix_samples(
    project: &Project,
    first: i64,
    sources: &mut AudioSources,
    out: &mut [f32],
) {
    out.fill(0.0);
    // Exactly one per project (ADR 0003).
    let Some(sequence) = project.sequences.values().next() else {
        return;
    };
    let end = first.saturating_add((out.len() / OUTPUT_CHANNELS) as i64);
    let mut n = first;
    while n < end {
        let t = sample_time(n);
        // Between two boundaries the same clips are active.
        let stop = match sequence.next_boundary_after(t) {
            Some(boundary) => sample_at_or_after(boundary).clamp(n + 1, end),
            None => end,
        };
        let block = &mut out[offset(n - first)..offset(stop - first)];
        mix_active(sequence, n, sources, block);
        n = stop;
    }
    for value in out {
        *value = if value.is_nan() {
            0.0
        } else {
            value.clamp(-1.0, 1.0)
        };
    }
}

fn offset(frames: i64) -> usize {
    frames as usize * OUTPUT_CHANNELS
}

/// Adds the clips active at sample `first` to `out`, which must not reach past the next clip boundary.
fn mix_active(sequence: &Sequence, first: i64, sources: &mut AudioSources, out: &mut [f32]) {
    for item in sequence.active_at(sample_time(first)) {
        if item.is_muted() {
            continue;
        }
        let ClipContent::Audio { media, stream, mix } = &item.content else {
            continue;
        };
        let Some(clip) = sequence.clips.get(&item.clip) else {
            continue;
        };
        let mut sound = std::mem::take(&mut sources.scratch);
        sound.clear();
        sound.resize(out.len(), 0.0);
        render_clip(clip, (*media, *stream), first, sources, &mut sound);

        let has_fades = clip.fades.fade_in > Time::ZERO || clip.fades.fade_out > Time::ZERO;
        for (i, (out, sound)) in out
            .chunks_exact_mut(OUTPUT_CHANNELS)
            .zip(sound.chunks_exact(OUTPUT_CHANNELS))
            .enumerate()
        {
            let gain = if has_fades {
                mix.volume * clip.fade_at(sample_time(first + i as i64))
            } else {
                mix.volume
            };
            out[0] += sound[0] * gain;
            out[1] += sound[1] * gain;
        }
        sources.scratch = sound;
    }
}

/// Writes the clip's own sound, without volume and fades, into the silent buffer `out`.
fn render_clip(
    clip: &Clip,
    source: SourceKey,
    first: i64,
    sources: &mut AudioSources,
    out: &mut [f32],
) {
    let end = first + (out.len() / OUTPUT_CHANNELS) as i64;
    let mut n = first;
    while n < end {
        let Some(run) = clip.source_run_at(sample_time(n)) else {
            return;
        };
        let stop = sample_at_or_after(run.timeline.end).clamp(n + 1, end);
        let block = &mut out[offset(n - first)..offset(stop - first)];
        let same_length = match (run.timeline.duration(), run.source.duration()) {
            (Ok(timeline), Ok(source)) => timeline == source,
            _ => false,
        };
        match run.motion {
            Motion::Still => {}
            Motion::Forward if same_length => {
                // Normal speed: one source sample per output sample.
                let from = run.source.start.ticks().div_euclid(TICKS_PER_SAMPLE);
                sources.read(source, from, block);
            }
            motion => resample(clip, source, n, motion, sources, block),
        }
        n = stop;
    }
}

/// Changed speed or reverse: looks up the source position of every output sample and interpolates between
/// the two neighbouring source samples. Changes the pitch with the speed; keeping it is part of the speed
/// tools (ADR 0003).
fn resample(
    clip: &Clip,
    source: SourceKey,
    first: i64,
    motion: Motion,
    sources: &mut AudioSources,
    out: &mut [f32],
) {
    for (i, out) in out.chunks_exact_mut(OUTPUT_CHANNELS).enumerate() {
        let Some(t) = clip.source_time_at(sample_time(first + i as i64)) else {
            return;
        };
        let ticks = match motion {
            // Backwards, the sample that *ends* here is the one to play.
            Motion::Backward => t.ticks().saturating_add(1 - TICKS_PER_SAMPLE),
            _ => t.ticks(),
        };
        let index = ticks.div_euclid(TICKS_PER_SAMPLE);
        let part = ticks.rem_euclid(TICKS_PER_SAMPLE) as f32 / TICKS_PER_SAMPLE as f32;
        let here = sources.sample(source, index);
        let next = if part > 0.0 {
            sources.sample(source, index.saturating_add(1))
        } else {
            here
        };
        for channel in 0..OUTPUT_CHANNELS {
            out[channel] = here[channel] + (next[channel] - here[channel]) * part;
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Sources
// ---------------------------------------------------------------------------------------------------------

/// Which sound: a media item and the number in its list of audio streams (`ClipContent::Audio::stream`).
type SourceKey = (MediaId, u32);

/// Frames per cached piece of decoded audio (0.25 s).
const CHUNK_FRAMES: i64 = 12_000;
/// Pieces kept per source. A few, so that clips of the same file can overlap.
const CHUNKS_PER_SOURCE: usize = 8;
/// Decoders per source: each continues at its own place, so overlapping clips of one file don't make a single
/// decoder jump back and forth.
const DECODERS_PER_SOURCE: usize = 3;
/// Sources kept open. The one unused for longest is closed first.
const OPEN_SOURCES: usize = 16;
/// Read errors in a row before a source is given up.
const MAX_FAILURES: u32 = 3;

/// Something in the project can't be heard. Silence plays instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioWarning {
    /// No file for this media item.
    MissingFile { media: MediaId },
    /// The file has no audio stream with this number.
    MissingStream { media: MediaId, stream: u32 },
    /// The file can't be opened, or a part of it can't be decoded.
    Unreadable {
        media: MediaId,
        stream: u32,
        message: String,
    },
}

impl AudioWarning {
    fn key(&self) -> SourceKey {
        match *self {
            // Reported once, whichever stream was asked for.
            AudioWarning::MissingFile { media } => (media, u32::MAX),
            AudioWarning::MissingStream { media, stream }
            | AudioWarning::Unreadable { media, stream, .. } => (media, stream),
        }
    }
}

impl fmt::Display for AudioWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioWarning::MissingFile { media } => write!(f, "media {media}: the file is missing"),
            AudioWarning::MissingStream { media, stream } => {
                write!(f, "media {media}: the file has no audio stream {stream}")
            }
            AudioWarning::Unreadable { media, message, .. } => {
                write!(f, "media {media}: {message}")
            }
        }
    }
}

/// The open audio files of one mixer, with a small cache of decoded sound. Belongs to one thread.
pub struct AudioSources {
    paths: Arc<HashMap<MediaId, PathBuf>>,
    open: HashMap<SourceKey, Source>,
    warnings: Vec<AudioWarning>,
    /// Already warned about, so a broken file is reported once and not for every block.
    warned: HashSet<SourceKey>,
    clock: u64,
    /// Reused by the mixer.
    scratch: Vec<f32>,
}

struct Source {
    last_used: u64,
    /// `None` if the source can't be opened: silence.
    file: Option<SourceFile>,
}

struct SourceFile {
    path: PathBuf,
    /// FFmpeg's number of the stream.
    stream_index: usize,
    /// The one used last is at the back.
    decoders: Vec<AudioDecoder>,
    /// The one used last is at the back.
    chunks: VecDeque<Chunk>,
    /// First sample after the end of the stream, once a decoder got there.
    end: Option<i64>,
    failures: u32,
}

struct Chunk {
    /// The chunk covers the source samples from `index * CHUNK_FRAMES`.
    index: i64,
    values: Vec<f32>,
}

impl AudioSources {
    /// `paths` says where each media item is right now (see [`crate::timeline::Timeline::media_paths`]).
    pub fn new(paths: Arc<HashMap<MediaId, PathBuf>>) -> AudioSources {
        AudioSources {
            paths,
            open: HashMap::new(),
            warnings: Vec::new(),
            warned: HashSet::new(),
            clock: 0,
            scratch: Vec::new(),
        }
    }

    /// Files may have moved, appeared or gone. What didn't change stays open.
    pub fn set_paths(&mut self, paths: Arc<HashMap<MediaId, PathBuf>>) {
        if Arc::ptr_eq(&self.paths, &paths) {
            return;
        }
        let old = std::mem::replace(&mut self.paths, paths);
        let moved = |media: &MediaId| old.get(media) != self.paths.get(media);
        self.open.retain(|(media, _), _| !moved(media));
        self.warned.retain(|(media, _)| !moved(media));
    }

    /// Gives sources that couldn't be read another chance. Doesn't repeat their warnings.
    pub fn retry_failed(&mut self) {
        self.open.retain(|_, source| source.file.is_some());
    }

    /// What went wrong since the last call. Each problem is reported once per file.
    pub fn take_warnings(&mut self) -> Vec<AudioWarning> {
        std::mem::take(&mut self.warnings)
    }

    fn warn(&mut self, warning: AudioWarning) {
        if self.warned.insert(warning.key()) {
            self.warnings.push(warning);
        }
    }

    /// Copies source samples from number `first` on into `out`, which must be silent before.
    fn read(&mut self, key: SourceKey, first: i64, out: &mut [f32]) {
        let mut n = first;
        let mut rest = out;
        while !rest.is_empty() {
            let index = n.div_euclid(CHUNK_FRAMES);
            let skip = offset(n.rem_euclid(CHUNK_FRAMES));
            let count = rest.len().min(offset(CHUNK_FRAMES) - skip);
            let (part, later) = rest.split_at_mut(count);
            if let Some(values) = self.chunk(key, index) {
                part.copy_from_slice(&values[skip..skip + count]);
            }
            rest = later;
            n = n.saturating_add((count / OUTPUT_CHANNELS) as i64);
        }
    }

    fn sample(&mut self, key: SourceKey, n: i64) -> [f32; 2] {
        let at = offset(n.rem_euclid(CHUNK_FRAMES));
        match self.chunk(key, n.div_euclid(CHUNK_FRAMES)) {
            Some(values) => [values[at], values[at + 1]],
            None => [0.0; 2],
        }
    }

    /// The decoded chunk `index`, from the cache if possible. `None` = silence.
    fn chunk(&mut self, key: SourceKey, index: i64) -> Option<&[f32]> {
        if index < 0 {
            return None;
        }
        self.clock += 1;
        if !self.open.contains_key(&key) {
            self.open_source(key);
        }
        let source = self.open.get_mut(&key)?;
        source.last_used = self.clock;
        let file = source.file.as_mut()?;
        if file.end.is_some_and(|end| index * CHUNK_FRAMES >= end) {
            return None;
        }
        match file.chunks.iter().rposition(|chunk| chunk.index == index) {
            Some(found) if found + 1 == file.chunks.len() => {}
            Some(found) => {
                let chunk = file.chunks.remove(found)?;
                file.chunks.push_back(chunk);
            }
            None => {
                let problem = file.decode_chunk(index);
                let give_up = file.failures >= MAX_FAILURES;
                if let Some(message) = problem {
                    let (media, stream) = key;
                    self.warn(AudioWarning::Unreadable {
                        media,
                        stream,
                        message,
                    });
                    if give_up {
                        self.open.get_mut(&key)?.file = None;
                        return None;
                    }
                }
            }
        }
        let file = self.open.get(&key)?.file.as_ref()?;
        file.chunks.back().map(|chunk| chunk.values.as_slice())
    }

    fn open_source(&mut self, key: SourceKey) {
        if self.open.len() >= OPEN_SOURCES {
            let oldest = self.open.iter().min_by_key(|(_, source)| source.last_used);
            if let Some(oldest) = oldest.map(|(key, _)| *key) {
                self.open.remove(&oldest);
            }
        }
        let file = match self.find_stream(key) {
            Ok(file) => Some(file),
            Err(warning) => {
                self.warn(warning);
                None
            }
        };
        let last_used = self.clock;
        self.open.insert(key, Source { last_used, file });
    }

    fn find_stream(&self, (media, stream): SourceKey) -> Result<SourceFile, AudioWarning> {
        let path = self
            .paths
            .get(&media)
            .filter(|path| path.exists())
            .ok_or(AudioWarning::MissingFile { media })?;
        let info = cts_media::probe(path).map_err(|err| AudioWarning::Unreadable {
            media,
            stream,
            message: err.to_string(),
        })?;
        let audio = usize::try_from(stream)
            .ok()
            .and_then(|stream| info.audio.get(stream))
            .ok_or(AudioWarning::MissingStream { media, stream })?;
        Ok(SourceFile {
            path: path.clone(),
            stream_index: audio.stream_index,
            decoders: Vec::new(),
            chunks: VecDeque::new(),
            end: None,
            failures: 0,
        })
    }
}

impl SourceFile {
    /// Decodes chunk `index` and puts it at the back of the cache. What can't be decoded is silent, and the
    /// reason is returned.
    fn decode_chunk(&mut self, index: i64) -> Option<String> {
        let mut values = if self.chunks.len() >= CHUNKS_PER_SOURCE {
            self.chunks
                .pop_front()
                .map(|chunk| chunk.values)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        values.clear();
        values.resize(offset(CHUNK_FRAMES), 0.0);
        let result = self.decode_into(index * CHUNK_FRAMES, &mut values);
        self.chunks.push_back(Chunk { index, values });
        match result {
            Ok(()) => {
                self.failures = 0;
                None
            }
            Err(err) => {
                self.failures += 1;
                Some(err.to_string())
            }
        }
    }

    fn decode_into(&mut self, first: i64, out: &mut [f32]) -> Result<(), cts_media::MediaError> {
        let start = sample_time(first);
        let mut decoder = match self.decoders.iter().position(|d| d.position() == start) {
            Some(ready) => self.decoders.remove(ready),
            None => {
                let mut decoder = if self.decoders.len() < DECODERS_PER_SOURCE {
                    AudioDecoder::open(&self.path, self.stream_index)?
                } else {
                    self.decoders.remove(0)
                };
                if decoder.position() != start {
                    decoder.seek(start)?;
                }
                decoder
            }
        };
        let mut filled = 0;
        while filled < out.len() {
            match decoder.read(&mut out[filled..])? {
                0 => {
                    let end = first + (filled / OUTPUT_CHANNELS) as i64;
                    self.end = Some(self.end.map_or(end, |known| known.min(end)));
                    break;
                }
                count => filled += count,
            }
        }
        // After an error the decoder is dropped instead: its state is unknown.
        self.decoders.push(decoder);
        Ok(())
    }
}
