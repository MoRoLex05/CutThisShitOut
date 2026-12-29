//! Decoding one audio stream into 48 kHz stereo `f32` samples, with sample-exact seeking (plan task M3).
//!
//! # The output grid
//!
//! [`AudioDecoder`] hands out audio on a fixed grid: output sample number `n` is the sound at source time
//! `n / 48000` s. Source time is the same everywhere in the workspace: the stream's timestamps converted by
//! [`pts_to_time`], minus the start of the file (ADR 0005, section 2). Where the stream has no audio (before its first sample, in a hole
//! between packets) the decoder hands out silence. So after [`AudioDecoder::seek`]`(t)` the stereo frame number
//! `k` returned by [`AudioDecoder::read`] is always output sample `floor(t × 48000) + k`.
//!
//! # How it works
//!
//! ```text
//! demuxer ─packets─► FFmpeg decoder ─frames (pts)─► run: swresample ─► pending output ─► read()
//! ```
//!
//! - **Priming and edit lists.** Codecs such as AAC, MP3 and Opus put "priming" samples (the encoder delay)
//!   before the real audio. MP4 edit lists, the LAME header of MP3 and Opus' pre-skip say how many to drop,
//!   and FFmpeg's decoder drops them itself (the demuxer attaches "skip samples" to the first packet). For
//!   the timestamps of the remaining frames to be moved along with them, the decoder must know the packet
//!   time base, which `open_stream` sets. Without it, Opus in Ogg comes out 312 samples (6.5 ms, its
//!   pre-skip) early (measured with FFmpeg 9.1). The end padding of the last frame is dropped the same way.
//! - **Runs.** A *run* is a stretch of input whose samples follow each other without holes. It owns one
//!   resampler (`swresample`: any sample format, any channel layout, any rate → packed `f32` at 48 kHz). A
//!   run starts on an input sample whose time is also on the 48 kHz grid (for 44.1 kHz: every 147th input
//!   sample, 3.06 ms), padding the beginning with silence if needed. Because of that, output sample `n` of a
//!   run is exactly at `n / 48000` s, no matter where decoding started; reading the same time twice gives the
//!   same samples. A new run starts when the sample format changes or the timestamps jump by more than
//!   10 ms (a hole or an overlap in the stream).
//! - **Coarse timestamps.** Matroska and WebM store times in milliseconds, which can't name a sample:
//!   after a seek, the first frame's timestamp is up to 0.5 ms (24 samples) off, so a clip that is split
//!   and played on would jump by a few samples at the cut. When the time base is coarser than one sample,
//!   a new run's start is therefore moved to the nearest whole number of frames after the stream's first
//!   frame (AAC: 1024 samples, Opus: usually 960), but only if that is within the timestamp's rounding.
//! - **Mono** is resampled as mono and then copied to both channels (no level change). **More than two
//!   channels** are downmixed by `swresample`'s standard matrix (not normalised, so loud surround audio can
//!   exceed ±1.0).
//! - **Seeking** asks the demuxer for a packet 400 ms before the target, decodes from there and drops
//!   everything before the target. The 400 ms are "pre-roll": the first frames after a jump are incomplete
//!   (AAC overlaps neighbouring frames, MP3 has a bit reservoir, Opus' decoder state needs time to settle),
//!   and the resampler needs input before the target too. With 400 ms, the samples after a seek are the
//!   same as when decoding from the start: bit for bit for PCM, AAC, MP3 and Vorbis, within 4e-7 for Opus
//!   (200 ms left Opus 9e-4 off). If the demuxer lands after the target anyway, the decoder tries again from
//!   further back, and finally decodes from the start of the file. Targets within the first 400 ms of the
//!   stream always decode from the start, so the priming samples are handled exactly as after opening.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use cts_core::time::{Rational, Time};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::ChannelLayout;
use ffmpeg_next::ffi::{AVChannelLayout, AVChannelLayout__bindgen_ty_1, AVChannelOrder};
use ffmpeg_next::format::Sample;
use ffmpeg_next::format::sample::Type as SampleType;
use ffmpeg_next::frame;
use ffmpeg_next::media::Type as Medium;
use ffmpeg_next::software::resampling;

use crate::MediaError;
use crate::input::{file_start, open_input};
use crate::time::{pts_to_time, time_base_from_ffmpeg};

/// Sample rate of everything [`AudioDecoder::read`] returns.
pub const OUTPUT_RATE: u32 = 48_000;

/// Number of channels of everything [`AudioDecoder::read`] returns: left, right, left, right, ...
pub const OUTPUT_CHANNELS: usize = 2;

/// How far before the target a seek starts decoding, in output samples, for each attempt (0.4 s, 2 s, 10 s).
/// After the last attempt the decoder starts from the beginning of the file.
const SEEK_PREROLLS: [i64; 3] = [19_200, 96_000, 480_000];

/// Timestamp jumps up to this many milliseconds are treated as rounding noise, larger ones as a hole or an
/// overlap in the stream.
const GAP_TOLERANCE_MS: i64 = 10;

/// How many damaged packets or frames in a row are skipped before decoding gives up.
const MAX_INVALID_IN_A_ROW: u32 = 100;

/// Room for the resampler's last samples at the end of a run (its internal delay is a few dozen samples).
const FLUSH_CAPACITY: usize = 4_096;

/// Decodes one audio stream of a file to 48 kHz, stereo, interleaved `f32`.
///
/// Not thread-safe to share, but it can be moved to another thread (it is `Send`), e.g. the audio thread
/// of the playback engine. Decoding happens inside [`read`](Self::read) and [`seek`](Self::seek), so never
/// call them on the UI thread.
pub struct AudioDecoder {
    path: PathBuf,
    stream_index: usize,
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Audio,
    time_base: Rational,
    /// The timestamp that is source time 0, see [`file_start`].
    file_start: Time,
    /// The resampler for the current stretch of continuous input, if decoding has started.
    run: Option<Run>,
    /// Output waiting to be read, oldest first.
    pending: VecDeque<Block>,
    /// Number of stereo frames in `pending`.
    pending_frames: usize,
    /// Output sample number just after the last frame in `pending`. `None` after opening until the first
    /// decoded audio decides where the output starts.
    pending_end: Option<i64>,
    /// Output sample number of the first real (not padded) sample decoded since opening or seeking.
    landed: Option<i64>,
    /// Output sample number of the stream's first sample, found when opening.
    stream_start: i64,
    /// Where the stream's first decoded frame ends: input sample number and sample rate. Later frames
    /// usually follow on a grid of equal frame sizes from here (see [`AudioDecoder::snap_to_frame_grid`]).
    first_frame_end: Option<(i64, u32)>,
    /// The demuxer has no more packets and the decoder was told so.
    input_done: bool,
    /// Everything is decoded and resampled. Once `pending` is empty, [`read`](Self::read) returns 0.
    finished: bool,
    invalid_in_a_row: u32,
}

/// A piece of output waiting to be read.
enum Block {
    /// Stereo frames of silence (a hole in the stream, or time before its first sample). Kept as a count,
    /// so seeking far before the start of a stream doesn't fill memory with zeros.
    Silence { frames: usize },
    /// Interleaved stereo samples; `next` is the index of the first value not read yet.
    Samples { values: Vec<f32>, next: usize },
}

/// A stretch of continuous input and the resampler that converts it.
struct Run {
    resampler: resampling::Context,
    source: SourceFormat,
    /// Input sample number (at `source.rate`) of the next sample the resampler gets.
    next_input: i64,
    /// Output sample number of the next sample the resampler puts out.
    next_output: i64,
}

/// What the decoder's frames look like. Two frames with the same `SourceFormat` can go through the same
/// resampler.
///
/// The channel layout is kept as a channel count and mask (FFmpeg's "native order" layouts only), not as
/// `ChannelLayout`, which holds a raw pointer and would make the decoder impossible to send to another thread.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SourceFormat {
    format: Sample,
    rate: u32,
    channels: i32,
    channel_mask: u64,
}

impl AudioDecoder {
    /// Opens stream number `stream_index` of the file at `path` (see [`AudioInfo::stream_index`]) and decodes
    /// its first frames. Reading starts at the stream's first sample, or at time 0 if the stream starts
    /// earlier.
    ///
    /// [`AudioInfo::stream_index`]: crate::AudioInfo::stream_index
    pub fn open(path: &Path, stream_index: usize) -> Result<AudioDecoder, MediaError> {
        let opened = open_stream(path, stream_index)?;
        let mut audio = AudioDecoder {
            path: path.to_owned(),
            stream_index,
            input: opened.input,
            decoder: opened.decoder,
            time_base: opened.time_base,
            file_start: opened.file_start,
            run: None,
            pending: VecDeque::new(),
            pending_frames: 0,
            pending_end: None,
            landed: None,
            stream_start: 0,
            first_frame_end: None,
            input_done: false,
            finished: false,
            invalid_in_a_row: 0,
        };
        audio.decode_until_landed()?;
        audio.stream_start = audio.landed.unwrap_or(0);
        Ok(audio)
    }

    /// Moves to source time `time`: the next sample [`read`](Self::read) returns is the one playing at `time`
    /// (output sample number `floor(time × 48000)`). Before the stream's first sample, and in holes, that is
    /// silence; past the end of the stream, `read` returns 0.
    ///
    /// Fails for negative times.
    pub fn seek(&mut self, time: Time) -> Result<(), MediaError> {
        let target = output_sample_at(time)?;
        for preroll in SEEK_PREROLLS {
            let from = target.saturating_sub(preroll);
            if from <= self.stream_start {
                break;
            }
            if !self.seek_demuxer(from) {
                break;
            }
            self.restart(target);
            self.decode_until_landed()?;
            match self.landed {
                // The demuxer jumped to a packet after the target: try again from further back.
                Some(landed) if landed > target => continue,
                _ => return Ok(()),
            }
        }
        self.rewind(target)
    }

    /// Fills `out` with interleaved stereo samples (left, right, left, ...) at 48 kHz and returns how many
    /// values it wrote. That is `out.len()` (rounded down to an even number) until the end of the stream,
    /// then fewer, then 0. Only whole stereo frames are written; an odd last slot is left untouched.
    pub fn read(&mut self, out: &mut [f32]) -> Result<usize, MediaError> {
        let wanted = out.len() - out.len() % OUTPUT_CHANNELS;
        while self.pending_frames * OUTPUT_CHANNELS < wanted && !self.finished {
            self.decode_step()?;
        }
        let mut written = 0;
        while written < wanted {
            let Some(block) = self.pending.front_mut() else {
                break;
            };
            let room = wanted - written;
            let block_done = match block {
                Block::Silence { frames } => {
                    let count = room.min(*frames * OUTPUT_CHANNELS);
                    out[written..written + count].fill(0.0);
                    *frames -= count / OUTPUT_CHANNELS;
                    written += count;
                    *frames == 0
                }
                Block::Samples { values, next } => {
                    let count = room.min(values.len() - *next);
                    out[written..written + count].copy_from_slice(&values[*next..*next + count]);
                    *next += count;
                    written += count;
                    *next == values.len()
                }
            };
            if block_done {
                self.pending.pop_front();
            }
        }
        self.pending_frames -= written / OUTPUT_CHANNELS;
        Ok(written)
    }

    /// Source time of the next sample [`read`](Self::read) returns.
    pub fn position(&self) -> Time {
        let end = self.pending_end.unwrap_or(self.stream_start);
        let next = end - self.pending_frames as i64;
        // Sample numbers come from valid times, so this can't fail in practice; saturate instead of panicking.
        u64::try_from(next)
            .ok()
            .and_then(|sample| Time::from_samples(sample, OUTPUT_RATE).ok())
            .unwrap_or(Time::MAX)
    }

    /// Source time of the stream's first sample (0 if the stream starts earlier).
    pub fn start(&self) -> Time {
        u64::try_from(self.stream_start)
            .ok()
            .and_then(|sample| Time::from_samples(sample, OUTPUT_RATE).ok())
            .unwrap_or(Time::ZERO)
    }

    // -----------------------------------------------------------------------------------------------------
    // Seeking
    // -----------------------------------------------------------------------------------------------------

    /// Asks the demuxer for the last packet at or before output sample `from`. False if it can't seek.
    fn seek_demuxer(&mut self, from: i64) -> bool {
        // FFmpeg's seek takes microseconds when no stream is given. Rounding down only adds pre-roll.
        // The demuxer counts in the file's own timestamps, not from the start of the file.
        let start = i128::from(self.file_start.ticks()) * 1_000_000;
        let micros = (i128::from(from) * 1_000_000).div_euclid(i128::from(OUTPUT_RATE))
            + start.div_euclid(i128::from(Time::TICKS_PER_SECOND));
        let Ok(micros) = i64::try_from(micros) else {
            return false;
        };
        self.input.seek(micros, ..micros).is_ok()
    }

    /// Opens the file again and decodes from its very beginning up to `target`. This is the one way back to
    /// the start that works for every format, including the priming samples of the first packet.
    fn rewind(&mut self, target: i64) -> Result<(), MediaError> {
        let opened = open_stream(&self.path, self.stream_index)?;
        self.input = opened.input;
        self.decoder = opened.decoder;
        self.restart(target);
        self.decode_until_landed()
    }

    /// Forgets all decoding state; the output will start at output sample `target`.
    fn restart(&mut self, target: i64) {
        self.decoder.flush();
        self.run = None;
        self.pending.clear();
        self.pending_frames = 0;
        self.pending_end = Some(target);
        self.landed = None;
        self.input_done = false;
        self.finished = false;
        self.invalid_in_a_row = 0;
    }

    fn decode_until_landed(&mut self) -> Result<(), MediaError> {
        while self.landed.is_none() && !self.finished {
            self.decode_step()?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------------------
    // Decoding
    // -----------------------------------------------------------------------------------------------------

    /// Reads one packet, decodes it and queues the resulting output. At the end of the file, drains the
    /// decoder and the resampler and sets `finished`.
    fn decode_step(&mut self) -> Result<(), MediaError> {
        if !self.input_done {
            self.send_next_packet()?;
        }
        self.receive_frames()?;
        if self.input_done {
            self.end_run()?;
            self.finished = true;
        }
        Ok(())
    }

    fn send_next_packet(&mut self) -> Result<(), MediaError> {
        let mut packet = ffmpeg::Packet::empty();
        match packet.read(&mut self.input) {
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => {
                self.decoder
                    .send_eof()
                    .map_err(|err| self.decode_error(err))?;
                self.input_done = true;
                return Ok(());
            }
            // A damaged packet: FFmpeg can resync, so skip it (the hole becomes silence).
            Err(ffmpeg::Error::InvalidData) => return self.skip_invalid(),
            Err(err) => {
                return Err(MediaError::Read {
                    path: self.path.clone(),
                    message: err.to_string(),
                });
            }
        }
        if packet.stream() != self.stream_index {
            return Ok(());
        }
        match self.decoder.send_packet(&packet) {
            Ok(()) => Ok(()),
            Err(ffmpeg::Error::InvalidData) => self.skip_invalid(),
            Err(err) => Err(self.decode_error(err)),
        }
    }

    fn receive_frames(&mut self) -> Result<(), MediaError> {
        let mut decoded = frame::Audio::empty();
        loop {
            match self.decoder.receive_frame(&mut decoded) {
                Ok(()) => {
                    self.invalid_in_a_row = 0;
                    self.take_frame(&mut decoded)?;
                }
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                    return Ok(());
                }
                Err(ffmpeg::Error::InvalidData) => self.skip_invalid()?,
                Err(err) => return Err(self.decode_error(err)),
            }
        }
    }

    /// Counts a damaged packet or frame; fails once there are too many in a row.
    fn skip_invalid(&mut self) -> Result<(), MediaError> {
        self.invalid_in_a_row += 1;
        if self.invalid_in_a_row > MAX_INVALID_IN_A_ROW {
            return Err(self.decode_error(ffmpeg::Error::InvalidData));
        }
        Ok(())
    }

    /// Hands one decoded frame to the current run, or starts a new run if the frame doesn't continue it.
    fn take_frame(&mut self, decoded: &mut frame::Audio) -> Result<(), MediaError> {
        if decoded.samples() == 0 {
            return Ok(());
        }
        let source = self.source_format(decoded)?;
        let start = match decoded.pts().or(decoded.timestamp()) {
            Some(pts) => Some(nearest_input_sample(
                pts_to_time(pts, self.time_base)?.checked_sub(self.file_start)?,
                source.rate,
            )),
            None => None,
        };
        let continues_run = match &self.run {
            Some(run) => {
                let tolerance = i64::from(source.rate) * GAP_TOLERANCE_MS / 1000;
                run.source == source
                    && start.is_none_or(|start| (start - run.next_input).abs() <= tolerance)
            }
            None => false,
        };
        if !continues_run {
            let frame_samples = decoded.samples() as i64;
            let start = match start {
                Some(start) => self.snap_to_frame_grid(start, frame_samples, source.rate),
                // A frame without a timestamp continues where the output ends.
                None => output_to_input_sample(self.pending_end.unwrap_or(0), source.rate),
            };
            self.end_run()?;
            self.start_run(source, start)?;
            if self.first_frame_end.is_none() {
                self.first_frame_end = Some((start + frame_samples, source.rate));
            }
        }
        self.feed(decoded)
    }

    /// For containers whose timestamps are coarser than one sample (Matroska and WebM: 1 ms): moves `start`,
    /// an input sample number taken from such a timestamp, to the nearest whole number of `frame_samples`
    /// after the end of the stream's first frame, if that is within the timestamp's rounding. Otherwise (exact
    /// timestamps, frames of varying size, a different rate) returns `start` unchanged.
    fn snap_to_frame_grid(&self, start: i64, frame_samples: i64, rate: u32) -> i64 {
        let Some((grid_origin, grid_rate)) = self.first_frame_end else {
            return start;
        };
        // Samples per unit of the time base, rounded up: 48 for 1/1000 at 48 kHz, 1 or less if exact.
        let unit = i128::from(*self.time_base.numer()) * i128::from(rate);
        let samples_per_unit = -((-unit).div_euclid(i128::from(*self.time_base.denom())));
        if samples_per_unit <= 1 || grid_rate != rate || frame_samples <= 0 {
            return start;
        }
        let frames_after_origin =
            (start - grid_origin + frame_samples / 2).div_euclid(frame_samples);
        let snapped = grid_origin + frames_after_origin * frame_samples;
        // A timestamp rounded to the nearest unit is at most half a unit off (plus one sample of our own
        // rounding).
        let largest_rounding = i64::try_from(samples_per_unit / 2 + 1).unwrap_or(0);
        if (snapped - start).abs() <= largest_rounding {
            snapped
        } else {
            start
        }
    }

    /// Describes a decoded frame. Frames whose channels have no known meaning ("unspecified order", e.g.
    /// some WAV files) get FFmpeg's default layout for their channel count, so the resampler accepts them.
    fn source_format(&self, decoded: &mut frame::Audio) -> Result<SourceFormat, MediaError> {
        let layout = decoded.channel_layout();
        let channels = layout.channels();
        if channels <= 0 || decoded.rate() == 0 {
            return Err(self.unsupported("a frame without channels or sample rate"));
        }
        let channel_mask = match layout.0.order {
            AVChannelOrder::AV_CHANNEL_ORDER_NATIVE => layout.bits(),
            AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC => {
                let default = ChannelLayout::default(channels);
                if default.0.order != AVChannelOrder::AV_CHANNEL_ORDER_NATIVE {
                    return Err(self.unsupported("a channel count without a standard layout"));
                }
                decoded.set_channel_layout(default);
                default.bits()
            }
            _ => return Err(self.unsupported("a custom or ambisonic channel layout")),
        };
        Ok(SourceFormat {
            format: decoded.format(),
            rate: decoded.rate(),
            channels,
            channel_mask,
        })
    }

    /// Starts a new run whose first real input sample is input sample number `start`.
    fn start_run(&mut self, source: SourceFormat, start: i64) -> Result<(), MediaError> {
        let resampler = resampling::Context::get(
            source.format,
            source.layout(),
            source.rate,
            Sample::F32(SampleType::Packed),
            source.output_layout(),
            OUTPUT_RATE,
        )
        .map_err(|err| self.decode_error(err))?;

        // Start on the last input sample at or before `start` that is also on the 48 kHz grid.
        let (input_step, output_step) = grid_steps(source.rate);
        let aligned = start.div_euclid(input_step) * input_step;
        let first_real_output = input_to_output_ceil(start, source.rate);
        if self.pending_end.is_none() {
            // Just opened: the output starts with the stream (but never before time 0).
            self.pending_end = Some(first_real_output.max(0));
        }
        if self.landed.is_none() {
            self.landed = Some(first_real_output);
        }
        self.run = Some(Run {
            resampler,
            source,
            next_input: aligned,
            next_output: aligned / input_step * output_step,
        });
        let padding = start - aligned;
        if padding > 0 {
            let silence = silent_frame(&source, padding as usize);
            self.feed(&silence)?;
        }
        Ok(())
    }

    /// Resamples one frame of the current run and queues the result.
    fn feed(&mut self, input: &frame::Audio) -> Result<(), MediaError> {
        let Some(run) = self.run.as_mut() else {
            return Ok(());
        };
        let rate = i64::from(run.source.rate);
        let buffered = run.resampler.delay().map_or(0, |delay| delay.output);
        let capacity = input.samples() as i64 * i64::from(OUTPUT_RATE) / rate + buffered + 64;
        let mut converted = frame::Audio::new(
            Sample::F32(SampleType::Packed),
            capacity as usize,
            run.source.output_layout(),
        );
        if let Err(err) = run.resampler.run(input, &mut converted) {
            return Err(self.decode_error(err));
        }
        run.next_input += input.samples() as i64;
        let start = run.next_output;
        run.next_output += converted.samples() as i64;
        let channels = run.source.output_channels();
        self.queue_output(start, converted.plane::<f32>(0), channels, None);
        Ok(())
    }

    /// Drains the resampler of the current run, if any, and ends the run.
    fn end_run(&mut self) -> Result<(), MediaError> {
        let Some(mut run) = self.run.take() else {
            return Ok(());
        };
        // The resampler pads its last output with silence; cut it at the end of the real input.
        let real_end = input_to_output_ceil(run.next_input, run.source.rate);
        let channels = run.source.output_channels();
        loop {
            let mut converted = frame::Audio::new(
                Sample::F32(SampleType::Packed),
                FLUSH_CAPACITY,
                run.source.output_layout(),
            );
            if let Err(err) = run.resampler.flush(&mut converted) {
                return Err(self.decode_error(err));
            }
            if converted.samples() == 0 {
                return Ok(());
            }
            let start = run.next_output;
            run.next_output += converted.samples() as i64;
            self.queue_output(start, converted.plane::<f32>(0), channels, Some(real_end));
        }
    }

    /// Queues resampled output that starts at output sample `start`. `samples` is interleaved with
    /// `channels` (1 or 2) values per frame; nothing at or after `limit` is queued.
    ///
    /// Output before the end of the queue (seek pre-roll, overlaps) is dropped; a hole between the end of
    /// the queue and `start` becomes silence.
    fn queue_output(&mut self, start: i64, samples: &[f32], channels: usize, limit: Option<i64>) {
        let queue_end = self.pending_end.unwrap_or(start.max(0));
        let mut end = start + (samples.len() / channels) as i64;
        if let Some(limit) = limit {
            end = end.min(limit);
        }
        if end <= queue_end || end <= start {
            return;
        }
        if start > queue_end {
            let frames = (start - queue_end) as usize;
            self.pending.push_back(Block::Silence { frames });
            self.pending_frames += frames;
        }
        let skip = (queue_end - start).max(0) as usize;
        let take = (end - start) as usize - skip;
        let mut values = Vec::with_capacity(take * OUTPUT_CHANNELS);
        for frame in samples.chunks_exact(channels).skip(skip).take(take) {
            let left = frame[0];
            let right = if channels == 1 { frame[0] } else { frame[1] };
            values.push(left);
            values.push(right);
        }
        self.pending.push_back(Block::Samples { values, next: 0 });
        self.pending_frames += take;
        self.pending_end = Some(end);
    }

    fn decode_error(&self, err: ffmpeg::Error) -> MediaError {
        MediaError::AudioDecode {
            path: self.path.clone(),
            message: err.to_string(),
        }
    }

    fn unsupported(&self, what: &str) -> MediaError {
        MediaError::AudioDecode {
            path: self.path.clone(),
            message: format!("stream {} has {what}", self.stream_index),
        }
    }
}

impl SourceFormat {
    /// The input layout for the resampler (FFmpeg "native order": one bit per speaker position).
    fn layout(&self) -> ChannelLayout {
        ChannelLayout(AVChannelLayout {
            order: AVChannelOrder::AV_CHANNEL_ORDER_NATIVE,
            nb_channels: self.channels,
            u: AVChannelLayout__bindgen_ty_1 {
                mask: self.channel_mask,
            },
            opaque: std::ptr::null_mut(),
        })
    }

    /// Mono stays mono in the resampler and is copied to both channels afterwards, at the same level.
    /// (`swresample` itself would put mono on both channels 3 dB quieter.)
    fn output_channels(&self) -> usize {
        if self.channels == 1 { 1 } else { 2 }
    }

    fn output_layout(&self) -> ChannelLayout {
        if self.channels == 1 {
            ChannelLayout::MONO
        } else {
            ChannelLayout::STEREO
        }
    }
}

/// An opened file with the decoder of one of its audio streams.
struct OpenStream {
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Audio,
    time_base: Rational,
    file_start: Time,
}

/// Opens the file, finds the audio stream and prepares its decoder.
fn open_stream(path: &Path, stream_index: usize) -> Result<OpenStream, MediaError> {
    let (input, _file_size) = open_input(path)?;
    let Some(stream) = input.stream(stream_index) else {
        return Err(MediaError::NoSuchStream {
            path: path.to_owned(),
            stream: stream_index,
        });
    };
    if stream.parameters().medium() != Medium::Audio {
        return Err(MediaError::NotAudio {
            path: path.to_owned(),
            stream: stream_index,
        });
    }
    let time_base = time_base_from_ffmpeg(stream.time_base())?;
    let decode_error = |err: ffmpeg::Error| MediaError::AudioDecode {
        path: path.to_owned(),
        message: err.to_string(),
    };
    let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .map_err(decode_error)?;
    let mut decoder = context.decoder();
    // Needed so the decoder moves frame timestamps along when it drops priming samples (see module docs).
    decoder.set_packet_time_base(stream.time_base());
    let decoder = decoder.audio().map_err(decode_error)?;
    let file_start = file_start(&input)?;
    Ok(OpenStream {
        input,
        decoder,
        time_base,
        file_start,
    })
}

/// A frame of `samples` silent samples in the source's format, used to pad the start of a run.
fn silent_frame(source: &SourceFormat, samples: usize) -> frame::Audio {
    let mut silence = frame::Audio::new(source.format, samples, source.layout());
    silence.set_rate(source.rate);
    // Unsigned 8-bit audio is silent at 128; every other format at 0.
    let silent_byte = if matches!(source.format, Sample::U8(_)) {
        0x80
    } else {
        0
    };
    for plane in 0..silence.planes() {
        silence.data_mut(plane).fill(silent_byte);
    }
    silence
}

/// The output sample playing at `time` (rounded down, ADR 0005). Fails for negative times.
fn output_sample_at(time: Time) -> Result<i64, MediaError> {
    let sample = time.to_samples(OUTPUT_RATE)?;
    // A `Time` is at most about 420 days, which is far below i64::MAX samples.
    Ok(i64::try_from(sample).unwrap_or(i64::MAX))
}

/// `(input_step, output_step)`: the smallest numbers of input and output samples that last exactly the same
/// time. For 44.1 kHz that is (147, 160): 147 / 44100 s = 160 / 48000 s.
fn grid_steps(input_rate: u32) -> (i64, i64) {
    let ratio = Rational::new(i64::from(input_rate), i64::from(OUTPUT_RATE));
    (*ratio.numer(), *ratio.denom())
}

/// Number of the output sample that starts at or after input sample `input` (rounded up).
fn input_to_output_ceil(input: i64, input_rate: u32) -> i64 {
    let numerator = i128::from(input) * i128::from(OUTPUT_RATE);
    let denominator = i128::from(input_rate);
    // Rounding up is rounding down of the negated value, negated.
    let ceil = -((-numerator).div_euclid(denominator));
    i64::try_from(ceil).unwrap_or(i64::MAX)
}

/// The input sample nearest to output sample `output`.
fn output_to_input_sample(output: i64, input_rate: u32) -> i64 {
    let numerator = i128::from(output) * i128::from(input_rate) * 2 + i128::from(OUTPUT_RATE);
    let nearest = numerator.div_euclid(2 * i128::from(OUTPUT_RATE));
    i64::try_from(nearest).unwrap_or(i64::MAX)
}

/// The input sample nearest to `time`. Unlike `Time::to_samples` this works for negative times (frames
/// before an edit list's start) and rounds to the nearest sample, because containers with millisecond
/// timestamps (Matroska) don't put frames exactly on a sample.
fn nearest_input_sample(time: Time, rate: u32) -> i64 {
    let ticks_per_second = i128::from(Time::TICKS_PER_SECOND);
    let numerator = i128::from(time.ticks()) * i128::from(rate) * 2 + ticks_per_second;
    let nearest = numerator.div_euclid(2 * ticks_per_second);
    i64::try_from(nearest).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_steps_match_common_rates() {
        assert_eq!(grid_steps(48_000), (1, 1));
        assert_eq!(grid_steps(44_100), (147, 160));
        assert_eq!(grid_steps(22_050), (147, 320));
        assert_eq!(grid_steps(32_000), (2, 3));
        assert_eq!(grid_steps(96_000), (2, 1));
        assert_eq!(grid_steps(8_000), (1, 6));
    }

    #[test]
    fn output_positions_round_up() {
        assert_eq!(input_to_output_ceil(0, 44_100), 0);
        assert_eq!(input_to_output_ceil(147, 44_100), 160);
        assert_eq!(input_to_output_ceil(1, 44_100), 2); // 1.088 → 2
        assert_eq!(input_to_output_ceil(-1, 44_100), -1); // -1.088 → -1
        assert_eq!(input_to_output_ceil(132_300, 44_100), 144_000);
    }

    #[test]
    fn nearest_input_sample_handles_negative_and_rounding() {
        let rate = 44_100;
        assert_eq!(nearest_input_sample(Time::ZERO, rate), 0);
        let one_sample = Time::from_samples(1, rate).unwrap();
        assert_eq!(nearest_input_sample(one_sample, rate), 1);
        assert_eq!(
            nearest_input_sample(one_sample.checked_neg().unwrap(), rate),
            -1
        );
        // 1 ms at 44.1 kHz is 44.1 samples: nearest is 44.
        let millisecond = Time::from_ticks(Time::TICKS_PER_SECOND / 1000);
        assert_eq!(nearest_input_sample(millisecond, rate), 44);
        assert_eq!(output_to_input_sample(160, rate), 147);
    }

    #[test]
    fn decoder_can_move_to_another_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<AudioDecoder>();
    }
}
