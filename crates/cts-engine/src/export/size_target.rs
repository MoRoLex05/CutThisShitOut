//! "Fit under X MB" (ADR 0002): which settings to try next until the measured file is small enough.
//!
//! Nothing here encodes. The guarantee itself, comparing the size of the finished file with the limit, is made
//! by the callers.

use cts_core::time::{FrameRate, Rational};

use super::preset::{scaled, with_short_side};

/// Sound in kbit/s, best first.
const AUDIO_KBIT: [u32; 3] = [128, 96, 64];
const SHORT_SIDES: [u32; 3] = [1080, 720, 540];
/// Part of the limit to aim for.
const MARGIN: f64 = 0.95;
/// Part of the limit that the MP4 container may take.
const CONTAINER: f64 = 0.02;
/// Encodes with the first settings: the first one and two with a lower bitrate.
const FIRST_TRIES: u32 = 3;
/// No encoder gets below this (bits per second).
const MIN_VIDEO: f64 = 16_000.0;
/// More bits per pixel than this can't be seen. Keeps a short clip from filling a large limit.
const MAX_BITS_PER_PIXEL: f64 = 0.25;

/// Settings of one MP4 attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Mp4Step {
    pub size: (u32, u32),
    /// `None`: no sound.
    pub audio_kbit: Option<u32>,
    /// Bits per second.
    pub video: u64,
}

/// The MP4 ladder: bitrate, bitrate, sound, sound, then picture size.
pub(super) struct Mp4Ladder {
    limit: f64,
    seconds: f64,
    fps: f64,
    /// Picture size, sound, and how many attempts it gets.
    rungs: std::vec::IntoIter<((u32, u32), Option<u32>, u32)>,
    current: Option<(Mp4Step, u32)>,
}

impl Mp4Ladder {
    pub(super) fn new(
        limit: u64,
        seconds: f64,
        size: (u32, u32),
        rate: FrameRate,
        has_audio: bool,
    ) -> Mp4Ladder {
        let audio: Vec<Option<u32>> = if has_audio {
            AUDIO_KBIT.into_iter().map(Some).collect()
        } else {
            vec![None]
        };
        let mut rungs: Vec<_> = audio.iter().map(|&kbit| (size, kbit, 1)).collect();
        rungs[0].2 = FIRST_TRIES;
        let lowest = audio[audio.len() - 1];
        for side in SHORT_SIDES {
            if side < size.0.min(size.1) {
                rungs.push((with_short_side(size, side), lowest, 1));
            }
        }
        Mp4Ladder {
            limit: limit as f64,
            seconds,
            fps: fps(rate),
            rungs: rungs.into_iter(),
            current: None,
        }
    }

    /// Bits per second for the picture, going by the limit alone.
    fn budget(&self, size: (u32, u32), audio_kbit: Option<u32>) -> f64 {
        let total = self.limit * 8.0 * (MARGIN - CONTAINER) / self.seconds;
        let highest = f64::from(size.0) * f64::from(size.1) * self.fps * MAX_BITS_PER_PIXEL;
        (total - f64::from(audio_kbit.unwrap_or(0)) * 1000.0).min(highest.max(MIN_VIDEO))
    }

    /// The next settings. `actual`: bytes of the last attempt, which was too big. `None`: nothing left to try.
    pub(super) fn next(&mut self, actual: Option<u64>) -> Option<Mp4Step> {
        let factor = actual.map_or(1.0, |actual| {
            (self.limit / actual.max(1) as f64 * MARGIN).min(MARGIN)
        });
        let last = self.current.take();
        if let Some((step, tries)) = last
            && tries > 1
        {
            let video = (step.video as f64 * factor).max(MIN_VIDEO) as u64;
            let step = Mp4Step { video, ..step };
            self.current = Some((step, tries - 1));
            return Some(step);
        }
        loop {
            let (size, audio_kbit, tries) = self.rungs.next()?;
            let budget = self.budget(size, audio_kbit);
            if budget < MIN_VIDEO {
                // The sound alone would nearly fill the file.
                continue;
            }
            let video = match last {
                // What the last attempt taught, plus what the sound gives back.
                Some((step, _)) => {
                    let saved = f64::from(step.audio_kbit.unwrap_or(0))
                        - f64::from(audio_kbit.unwrap_or(0));
                    (step.video as f64 * factor + saved * 1000.0).clamp(MIN_VIDEO, budget)
                }
                None => budget,
            };
            let step = Mp4Step {
                size,
                audio_kbit,
                video: video.round() as u64,
            };
            self.current = Some((step, tries));
            return Some(step);
        }
    }
}

fn fps(rate: FrameRate) -> f64 {
    let rate = rate.as_rational();
    *rate.numer() as f64 / *rate.denom() as f64
}

/// Settings of one GIF attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GifStep {
    pub colours: u32,
    pub rate: FrameRate,
    pub size: (u32, u32),
}

/// The best GIF: all colours, at the preset's rate and size.
pub(super) fn best_gif(size: (u32, u32), rate: FrameRate) -> GifStep {
    GifStep {
        colours: 256,
        rate,
        size,
    }
}

const COLOURS: [u32; 2] = [128, 64];
const GIF_FPS: [u32; 5] = [30, 20, 15, 12, 10];
/// Shorter than this on the longer side, a GIF is no use to anyone.
const MIN_GIF_SIDE: u32 = 120;

/// After [`best_gif`]: fewer colours, then fewer frames.
fn quality_steps(best: GifStep) -> Vec<GifStep> {
    let mut steps = vec![best];
    steps.extend(COLOURS.map(|colours| GifStep { colours, ..best }));
    let last = steps[steps.len() - 1];
    steps.extend(
        GIF_FPS
            .into_iter()
            .filter(|&fps| Rational::from_integer(i64::from(fps)) < best.rate.as_rational())
            .filter_map(|fps| FrameRate::from_integer(fps).ok())
            .map(|rate| GifStep { rate, ..last }),
    );
    steps
}

/// After the last of the [`quality_steps`]: about 15 % smaller each time.
fn size_steps(lowest: GifStep) -> Vec<GifStep> {
    let long = lowest.size.0.max(lowest.size.1);
    let mut steps = Vec::new();
    let mut side = long * 85 / 100;
    while side >= MIN_GIF_SIDE {
        let size = scaled(lowest.size, side, long);
        steps.push(GifStep { size, ..lowest });
        side = side * 85 / 100;
    }
    steps
}

/// Finds the best settings whose file fits. `fits` encodes and measures; if it returns true, that attempt is
/// better than every fitting one before it. `None`: even the smallest file is too big.
pub(super) fn search_gif<E>(
    best: GifStep,
    mut fits: impl FnMut(GifStep) -> Result<bool, E>,
) -> Result<Option<GifStep>, E> {
    let quality = quality_steps(best);
    for &step in &quality {
        if fits(step)? {
            return Ok(Some(step));
        }
    }
    let sizes = size_steps(quality[quality.len() - 1]);
    // Everything before `low` is too big; `found` is the largest that fits so far.
    let (mut low, mut high) = (0, sizes.len());
    let mut found = None;
    while low < high {
        let middle = low + (high - low) / 2;
        if fits(sizes[middle])? {
            found = Some(sizes[middle]);
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(fps: u32) -> FrameRate {
        FrameRate::from_integer(fps).unwrap()
    }

    fn all_steps(mut ladder: Mp4Ladder, actual: u64) -> Vec<Mp4Step> {
        let mut steps = Vec::new();
        let mut last = None;
        while let Some(step) = ladder.next(last) {
            steps.push(step);
            last = Some(actual);
        }
        steps
    }

    #[test]
    fn mp4_first_attempt_uses_the_budget() {
        let mut ladder = Mp4Ladder::new(8_000_000, 30.0, (1920, 1080), rate(30), true);
        let step = ladder.next(None).unwrap();
        // 64 Mbit × 0.93 / 30 s - 128 kbit/s
        assert_eq!((step.video, step.audio_kbit), (1_856_000, Some(128)));
        // A huge limit doesn't lead to a huge file.
        let mut ladder = Mp4Ladder::new(1_000_000_000, 1.0, (1920, 1080), rate(30), true);
        assert_eq!(ladder.next(None).unwrap().video, 15_552_000);
    }

    #[test]
    fn mp4_ladder_goes_down_in_the_agreed_order() {
        let ladder = Mp4Ladder::new(1_000_000, 10.0, (1080, 1920), rate(30), true);
        let steps = all_steps(ladder, 2_000_000);
        let shape: Vec<_> = steps
            .iter()
            .map(|s| (s.size.0, s.audio_kbit.unwrap()))
            .collect();
        assert_eq!(
            shape,
            [
                (1080, 128),
                (1080, 128),
                (1080, 128),
                (1080, 96),
                (1080, 64),
                (720, 64),
                (540, 64)
            ]
        );
        assert_eq!(steps[1].video, (steps[0].video as f64 * 0.475) as u64);
        // Fewer bits in total every time.
        let total = |s: &Mp4Step| s.video + u64::from(s.audio_kbit.unwrap_or(0)) * 1000;
        assert!(
            steps
                .windows(2)
                .all(|pair| total(&pair[1]) <= total(&pair[0]))
        );
    }

    #[test]
    fn mp4_ladder_never_enlarges_and_gives_up_on_impossible_limits() {
        let ladder = Mp4Ladder::new(1_000_000, 10.0, (1280, 720), rate(30), false);
        let sizes: Vec<_> = all_steps(ladder, 9_000_000)
            .iter()
            .map(|s| s.size)
            .collect();
        assert_eq!(sizes, [(1280, 720), (1280, 720), (1280, 720), (960, 540)]);
        // Two hours in 1 MB: about 1 kbit/s.
        let mut ladder = Mp4Ladder::new(1_000_000, 7200.0, (1280, 720), rate(30), true);
        assert_eq!(ladder.next(None), None);
        assert_eq!(
            Mp4Ladder::new(0, 1.0, (64, 64), rate(30), false).next(None),
            None
        );
        // Only the smallest sound leaves room for a picture.
        let mut ladder = Mp4Ladder::new(1_000_000, 80.0, (1280, 720), rate(30), true);
        assert_eq!(ladder.next(None).unwrap().audio_kbit, Some(64));
    }

    /// A made-up GIF whose size grows with everything.
    fn bytes(step: GifStep) -> u64 {
        let pixels = u64::from(step.size.0) * u64::from(step.size.1);
        pixels * fps(step.rate) as u64 * u64::from(step.colours.ilog2())
    }

    #[test]
    fn gif_search_finds_the_largest_that_fits() {
        let best = best_gif((480, 270), rate(15));
        let lowest = quality_steps(best).pop().unwrap();
        assert_eq!((lowest.colours, lowest.rate), (64, rate(10)));
        let every: Vec<GifStep> = quality_steps(best)
            .into_iter()
            .chain(size_steps(lowest))
            .collect();
        assert!(every.len() > 8);
        for limit in every.iter().map(|&step| bytes(step)).chain([1]) {
            let mut attempts = Vec::new();
            let found = search_gif(best, |step| {
                attempts.push(step);
                Ok::<_, ()>(bytes(step) <= limit)
            });
            assert_eq!(
                found,
                Ok(every.iter().copied().find(|&step| bytes(step) <= limit))
            );
            assert!(attempts.len() <= 5 + 4, "{} attempts", attempts.len());
            assert!(
                attempts
                    .iter()
                    .all(|s| s.rate.as_rational() <= best.rate.as_rational())
            );
            // The last fitting attempt is the one returned, so its file can be kept.
            let last = attempts.into_iter().rfind(|&step| bytes(step) <= limit);
            assert_eq!(found, Ok(last));
        }
    }

    #[test]
    fn a_slow_gif_is_never_made_faster() {
        let steps = quality_steps(best_gif((100, 100), rate(11)));
        assert_eq!(steps.last().unwrap().rate, rate(10));
        let steps = quality_steps(best_gif((100, 100), rate(5)));
        assert!(steps.iter().all(|step| step.rate == rate(5)));
        assert!(size_steps(steps[0]).is_empty());
    }
}
