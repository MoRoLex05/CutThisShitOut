//! Exact time helpers.
//!
//! Three time domains appear in this spike, and every variable says which one it is in:
//! - **ticks**: media/timeline time, `TICKS_PER_SECOND` per second (ADR 0005). Integer, exact.
//! - **samples**: media audio position at `RATE` (48 kHz). 1 sample = `TICKS_PER_SAMPLE` ticks, exactly.
//! - **mono ns**: wall-clock time, nanoseconds since this process started (`std::time::Instant`,
//!   i.e. CLOCK_MONOTONIC). Only used for "when does something happen on the device / screen".
//!
//! Floating point is only used to print numbers, never to decide which frame to show.

use std::sync::OnceLock;
use std::time::Instant;

/// Ticks per second, from ADR 0005 (divisible by 48000, 44100, 30000/1001, 24, 25, 30, 60, ...).
pub const TICKS_PER_SECOND: i64 = 254_016_000_000;
/// Sample rate of the test clip *and* of the output stream (the spike does not resample).
pub const RATE: u32 = 48_000;
/// 254_016_000_000 / 48_000 = 5_292_000 ticks per sample, no remainder.
pub const TICKS_PER_SAMPLE: i64 = TICKS_PER_SECOND / RATE as i64;
const _: () = assert!(TICKS_PER_SECOND % RATE as i64 == 0);

/// Converts a stream timestamp (`pts` in `num/den` seconds) to ticks, rounding down.
/// i128 inside so `pts * TICKS_PER_SECOND` cannot overflow.
pub fn pts_to_ticks(pts: i64, num: i32, den: i32) -> i64 {
    let n = pts as i128 * TICKS_PER_SECOND as i128 * num as i128;
    n.div_euclid(den as i128) as i64
}

/// Converts a stream timestamp to an audio sample position at `RATE`, rounding down.
pub fn pts_to_samples(pts: i64, num: i32, den: i32) -> i64 {
    let n = pts as i128 * RATE as i128 * num as i128;
    n.div_euclid(den as i128) as i64
}

/// Converts ticks to the FFmpeg AV_TIME_BASE (microseconds) for `avformat_seek_file`, rounding down.
pub fn ticks_to_us(ticks: i64) -> i64 {
    (ticks as i128 * 1_000_000).div_euclid(TICKS_PER_SECOND as i128) as i64
}

/// Nanoseconds since process start, on the monotonic clock.
pub fn mono_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// For printing only.
pub fn ticks_to_ms(ticks: i64) -> f64 {
    ticks as f64 * 1000.0 / TICKS_PER_SECOND as f64
}
