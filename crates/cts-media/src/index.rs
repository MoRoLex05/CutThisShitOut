//! The frame index: the timestamp of every frame of a video stream and where the keyframes are
//! (ADR 0002, "Frame-accurate seeking with VFR").
//!
//! It is built by reading the packets of the file **without decoding** them (a "packet scan"), which is
//! fast (about 1.2 s for a 505 MB phone clip) and is cached on disk as `cache/index/<media-id>.idx`
//! (ADR 0004). The cache is derived data: deleting it is always safe; it is rebuilt.
//!
//! Rules (ADR 0002, ADR 0005 section 2):
//! - The frame shown at source time `t` is the frame with the **largest presentation timestamp (PTS) ≤ t**, give
//!   or take the rounding of the timestamps: one unit of the stream's time base, at most 1 ms. Matroska
//!   stores milliseconds, so the 30 fps frame of 66.67 ms says 67 ms and still has to show at 66.67 ms.
//!   This works the same for constant and variable frame rate.
//! - **Duplicate timestamps:** among frames with the same PTS, the **last one in decode order** is the frame
//!   shown at that time.
//! - The packet scan is the reference. Packets the container marks "discard" (MP4 edit lists) are decoded
//!   but never shown, so they are not frames here, exactly like in `ffprobe -show_frames`.
//! - **PTS is for lookup, DTS (decode timestamp) is for seeking:** the demuxer seeks by DTS, and with frame
//!   reordering (B-frames) the two differ. Both are kept as raw integers in the stream's time base.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use cts_core::fs::atomic_write;
use cts_core::time::{Rational, Time};
use ffmpeg_next as ffmpeg;

use crate::MediaError;
use crate::input::{file_start, open_input};
use crate::probe::MediaInfo;
use crate::raw::packet_is_discarded;
use crate::time::{pts_to_time, time_base_from_ffmpeg};

/// One frame of the stream, as it is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameEntry {
    /// Presentation timestamp in the stream's time base: when the frame is shown.
    pub pts: i64,
    /// Decode timestamp in the stream's time base. Equals `pts` unless frames are reordered (B-frames).
    pub dts: i64,
    /// `pts` as source time: [`pts_to_time`] minus the start of the file.
    pub time: Time,
    /// The packet can be decoded on its own (a seek can start here).
    pub keyframe: bool,
}

/// A place where decoding can start, returned by [`FrameIndex::keyframe_before`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keyframe {
    /// Presentation timestamp in the stream's time base.
    pub pts: i64,
    /// Decode timestamp in the stream's time base: **seek to this value**.
    pub dts: i64,
    /// `pts` as source time: [`pts_to_time`] minus the start of the file.
    pub time: Time,
    /// The container hides this keyframe (MP4 edit list, "discard" flag): it must be decoded so that later
    /// frames can be built from it, but it is never shown and is not one of the [`FrameIndex::frames`].
    pub hidden: bool,
}

/// The frame index of one video stream. See the [module documentation](self) for the rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameIndex {
    stream_index: usize,
    time_base: Rational,
    /// The timestamp that is source time 0, see [`file_start`].
    file_start: Time,
    /// See [`rounding_of`].
    rounding: Time,
    source_size: u64,
    discarded_packets: u64,
    /// Every shown frame, sorted by PTS. Frames with equal PTS keep their decode order.
    frames: Vec<FrameEntry>,
    /// Every keyframe packet (shown or hidden), sorted by PTS the same way.
    keyframes: Vec<Keyframe>,
}

/// A packet's raw facts, before timestamps are converted. Also the unit stored in the index file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RawEntry {
    pts: i64,
    dts: i64,
    keyframe: bool,
}

/// What a packet scan of one stream found. Also used by the probe for animated images.
pub(crate) struct PacketScan {
    /// Shown frames in decode (file) order.
    frames: Vec<RawEntry>,
    /// Keyframes the container hides ("discard" flag), in decode order.
    hidden_keyframes: Vec<RawEntry>,
    /// Number of packets the container marks "discard".
    discarded_packets: u64,
    /// The largest `pts + duration` of a shown frame, if packets carry durations. Exact for GIF, WebP and
    /// APNG, where the duration is the frame's delay; for video prefer the container's duration.
    pub(crate) end_pts: Option<i64>,
    /// Shown packets without a PTS. They are not in `frames`.
    without_pts: usize,
}

/// The most a timestamp may lie after `t` for its frame to be shown at `t` (see [`rounding_of`]). Real rounding is
/// at most a millisecond in the formats we read. A time base of one unit per frame (AVI) is exact although
/// it is coarse; without this limit its frames would show a whole frame early.
const MAX_ROUNDING: Time = Time::from_ticks(Time::TICKS_PER_SECOND / 1000);

/// How far a stored timestamp can be from the real one: one unit of the time base, up to [`MAX_ROUNDING`]. Half a
/// unit comes from rounding the timestamp, the other half from rounding the start it counts from: files cut
/// without re-encoding (`ffmpeg -ss 1.07 -c copy`) and files that start late need both.
/// Rounding down to whole ticks loses nothing, because all times are whole ticks.
fn rounding_of(time_base: Rational) -> Time {
    let unit = i128::from(*time_base.numer()) * i128::from(Time::TICKS_PER_SECOND);
    let unit = unit / i128::from(*time_base.denom());
    Time::from_ticks(unit.min(i128::from(MAX_ROUNDING.ticks())) as i64)
}

/// A file is refused if more than one frame per this many has no timestamp. AVI with reordered frames lacks them for
/// over half of its frames; MPEG program streams (`.mpg`) with a very low bitrate for about one in eight.
const FRAMES_PER_MISSING_PTS: usize = 4;

/// How many invalid packets in a row we skip before giving up (FFmpeg can resync after a damaged packet).
const MAX_INVALID_PACKETS_IN_A_ROW: u32 = 100;

/// Reads the packets of stream `stream` without decoding: all of them, or up to the first one with timestamp
/// `until` or later. `path` is only used in error messages.
pub(crate) fn scan_packets(
    input: &mut ffmpeg::format::context::Input,
    stream: usize,
    path: &Path,
    until: Option<i64>,
    cancel: &AtomicBool,
) -> Result<PacketScan, MediaError> {
    let mut scan = PacketScan {
        frames: Vec::new(),
        hidden_keyframes: Vec::new(),
        discarded_packets: 0,
        end_pts: None,
        without_pts: 0,
    };
    let mut invalid_in_a_row = 0;
    loop {
        // A fresh packet each time: `read` doesn't free what the packet held before.
        let mut packet = ffmpeg::Packet::empty();
        if cancel.load(Ordering::Relaxed) {
            return Err(MediaError::Cancelled);
        }
        match packet.read(input) {
            Ok(()) => invalid_in_a_row = 0,
            Err(ffmpeg::Error::Eof) => break,
            // A damaged packet: FFmpeg can resync, so skip it, but don't spin forever.
            Err(ffmpeg::Error::InvalidData) if invalid_in_a_row < MAX_INVALID_PACKETS_IN_A_ROW => {
                invalid_in_a_row += 1;
                continue;
            }
            Err(err) => {
                return Err(MediaError::Read {
                    path: path.to_owned(),
                    message: err.to_string(),
                });
            }
        }
        if packet.stream() != stream {
            continue;
        }
        // A packet without a PTS can't be placed on the timeline. MP4, Matroska, GIF and WebP always carry one;
        // AVI has none for H.264 and for frames that are stored out of order.
        let Some(pts) = packet.pts() else {
            scan.without_pts += usize::from(!packet_is_discarded(&packet));
            continue;
        };
        let entry = RawEntry {
            pts,
            dts: packet.dts().unwrap_or(pts),
            keyframe: packet.is_key(),
        };
        if packet_is_discarded(&packet) {
            scan.discarded_packets += 1;
            if entry.keyframe {
                scan.hidden_keyframes.push(entry);
            }
            continue;
        }
        if packet.duration() > 0 {
            let end = pts.saturating_add(packet.duration());
            scan.end_pts = Some(scan.end_pts.map_or(end, |old| old.max(end)));
        }
        scan.frames.push(entry);
        if until.is_some_and(|until| pts >= until) {
            break;
        }
    }
    Ok(scan)
}

impl FrameIndex {
    /// Builds the index of video stream `stream` (FFmpeg's stream number) of the file at `path` by reading
    /// all its packets. Takes about as long as reading the file from disk; run it on a background thread.
    pub fn build(path: &Path, stream: usize) -> Result<FrameIndex, MediaError> {
        FrameIndex::build_cancellable(path, stream, &AtomicBool::new(false))
    }

    /// Like [`FrameIndex::build`], but stops with [`MediaError::Cancelled`] soon after `cancel` becomes
    /// true (it is checked before every packet).
    pub fn build_cancellable(
        path: &Path,
        stream: usize,
        cancel: &AtomicBool,
    ) -> Result<FrameIndex, MediaError> {
        FrameIndex::build_until(path, stream, None, cancel)
    }

    /// An index of the beginning of the file only, for a quick look at a file that isn't worth reading
    /// completely. Good for frames well before source time `end`: around it, some can be missing because
    /// packets aren't stored in the order they are shown. Never save it.
    pub fn build_beginning(
        path: &Path,
        stream: usize,
        end: Time,
        cancel: &AtomicBool,
    ) -> Result<FrameIndex, MediaError> {
        FrameIndex::build_until(path, stream, Some(end), cancel)
    }

    fn build_until(
        path: &Path,
        stream: usize,
        end: Option<Time>,
        cancel: &AtomicBool,
    ) -> Result<FrameIndex, MediaError> {
        let (mut input, source_size) = open_input(path)?;
        let time_base = match input.stream(stream) {
            None => {
                return Err(MediaError::NoSuchStream {
                    path: path.to_owned(),
                    stream,
                });
            }
            Some(info) if info.parameters().medium() != ffmpeg::media::Type::Video => {
                return Err(MediaError::NotVideo {
                    path: path.to_owned(),
                    stream,
                });
            }
            Some(info) => time_base_from_ffmpeg(info.time_base())?,
        };
        let start = file_start(&input)?;
        let until = end.map(|end| {
            let ticks = i128::from(start.ticks()) + i128::from(end.ticks());
            let unit = i128::from(*time_base.numer()) * i128::from(Time::TICKS_PER_SECOND);
            let pts = ticks * i128::from(*time_base.denom()) / unit;
            i64::try_from(pts).unwrap_or(i64::MAX)
        });
        let scan = scan_packets(&mut input, stream, path, until, cancel)?;
        // Otherwise the video would play with most of its frames missing, without a word.
        if scan.without_pts * FRAMES_PER_MISSING_PTS > scan.frames.len() + scan.without_pts {
            return Err(MediaError::NoTimestamps {
                path: path.to_owned(),
            });
        }
        FrameIndex::from_scan(stream, time_base, start, source_size, scan)
    }

    /// Puts an index together from a packet scan.
    pub(crate) fn from_scan(
        stream_index: usize,
        time_base: Rational,
        file_start: Time,
        source_size: u64,
        scan: PacketScan,
    ) -> Result<FrameIndex, MediaError> {
        FrameIndex::from_parts(
            stream_index,
            time_base,
            file_start,
            source_size,
            scan.discarded_packets,
            scan.frames,
            scan.hidden_keyframes,
        )
    }

    /// Puts an index together from raw packet facts. Both [`FrameIndex::build`] and [`FrameIndex::load`] end
    /// here, so a loaded index is always exactly what a fresh build of the same file would give.
    fn from_parts(
        stream_index: usize,
        time_base: Rational,
        file_start: Time,
        source_size: u64,
        discarded_packets: u64,
        mut raw_frames: Vec<RawEntry>,
        hidden_keyframes: Vec<RawEntry>,
    ) -> Result<FrameIndex, MediaError> {
        // `sort_by_key` is stable: frames with equal PTS keep their decode order, so the last of them comes
        // last. That is what makes "the last one in decode order wins" work in `frame_at`.
        raw_frames.sort_by_key(|raw| raw.pts);

        let mut frames = Vec::with_capacity(raw_frames.len());
        for raw in &raw_frames {
            frames.push(FrameEntry {
                pts: raw.pts,
                dts: raw.dts,
                time: pts_to_time(raw.pts, time_base)?.checked_sub(file_start)?,
                keyframe: raw.keyframe,
            });
        }

        let mut keyframes = Vec::new();
        for raw in &raw_frames {
            if raw.keyframe {
                keyframes.push((raw, false));
            }
        }
        for raw in &hidden_keyframes {
            keyframes.push((raw, true));
        }
        keyframes.sort_by_key(|(raw, _)| raw.pts);
        let mut keyframe_list = Vec::with_capacity(keyframes.len());
        for (raw, hidden) in keyframes {
            keyframe_list.push(Keyframe {
                pts: raw.pts,
                dts: raw.dts,
                time: pts_to_time(raw.pts, time_base)?.checked_sub(file_start)?,
                hidden,
            });
        }

        Ok(FrameIndex {
            stream_index,
            time_base,
            file_start,
            rounding: rounding_of(time_base),
            source_size,
            discarded_packets,
            frames,
            keyframes: keyframe_list,
        })
    }

    /// The frame shown at source time `t`: the position (in [`FrameIndex::frames`]) of the frame with the
    /// largest timestamp ≤ `t`, allowing for rounded timestamps (see the [module documentation](self)). This is
    /// the only place that picks a frame for a time. With duplicate timestamps, the last of them in decode order.
    ///
    /// `None` if `t` is before the first frame. A `t` after the last frame gives the last frame; limiting
    /// `t` to the clip's duration is the caller's job.
    pub fn frame_at(&self, t: Time) -> Option<usize> {
        let latest = t.checked_add(self.rounding).unwrap_or(Time::MAX);
        // `partition_point` is a binary search: it returns how many frames have `time <= latest`.
        let count = self.frames.partition_point(|frame| frame.time <= latest);
        count.checked_sub(1)
    }

    /// Where to start decoding to show the frame at source time `t`: the last keyframe, in presentation
    /// order, whose timestamp is ≤ that frame's timestamp. Hidden keyframes count, because a stream cut by
    /// an MP4 edit list can start with frames that need them. Seek to its `dts`, then decode forward and
    /// drop frames until the target's PTS is reached (ADR 0002).
    ///
    /// `None` if no frame is shown at `t` ([`FrameIndex::frame_at`] is `None`) or no keyframe comes before
    /// that frame (a damaged stream start); then decode from the start of the file.
    pub fn keyframe_before(&self, t: Time) -> Option<Keyframe> {
        let target = self.frames[self.frame_at(t)?];
        let count = self.keyframes.partition_point(|key| key.pts <= target.pts);
        let position = count.checked_sub(1)?;
        Some(self.keyframes[position])
    }

    /// Every shown frame, sorted by presentation time.
    pub fn frames(&self) -> &[FrameEntry] {
        &self.frames
    }

    /// Every keyframe packet (shown and hidden), sorted by presentation time.
    pub fn keyframes(&self) -> &[Keyframe] {
        &self.keyframes
    }

    /// Number of shown frames. Equals the number of frames `ffprobe -show_frames` lists.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// True if the stream has no frames at all.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// FFmpeg's number of the indexed stream.
    pub fn stream_index(&self) -> usize {
        self.stream_index
    }

    /// The stream's time base: one timestamp unit lasts this many seconds.
    pub fn time_base(&self) -> Rational {
        self.time_base
    }

    /// The stream timestamp that is source time 0.
    pub(crate) fn file_start(&self) -> Time {
        self.file_start
    }

    /// Whether this can be the index of stream `stream` of the probed file: same stream, size and start. It doesn't
    /// notice a file that was changed and kept its size.
    pub fn belongs_to(&self, info: &MediaInfo, stream: usize) -> bool {
        self.stream_index == stream
            && self.source_size == info.file_size
            && self.file_start == info.file_start
    }

    /// Size in bytes of the file the index was built from. If the file now has another size, the index is
    /// stale and must be rebuilt.
    pub fn source_size(&self) -> u64 {
        self.source_size
    }

    /// Number of packets the container marks "discard" (decoded, never shown).
    pub fn discarded_packets(&self) -> u64 {
        self.discarded_packets
    }

    /// Number of frames whose timestamp equals the previous frame's (0 in normal files).
    pub fn duplicate_timestamps(&self) -> usize {
        self.frames
            .windows(2)
            .filter(|pair| pair[0].pts == pair[1].pts)
            .count()
    }

    /// True if the gaps between frames are not all the same length. Exact, unlike the probe's guess.
    ///
    /// Gaps that differ by one time base unit still count as constant: a 29.97 fps clip in a 1/1000 time
    /// base has gaps of 33 and 34 units, because 33.367 ms is not a whole number of milliseconds.
    pub fn is_variable_rate(&self) -> bool {
        let mut smallest = i64::MAX;
        let mut largest = i64::MIN;
        for pair in self.frames.windows(2) {
            let gap = pair[1].pts.saturating_sub(pair[0].pts);
            smallest = smallest.min(gap);
            largest = largest.max(gap);
        }
        // With fewer than two gaps nothing can vary (and `smallest > largest` still).
        self.frames.len() >= 3 && largest.saturating_sub(smallest) > 1
    }

    /// The longest group of pictures: the most frames, in presentation order, from one shown keyframe up to
    /// (not including) the next. Frames before the first shown keyframe count as a group too.
    pub fn longest_gop_frames(&self) -> usize {
        let mut longest = 0;
        let mut current = 0;
        for frame in &self.frames {
            if frame.keyframe && current > 0 {
                longest = longest.max(current);
                current = 0;
            }
            current += 1;
        }
        longest.max(current)
    }

    /// The longest time between two consecutive keyframes, or `None` with fewer than two keyframes. Long
    /// gaps make seeking slow (a reason to make a proxy, ADR 0002).
    pub fn longest_keyframe_interval(&self) -> Option<Time> {
        let mut longest: Option<Time> = None;
        for pair in self.keyframes.windows(2) {
            let gap = pair[1].time.checked_sub(pair[0].time).ok()?;
            longest = Some(longest.map_or(gap, |old| old.max(gap)));
        }
        longest
    }
}

// -------------------------------------------------------------------------------------------------------
// The index file
// -------------------------------------------------------------------------------------------------------
//
// Layout, all numbers little-endian:
//
// | Bytes | Field                                                     |
// |-------|-----------------------------------------------------------|
// | 8     | magic `CTSFIDX\0`                                         |
// | 4     | u32 format version (2)                                    |
// | 4     | u32 stream index                                          |
// | 8 + 8 | i64 time base numerator, i64 denominator                  |
// | 8     | i64 start of the file (source time 0) in ticks            |
// | 8     | u64 source file size in bytes                             |
// | 8     | u64 discarded packets                                     |
// | 8     | u64 number of shown frames `F`                            |
// | 8     | u64 number of hidden keyframes `H`                        |
// | F×17  | shown frames, sorted by PTS: i64 pts, i64 dts, u8 flags   |
// | H×17  | hidden keyframes, by PTS: i64 pts, i64 dts, u8 flags      |
//
// Flags: bit 0 = keyframe; the other bits must be 0. Times are not stored: they are recomputed with
// `pts_to_time` on load, so the file holds only the facts read from the media file.

/// First bytes of every index file.
const MAGIC: [u8; 8] = *b"CTSFIDX\0";
/// Bumped whenever the layout or the meaning changes. Files of another version are rejected and rebuilt.
/// Version 2 added the start of the file.
const FORMAT_VERSION: u32 = 2;
/// Bytes of the fixed header before the entries.
const HEADER_LEN: usize = 8 + 4 + 4 + 8 + 8 + 8 + 8 + 8 + 8 + 8;
/// Bytes per stored entry.
const ENTRY_LEN: usize = 8 + 8 + 1;
const FLAG_KEYFRAME: u8 = 1;

impl FrameIndex {
    /// Writes the index to `path` (normally `cache/index/<media-id>.idx`), all or nothing: a crash during
    /// the save leaves either the old file or the new one (`cts_core::fs::atomic_write`). The folder must
    /// exist.
    pub fn save(&self, path: &Path) -> Result<(), MediaError> {
        atomic_write(path, &self.to_bytes()).map_err(|source| MediaError::Io {
            path: path.to_owned(),
            source,
        })
    }

    /// Reads an index written by [`FrameIndex::save`]. A damaged file or one of another format version gives
    /// [`MediaError::BadIndexFile`]; the caller should then rebuild the index.
    pub fn load(path: &Path) -> Result<FrameIndex, MediaError> {
        let bytes = std::fs::read(path).map_err(|source| MediaError::Io {
            path: path.to_owned(),
            source,
        })?;
        FrameIndex::decode(&bytes).map_err(|err| match err {
            DecodeError::Bad(reason) => MediaError::BadIndexFile {
                path: path.to_owned(),
                reason,
            },
            DecodeError::Media(err) => err,
        })
    }

    /// The index in the file format described above.
    fn to_bytes(&self) -> Vec<u8> {
        let hidden: Vec<&Keyframe> = self.keyframes.iter().filter(|key| key.hidden).collect();
        let mut out =
            Vec::with_capacity(HEADER_LEN + (self.frames.len() + hidden.len()) * ENTRY_LEN);

        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        // Stream numbers are small (FFmpeg stores them as int), so this never saturates in practice.
        let stream = u32::try_from(self.stream_index).unwrap_or(u32::MAX);
        out.extend_from_slice(&stream.to_le_bytes());
        out.extend_from_slice(&self.time_base.numer().to_le_bytes());
        out.extend_from_slice(&self.time_base.denom().to_le_bytes());
        out.extend_from_slice(&self.file_start.ticks().to_le_bytes());
        out.extend_from_slice(&self.source_size.to_le_bytes());
        out.extend_from_slice(&self.discarded_packets.to_le_bytes());
        out.extend_from_slice(&(self.frames.len() as u64).to_le_bytes());
        out.extend_from_slice(&(hidden.len() as u64).to_le_bytes());

        for frame in &self.frames {
            write_entry(&mut out, frame.pts, frame.dts, frame.keyframe);
        }
        for key in hidden {
            write_entry(&mut out, key.pts, key.dts, true);
        }
        out
    }

    /// Reads the file format described above.
    fn decode(bytes: &[u8]) -> Result<FrameIndex, DecodeError> {
        let mut reader = ByteReader::new(bytes);

        if reader.take(8)? != MAGIC {
            return Err(DecodeError::bad(
                "not a frame index file (wrong magic bytes)",
            ));
        }
        let version = reader.u32()?;
        if version != FORMAT_VERSION {
            return Err(DecodeError::Bad(format!(
                "format version {version}, this program reads version {FORMAT_VERSION}"
            )));
        }
        let stream_index = reader.u32()? as usize;
        let time_base_num = reader.i64()?;
        let time_base_den = reader.i64()?;
        if time_base_num <= 0 || time_base_den <= 0 {
            return Err(DecodeError::bad("invalid time base"));
        }
        let time_base = Rational::new(time_base_num, time_base_den);
        let file_start = Time::from_ticks(reader.i64()?);
        let source_size = reader.u64()?;
        let discarded_packets = reader.u64()?;
        let frame_count = reader.u64()?;
        let hidden_count = reader.u64()?;

        // Check the length before allocating, so a damaged count can't make us reserve huge amounts of memory.
        let expected_len = frame_count
            .checked_add(hidden_count)
            .and_then(|count| count.checked_mul(ENTRY_LEN as u64))
            .and_then(|len| len.checked_add(HEADER_LEN as u64));
        if expected_len != Some(bytes.len() as u64) {
            return Err(DecodeError::bad(
                "file length doesn't match the frame counts",
            ));
        }

        let mut frames = Vec::with_capacity(frame_count as usize);
        for _ in 0..frame_count {
            frames.push(reader.entry()?);
        }
        let mut hidden_keyframes = Vec::with_capacity(hidden_count as usize);
        for _ in 0..hidden_count {
            let entry = reader.entry()?;
            if !entry.keyframe {
                return Err(DecodeError::bad(
                    "a hidden keyframe entry is not marked as keyframe",
                ));
            }
            hidden_keyframes.push(entry);
        }

        FrameIndex::from_parts(
            stream_index,
            time_base,
            file_start,
            source_size,
            discarded_packets,
            frames,
            hidden_keyframes,
        )
        .map_err(DecodeError::Media)
    }
}

fn write_entry(out: &mut Vec<u8>, pts: i64, dts: i64, keyframe: bool) {
    out.extend_from_slice(&pts.to_le_bytes());
    out.extend_from_slice(&dts.to_le_bytes());
    out.push(if keyframe { FLAG_KEYFRAME } else { 0 });
}

/// Why decoding index bytes failed: a damaged file, or a timestamp that doesn't convert.
#[derive(Debug)]
enum DecodeError {
    Bad(String),
    Media(MediaError),
}

impl DecodeError {
    fn bad(reason: &str) -> DecodeError {
        DecodeError::Bad(reason.to_owned())
    }
}

/// Reads little-endian numbers from a byte slice, front to back.
struct ByteReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> ByteReader<'a> {
    fn new(bytes: &'a [u8]) -> ByteReader<'a> {
        ByteReader { bytes, position: 0 }
    }

    /// The next `len` bytes, or an error if the file ends first.
    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.position.checked_add(len);
        match end.and_then(|end| self.bytes.get(self.position..end)) {
            Some(slice) => {
                self.position += len;
                Ok(slice)
            }
            None => Err(DecodeError::bad("the file ends too early")),
        }
    }

    /// The next `N` bytes as a fixed-size array.
    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let slice = self.take(N)?;
        // `take` returned exactly N bytes, so this conversion cannot fail.
        Ok(slice.try_into().expect("take returned N bytes"))
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn entry(&mut self) -> Result<RawEntry, DecodeError> {
        let pts = self.i64()?;
        let dts = self.i64()?;
        let flags = self.u8()?;
        if flags & !FLAG_KEYFRAME != 0 {
            return Err(DecodeError::bad("unknown flag bits in a frame entry"));
        }
        Ok(RawEntry {
            pts,
            dts,
            keyframe: flags & FLAG_KEYFRAME != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TPS: i64 = Time::TICKS_PER_SECOND;

    fn raw(pts: i64, dts: i64, keyframe: bool) -> RawEntry {
        RawEntry { pts, dts, keyframe }
    }

    /// Time base 1/1000: timestamps are milliseconds.
    fn ms(value: i64) -> Time {
        Time::from_ticks(value * (TPS / 1000))
    }

    fn index(frames: Vec<RawEntry>, hidden: Vec<RawEntry>) -> FrameIndex {
        FrameIndex::from_parts(
            0,
            Rational::new(1, 1000),
            Time::ZERO,
            1234,
            hidden.len() as u64,
            frames,
            hidden,
        )
        .unwrap()
    }

    /// Frames at 0, 40, 80, 80 (duplicate), 120 ms in decode order, keyframes at 0 and 80 (first copy).
    fn with_duplicate() -> FrameIndex {
        index(
            vec![
                raw(0, 0, true),
                raw(40, 40, false),
                raw(80, 80, true),
                raw(80, 81, false),
                raw(120, 120, false),
            ],
            vec![],
        )
    }

    #[test]
    fn frame_at_picks_largest_timestamp_not_after_t() {
        let index = with_duplicate();
        assert_eq!(index.frame_at(ms(-2)), None);
        assert_eq!(index.frame_at(ms(0)), Some(0));
        assert_eq!(index.frame_at(ms(38)), Some(0));
        assert_eq!(index.frame_at(ms(40)), Some(1));
        assert_eq!(index.frame_at(ms(1000)), Some(4));
    }

    #[test]
    fn a_timestamp_may_be_one_unit_late() {
        // Milliseconds: frame 1 (40 ms) shows from 39 ms.
        let index = with_duplicate();
        let from = ms(39).ticks();
        assert_eq!(index.frame_at(Time::from_ticks(from)), Some(1));
        assert_eq!(index.frame_at(Time::from_ticks(from - 1)), Some(0));

        let rounding = |num, den| rounding_of(Rational::new(num, den)).ticks();
        assert_eq!(rounding(1, 1000), TPS / 1000);
        assert_eq!(rounding(1, 90_000), TPS / 90_000);
        // One unit per frame: limited to 1 ms, not a whole frame.
        assert_eq!(rounding(1, 30), TPS / 1000);
        assert_eq!(rounding(1001, 30_000), TPS / 1000);
        assert_eq!(rounding(i64::MAX, 1), TPS / 1000);
        assert_eq!(rounding(1, i64::MAX), 0);
    }

    #[test]
    fn duplicate_timestamps_last_in_decode_order_wins() {
        let index = with_duplicate();
        let shown = index.frame_at(ms(80)).unwrap();
        assert_eq!(shown, 3);
        // The second frame with PTS 80 is the one decoded later (DTS 81).
        assert_eq!(index.frames()[shown].dts, 81);
        assert_eq!(index.frame_at(ms(118)), Some(3));
        assert_eq!(index.duplicate_timestamps(), 1);
    }

    #[test]
    fn frames_are_sorted_by_pts_keeping_decode_order_for_ties() {
        // B-frame style decode order: I0 P3 B1 B2, then a duplicate PTS pair.
        let index = index(
            vec![
                raw(0, -2, true),
                raw(3, -1, false),
                raw(1, 0, false),
                raw(2, 1, false),
                raw(5, 2, false),
                raw(5, 3, false),
            ],
            vec![],
        );
        let order: Vec<(i64, i64)> = index.frames().iter().map(|f| (f.pts, f.dts)).collect();
        assert_eq!(
            order,
            vec![(0, -2), (1, 0), (2, 1), (3, -1), (5, 2), (5, 3)]
        );
    }

    #[test]
    fn keyframe_before_uses_presentation_order() {
        let index = with_duplicate();
        assert_eq!(index.keyframe_before(ms(-5)), None);
        assert_eq!(index.keyframe_before(ms(78)).unwrap().pts, 0);
        let key = index.keyframe_before(ms(80)).unwrap();
        assert_eq!((key.pts, key.dts, key.hidden), (80, 80, false));
        assert_eq!(index.keyframe_before(ms(5000)).unwrap().pts, 80);
    }

    #[test]
    fn hidden_keyframe_is_the_seek_point_for_frames_cut_by_an_edit_list() {
        // An MP4 cut by stream copy: the keyframe at -300 ms is hidden, the first shown frame (0 ms) isn't
        // a keyframe. Showing 0 ms needs decoding from the hidden keyframe.
        let index = index(
            vec![raw(0, -100, false), raw(100, 0, false), raw(200, 100, true)],
            vec![raw(-300, -400, true)],
        );
        assert_eq!(index.len(), 3);
        let key = index.keyframe_before(ms(0)).unwrap();
        assert_eq!((key.pts, key.dts, key.hidden), (-300, -400, true));
        assert_eq!(index.keyframe_before(ms(250)).unwrap().pts, 200);
        // Hidden frames are never shown.
        assert_eq!(index.frame_at(ms(-300)), None);
    }

    #[test]
    fn variable_rate_detection() {
        let cfr = index(
            (0..10).map(|n| raw(n * 40, n * 40, n == 0)).collect(),
            vec![],
        );
        assert!(!cfr.is_variable_rate());
        // 29.97 fps in milliseconds: gaps of 33 and 34 are still constant rate.
        let ntsc = index(
            (0..10).map(|n| raw(n * 1001 / 30, 0, n == 0)).collect(),
            vec![],
        );
        assert!(!ntsc.is_variable_rate());
        let vfr = index(
            vec![raw(0, 0, true), raw(33, 0, false), raw(80, 0, false)],
            vec![],
        );
        assert!(vfr.is_variable_rate());
    }

    #[test]
    fn gop_statistics() {
        let index = index(
            (0..10).map(|n| raw(n * 100, n * 100, n % 4 == 0)).collect(),
            vec![],
        );
        // Keyframes at frames 0, 4, 8: groups of 4, 4, 2.
        assert_eq!(index.longest_gop_frames(), 4);
        assert_eq!(index.longest_keyframe_interval(), Some(ms(400)));
    }

    #[test]
    fn save_and_load_round_trip() {
        let original = index(
            vec![raw(0, -100, false), raw(100, 0, false), raw(100, 50, true)],
            vec![raw(-300, -400, true)],
        );
        let bytes = original.to_bytes();
        assert_eq!(bytes.len(), HEADER_LEN + 4 * ENTRY_LEN);
        assert_eq!(FrameIndex::decode(&bytes).unwrap(), original);
    }

    #[test]
    fn damaged_files_are_rejected() {
        let good = with_duplicate().to_bytes();

        let mut wrong_magic = good.clone();
        wrong_magic[0] = b'X';
        let mut wrong_version = good.clone();
        wrong_version[8] = 1;
        let mut bad_flags = good.clone();
        let last = bad_flags.len() - 1;
        bad_flags[last] = 0x80;
        let mut zero_time_base = good.clone();
        zero_time_base[24..32].copy_from_slice(&0_i64.to_le_bytes());
        let mut huge_count = good.clone();
        huge_count[56..64].copy_from_slice(&u64::MAX.to_le_bytes());

        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("truncated", good[..good.len() - 1].to_vec()),
            ("extra byte", [good.as_slice(), &[0]].concat()),
            ("magic", wrong_magic),
            ("version", wrong_version),
            ("flags", bad_flags),
            ("time base", zero_time_base),
            ("count", huge_count),
        ];
        for (name, bytes) in cases {
            let result = FrameIndex::decode(&bytes);
            assert!(
                matches!(result, Err(DecodeError::Bad(_))),
                "{name}: {result:?}"
            );
        }
    }

    #[test]
    fn save_and_load_files() {
        let dir = std::env::temp_dir().join(format!("cts-media-index-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("0123456789abcdef.idx");
        let original = with_duplicate();
        original.save(&path).unwrap();
        assert_eq!(FrameIndex::load(&path).unwrap(), original);
        // Saving again replaces the file.
        let other = index(vec![raw(0, 0, true)], vec![]);
        other.save(&path).unwrap();
        assert_eq!(FrameIndex::load(&path).unwrap(), other);

        let missing = FrameIndex::load(&dir.join("missing.idx"));
        assert!(matches!(missing, Err(MediaError::Io { .. })));

        std::fs::write(&path, b"not an index").unwrap();
        match FrameIndex::load(&path) {
            Err(MediaError::BadIndexFile { path: reported, .. }) => assert_eq!(reported, path),
            other => panic!("expected BadIndexFile, got {other:?}"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
