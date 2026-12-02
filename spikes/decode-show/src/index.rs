//! Frame index: the presentation timestamp (PTS) of every frame and whether it is a keyframe,
//! built WITHOUT decoding (ADR 0002). Lookups follow ADR 0002: the frame shown at time t is the
//! frame with the largest PTS <= t.

use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi as ff;
use ffmpeg_next::packet::Ref as _; // brings Packet::as_ptr into scope

/// ADR 0005 time unit: 254,016,000,000 ticks per second (divisible by all common frame rates).
pub const TICKS_PER_SECOND: i64 = 254_016_000_000;

/// The ONE conversion from a stream timestamp to ticks (ADR 0002). Exact for every time base whose
/// denominator divides 254,016,000,000 (1/90000, 1/1000, 1/600, 1/100 ...). Others round down
/// (towards minus infinity), so the result is still deterministic.
pub fn pts_to_ticks(pts: i64, time_base: (i32, i32)) -> i64 {
    let (num, den) = (time_base.0 as i128, time_base.1 as i128);
    (pts as i128 * num * TICKS_PER_SECOND as i128).div_euclid(den) as i64
}

#[derive(Clone, Copy, Debug)]
pub struct FrameEntry {
    /// Presentation time in the stream's time base.
    pub pts: i64,
    /// Decode time in the stream's time base. Used to seek (MP4 demuxers seek by DTS).
    pub dts: i64,
    pub key: bool,
}

pub struct FrameIndex {
    pub time_base: (i32, i32),
    /// Sorted by `pts` (presentation order).
    pub frames: Vec<FrameEntry>,
    /// Packets the container marks "discard" (edit lists); the decoder drops them, so they are
    /// not frames and are not in `frames`.
    pub discarded: usize,
}

impl FrameIndex {
    /// Packet scan: read every packet of the video stream (no decoding) and record its timestamps.
    /// This reads the whole file from disk, so its speed is the disk/page-cache speed.
    pub fn build_by_packet_scan(path: &str) -> Result<Self, ffmpeg::Error> {
        let mut input = ffmpeg::format::input(&path)?;
        let st = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or(ffmpeg::Error::StreamNotFound)?;
        let stream_index = st.index();
        let tb = st.time_base();
        // Tell the demuxer to skip the other streams (audio), so it doesn't hand us their packets.
        // SAFETY: we only change the `discard` field of the streams of our own open input.
        unsafe {
            let ctx = input.as_mut_ptr();
            for i in 0..(*ctx).nb_streams as usize {
                if i != stream_index {
                    (**(*ctx).streams.add(i)).discard = ff::AVDiscard::AVDISCARD_ALL;
                }
            }
        }
        let mut frames = Vec::new();
        let mut discarded = 0;
        let mut packet = ffmpeg::Packet::empty();
        loop {
            match packet.read(&mut input) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => break,
                Err(e) => return Err(e),
            }
            if packet.stream() != stream_index {
                continue;
            }
            // SAFETY: plain field read of the packet we own.
            let flags = unsafe { (*packet.as_ptr()).flags };
            if flags & ff::AV_PKT_FLAG_DISCARD as i32 != 0 {
                discarded += 1;
                continue;
            }
            let (Some(pts), dts) = (packet.pts(), packet.dts()) else {
                // A packet without PTS can't be placed on the time line; none seen in tests.
                continue;
            };
            frames.push(FrameEntry {
                pts,
                dts: dts.unwrap_or(pts),
                key: flags & ff::AV_PKT_FLAG_KEY as i32 != 0,
            });
        }
        frames.sort_by_key(|f| f.pts);
        Ok(FrameIndex {
            time_base: (tb.numerator(), tb.denominator()),
            frames,
            discarded,
        })
    }

    /// Container index (MP4 `moov` box, read when the file is opened): instant, no extra reading.
    /// CAUTION: its timestamps are DTS, not PTS. They are equal only for streams without frame
    /// reordering (no B-frames), so this is just a comparison here, not a replacement.
    pub fn build_from_container_index(path: &str) -> Result<Self, ffmpeg::Error> {
        let input = ffmpeg::format::input(&path)?;
        let st = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or(ffmpeg::Error::StreamNotFound)?;
        let tb = st.time_base();
        let mut frames = Vec::new();
        let mut discarded = 0;
        // SAFETY: index entries belong to the open input and are only read here.
        unsafe {
            let s = st.as_ptr() as *mut ff::AVStream;
            let n = ff::avformat_index_get_entries_count(s);
            for i in 0..n {
                let e = ff::avformat_index_get_entry(s, i);
                if e.is_null() {
                    continue;
                }
                let flags = (*e).flags();
                if flags & ff::AVINDEX_DISCARD_FRAME as i32 != 0 {
                    discarded += 1;
                    continue;
                }
                frames.push(FrameEntry {
                    pts: (*e).timestamp,
                    dts: (*e).timestamp,
                    key: flags & ff::AVINDEX_KEYFRAME as i32 != 0,
                });
            }
        }
        frames.sort_by_key(|f| f.pts);
        Ok(FrameIndex {
            time_base: (tb.numerator(), tb.denominator()),
            frames,
            discarded,
        })
    }

    /// ADR 0002 rule: the frame with the largest PTS <= t. `None` if t is before the first frame.
    pub fn frame_at_ticks(&self, t: i64) -> Option<usize> {
        // partition_point = number of frames whose time is <= t (binary search).
        let n = self
            .frames
            .partition_point(|f| pts_to_ticks(f.pts, self.time_base) <= t);
        n.checked_sub(1)
    }

    /// Nearest keyframe at or before frame `i` (in presentation order).
    pub fn keyframe_at_or_before(&self, i: usize) -> Option<usize> {
        (0..=i).rev().find(|&k| self.frames[k].key)
    }

    pub fn keyframe_count(&self) -> usize {
        self.frames.iter().filter(|f| f.key).count()
    }

    /// Number of frames whose PTS equals the previous frame's PTS (makes "largest PTS <= t" ambiguous).
    pub fn duplicate_pts(&self) -> usize {
        self.frames.windows(2).filter(|w| w[0].pts == w[1].pts).count()
    }
}
