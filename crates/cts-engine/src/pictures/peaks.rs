//! The outline of a sound: how far it swings in each short stretch.

use cts_core::time::Time;
use cts_media::audio::{OUTPUT_CHANNELS, OUTPUT_RATE};

/// How many samples one entry of the finest level covers (5.3 ms).
const FINEST: usize = 256;
/// How many interleaved values that is.
pub(super) const VALUES_PER_ENTRY: usize = FINEST * OUTPUT_CHANNELS;
/// How many entries one entry of the next level covers.
const STEP: usize = 16;

/// Lowest and highest value, -127 to 127 for -1.0 to 1.0. Left and right share one outline.
pub(super) type Entry = [i8; 2];

/// The outline of a whole sound stream from source time 0, about 1.4 MB for an hour.
#[derive(Clone, Debug, PartialEq)]
pub struct Peaks {
    /// Finest first; each level covers the same time with a sixteenth of the entries.
    levels: Vec<Vec<Entry>>,
}

impl Peaks {
    pub(super) fn new(finest: Vec<Entry>) -> Peaks {
        let mut levels = vec![finest];
        while let Some(last) = levels.last().filter(|last| last.len() > STEP) {
            let coarser = last.chunks(STEP).map(join).collect();
            levels.push(coarser);
        }
        Peaks { levels }
    }

    /// Interleaved stereo samples, at most [`VALUES_PER_ENTRY`], to one entry. Louder than 1.0 counts as 1.0.
    pub(super) fn entry(samples: &[f32]) -> Entry {
        let first = samples.first().copied().unwrap_or_default();
        let (low, high) = samples.iter().fold((first, first), |(low, high), &value| {
            (low.min(value), high.max(value))
        });
        // `as` turns NaN into 0.
        [low, high].map(|value| (value.clamp(-1.0, 1.0) * 127.0).round() as i8)
    }

    /// The finest level; the others are quick to compute.
    pub(super) fn to_bytes(&self) -> Vec<u8> {
        self.levels[0]
            .as_flattened()
            .iter()
            .map(|v| *v as u8)
            .collect()
    }

    pub(super) fn from_bytes(bytes: &[u8]) -> Peaks {
        let (entries, _) = bytes.as_chunks::<2>();
        Peaks::new(entries.iter().map(|e| e.map(|v| v as i8)).collect())
    }

    /// Lowest and highest value (-1.0 to 1.0) in the source range `from..to`. Silent before the start and after the end
    /// of the sound. The cost doesn't depend on the length.
    pub fn range(&self, from: Time, to: Time) -> [f32; 2] {
        let (from, to) = (i128::from(from.ticks()), i128::from(to.ticks()));
        // The coarsest level with at least four entries in the range, so that what lies on the border between two
        // neighbouring ranges doesn't move visibly.
        let mut level = 0;
        let mut ticks =
            FINEST as i128 * i128::from(Time::TICKS_PER_SECOND) / i128::from(OUTPUT_RATE);
        while level + 1 < self.levels.len() && ticks * STEP as i128 * 4 <= to - from {
            level += 1;
            ticks *= STEP as i128;
        }
        let entries = &self.levels[level];
        let place = |entry: i128| entry.clamp(0, entries.len() as i128) as usize;
        // Each entry belongs to one of several neighbouring ranges, except when they are so short that they share one.
        let (start, end) = (from.div_euclid(ticks), to.div_euclid(ticks));
        let part = &entries[place(start)..place(end.max(start + 1))];
        join(part).map(|value| f32::from(value) / 127.0)
    }
}

/// Silence for no entries.
fn join(entries: &[Entry]) -> Entry {
    entries
        .iter()
        .copied()
        .reduce(|a, b| [a[0].min(b[0]), a[1].max(b[1])])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(count: i64) -> Time {
        Time::from_ticks(count * (Time::TICKS_PER_SECOND / i64::from(OUTPUT_RATE)))
    }

    /// `from..to` in `count` equal parts.
    fn columns(peaks: &Peaks, from: Time, to: Time, count: u32) -> Vec<[f32; 2]> {
        let length = i128::from(to.ticks()) - i128::from(from.ticks());
        let border = |n: u32| {
            let ticks = i128::from(from.ticks()) + length * i128::from(n) / i128::from(count);
            Time::from_ticks(ticks as i64)
        };
        (0..count)
            .map(|n| peaks.range(border(n), border(n + 1)))
            .collect()
    }

    #[test]
    fn ranges_find_a_click_at_every_zoom() {
        // Ten minutes of silence with a click in entry 70,000.
        let mut finest = vec![[0, 0]; 112_500];
        finest[70_000] = [-127, 64];
        let peaks = Peaks::new(finest);
        assert_eq!(peaks.levels.len(), 5);
        let click = 70_000 * FINEST as i64;
        let all = samples(112_500 * FINEST as i64);
        for (from, to, count) in [
            (Time::ZERO, all, 1000_u32),
            (Time::ZERO, all, 7),
            (samples(click - 48_000), samples(click + 48_000), 500),
            (samples(click - 100), samples(click + 300), 40),
        ] {
            let found = columns(&peaks, from, to, count);
            let length = to.ticks() - from.ticks();
            let expected = (samples(click).ticks() - from.ticks()) as i128 * i128::from(count)
                / i128::from(length);
            let loud: Vec<usize> = (0..found.len()).filter(|&i| found[i][0] == -1.0).collect();
            let near = loud.iter().any(|&i| (i as i128 - expected).abs() <= 1);
            assert!(near, "{loud:?} {expected}");
            // Zoomed in, the click is as wide as its entry.
            assert!(
                loud.len()
                    <= match count {
                        40 => 27,
                        500 => 2,
                        _ => 1,
                    },
                "{loud:?}"
            );
        }
    }

    #[test]
    fn outside_is_silent_and_odd_ranges_are_harmless() {
        let peaks = Peaks::new(vec![[-10, 10]; 100]);
        let end = samples(100 * FINEST as i64);
        let silent = [0.0, 0.0];
        let after = columns(&peaks, end, samples(200 * FINEST as i64), 9);
        assert!(after.iter().all(|c| *c == silent));
        let before = columns(&peaks, Time::MIN, Time::ZERO, 9);
        assert!(before.iter().all(|c| *c == silent));
        let sound = [-10.0 / 127.0, 10.0 / 127.0];
        assert_eq!(peaks.range(Time::MIN, Time::MAX), sound);
        assert_eq!(peaks.range(Time::ZERO, Time::ZERO), sound);
        assert_eq!(peaks.range(end, Time::ZERO), silent);
        assert_eq!(Peaks::new(Vec::new()).range(Time::ZERO, end), silent);
    }

    #[test]
    fn bytes_round_trip_and_samples_become_entries() {
        let peaks = Peaks::new((0..100).map(|i| [-i, i]).collect());
        assert_eq!(Peaks::from_bytes(&peaks.to_bytes()), peaks);
        assert_eq!(Peaks::entry(&[0.5, -0.25, 0.0, 0.1]), [-32, 64]);
        assert_eq!(Peaks::entry(&[3.0, f32::NAN]), [127, 127]);
        assert_eq!(Peaks::entry(&[f32::NAN; 4]), [0, 0]);
    }
}
