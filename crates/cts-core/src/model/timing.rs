//! Which moment of the source a clip shows at a timeline time, and the reverse question: how `Timing` has to
//! change when a clip's edges move so that the picture stays put (ADR 0005, sections 2, 4 and 8).
//!
//! # Rounding
//!
//! With speed `r`, the source position at timeline tick `t` is measured on one ruler for the whole timeline:
//! `ruler(t) = floor(t × r)`. A clip has travelled `ruler(t) - ruler(start)` source ticks. Measuring from the
//! clip's own start instead (`floor((t - start) × r)`) would lose a fraction at every split, and the right part
//! would be one tick off. On the shared ruler the fractions cancel, so a split is exact at every tick.
//!
//! The price: at a speed where `start × r` is not a whole tick, the result can be one tick (4 picoseconds) away
//! from `floor((t - start) × r)`, and moving the clip can change it by one tick. Whenever `(t - start) × r` is a
//! whole number of ticks (always at normal speed), the result is exact.

use super::clip::{Clip, Repeat, RepeatMode, Speed, Timing};
use super::is_positive_rational;
use crate::time::{Time, TimeRange};

/// Which way the source runs while a clip plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Forward,
    /// Played backwards, by reverse or by the way back of a boomerang.
    Backward,
    /// Freeze frame: one source moment for the whole run. There is no sound to play.
    Still,
}

/// A stretch of the timeline in which source time runs steadily in one direction, without a jump or a turn.
/// The audio mixer renders one run at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceRun {
    /// From the time asked for until the clip ends, or the loop jumps, or the boomerang turns.
    pub timeline: TimeRange,
    /// The source span heard during the run, never empty. Forwards, playback begins at `source.start`;
    /// backwards, it begins just before `source.end`.
    pub source: TimeRange,
    pub motion: Motion,
}

/// How far a clip's edges may move before the clip would read outside its source. `None` = no limit.
///
/// Only the source is considered. Timeline 0, neighbouring clips, the frame grid and the one-frame minimum are
/// up to the caller, and `earliest_start` can be negative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrimLimits {
    pub earliest_start: Option<Time>,
    pub latest_end: Option<Time>,
}

/// The shared ruler of one speed. `num, den > 0`.
#[derive(Clone, Copy)]
struct Ruler {
    num: i128,
    den: i128,
}

impl Ruler {
    /// `None` for a speed that is not greater than 0 (validation refuses those).
    fn new(speed: &Speed) -> Option<Ruler> {
        is_positive_rational(&speed.rate).then(|| Ruler {
            num: i128::from(*speed.rate.numer()).abs(),
            den: i128::from(*speed.rate.denom()).abs(),
        })
    }

    /// Source ticks at timeline tick `t`. Cannot overflow: both factors fit in 64 bits.
    fn at(self, t: Time) -> i128 {
        (i128::from(t.ticks()) * self.num).div_euclid(self.den)
    }

    /// Source ticks travelled from `from` to `to`.
    fn between(self, from: Time, to: Time) -> i128 {
        self.at(to) - self.at(from)
    }

    /// The first timeline tick at which the ruler shows `mark` or more. `None` if out of range.
    fn first_at_least(self, mark: i128) -> Option<Time> {
        // floor(t × num / den) >= mark  <=>  t >= mark × den / num, rounded up.
        let scaled = mark.checked_mul(self.den)?;
        let part = i128::from(scaled.rem_euclid(self.num) != 0);
        time(scaled.div_euclid(self.num) + part)
    }

    /// The last timeline tick at which the ruler shows `mark` or less. `None` if out of range.
    fn last_at_most(self, mark: i128) -> Option<Time> {
        let next = self.first_at_least(mark.checked_add(1)?)?;
        time(wide(next) - 1)
    }
}

fn wide(t: Time) -> i128 {
    i128::from(t.ticks())
}

fn time(ticks: i128) -> Option<Time> {
    i64::try_from(ticks).ok().map(Time::from_ticks)
}

impl Repeat {
    /// Ticks until the pattern starts over. `None` for an empty span (validation refuses those).
    fn period(&self) -> Option<i128> {
        let length = wide(self.length);
        (length > 0).then_some(match self.mode {
            RepeatMode::Loop => length,
            RepeatMode::Boomerang => 2 * length,
        })
    }
}

impl Clip {
    /// The part of the timeline the clip covers. `None` if it is empty or ends out of range.
    fn covered(&self) -> Option<TimeRange> {
        TimeRange::from_start_duration(self.start, self.duration)
            .ok()
            .filter(|range| !range.is_empty())
    }

    /// Which moment of the source is seen or heard at timeline time `t`. The frame to show is the one with the
    /// largest timestamp at or before the result.
    ///
    /// `None` if `t` is outside `[start, start + duration)`, or if the clip breaks the rules of
    /// `Project::validate` (speed not above 0, empty repeat). For a still image the result has no meaning.
    pub fn source_time_at(&self, t: Time) -> Option<Time> {
        let run = self.source_run_at(t)?;
        match run.motion {
            Motion::Forward | Motion::Still => Some(run.source.start),
            Motion::Backward => time(wide(run.source.end) - 1),
        }
    }

    /// The steady run of source time that begins at `t` (see [`SourceRun`]). `None` exactly when
    /// [`Clip::source_time_at`] is `None`. To render a longer range, ask again at `run.timeline.end`.
    pub fn source_run_at(&self, t: Time) -> Option<SourceRun> {
        let covered = self.covered().filter(|range| range.contains(t))?;
        // `first` = source tick at `t`, `steps` = how many source ticks the run passes over.
        let (first, steps, motion, end) = match &self.timing {
            Timing::Freeze { at } => (wide(*at), 1, Motion::Still, covered.end),
            Timing::Play {
                source_in,
                speed,
                repeat: None,
            } => {
                let ruler = Ruler::new(speed)?;
                let steps = ruler.between(t, covered.end);
                if speed.reverse {
                    // Just before the end of the span that is left. In the clip's last fraction of a source
                    // tick that would be one tick before the span, hence the floor at 0.
                    let first = wide(*source_in) + steps - 1;
                    let first = if *source_in >= Time::ZERO {
                        first.max(0)
                    } else {
                        first
                    };
                    (first, steps, Motion::Backward, covered.end)
                } else {
                    let first = wide(*source_in) + ruler.between(covered.start, t);
                    (first, steps, Motion::Forward, covered.end)
                }
            }
            Timing::Play {
                source_in,
                speed,
                repeat: Some(repeat),
            } => {
                let ruler = Ruler::new(speed)?;
                let length = wide(repeat.length);
                let travelled = wide(repeat.offset) + ruler.between(covered.start, t);
                let phase = travelled.rem_euclid(repeat.period()?);
                // A boomerang's second half runs the other way.
                let backward = speed.reverse != (phase >= length);
                let into_pass = phase % length;
                let left = length - into_pass;
                // Out of range means the pass outlasts the clip.
                let pass_end = ruler.first_at_least(ruler.at(t) + left);
                let end = pass_end.map_or(covered.end, |e| e.min(covered.end));
                let steps = ruler.between(t, end).min(left);
                let (inside, motion) = if backward {
                    (left - 1, Motion::Backward)
                } else {
                    (into_pass, Motion::Forward)
                };
                (wide(*source_in) + inside, steps, motion, end)
            }
        };
        // Very slow clips can stay on one source tick for the whole run.
        let steps = steps.max(1);
        let source = match motion {
            Motion::Forward | Motion::Still => first..first + steps,
            Motion::Backward => first + 1 - steps..first + 1,
        };
        Some(SourceRun {
            timeline: TimeRange { start: t, end },
            source: TimeRange {
                start: time(source.start)?,
                end: time(source.end)?,
            },
            motion,
        })
    }

    /// The timing the clip needs when it covers `range` instead, so that every timeline time in both the old
    /// and the new range keeps its exact source time. Used for splitting, trimming and overwriting.
    ///
    /// `range` may be longer than the clip; the result can then read outside the source, see
    /// [`Clip::source_trim_limits`]. Not for *moving* a clip: a move keeps the timing as it is.
    ///
    /// For a reversed clip it is the **Out** edge that changes `source_in`, so never change only `duration`.
    ///
    /// `None` if `range` is empty, a result is out of range, or the clip itself is invalid.
    pub fn timing_for_range(&self, range: TimeRange) -> Option<Timing> {
        let covered = self.covered()?;
        if range.is_empty() {
            return None;
        }
        let mut timing = self.timing.clone();
        if let Timing::Play {
            source_in,
            speed,
            repeat,
        } = &mut timing
        {
            let ruler = Ruler::new(speed)?;
            match repeat {
                Some(repeat) => {
                    let travelled = wide(repeat.offset) + ruler.between(covered.start, range.start);
                    repeat.offset = time(travelled.rem_euclid(repeat.period()?))?;
                }
                None if speed.reverse => {
                    *source_in = time(wide(*source_in) + ruler.between(range.end, covered.end))?;
                }
                None => {
                    *source_in =
                        time(wide(*source_in) + ruler.between(covered.start, range.start))?;
                }
            }
        }
        Some(timing)
    }

    /// The timings of the left and right part when the clip is cut at timeline time `t`. Use **both**: on a
    /// reversed clip it is the left part's timing that changes. `None` unless `t` lies strictly inside.
    pub fn split_timing(&self, t: Time) -> Option<(Timing, Timing)> {
        let covered = self.covered()?;
        let left = TimeRange {
            start: covered.start,
            end: t,
        };
        let right = TimeRange {
            start: t,
            end: covered.end,
        };
        Some((self.timing_for_range(left)?, self.timing_for_range(right)?))
            .filter(|_| covered.contains(t))
    }

    /// How far the clip's edges may move through speed and direction, for a source that is `source_length`
    /// long (`None` = no end, a still image). Freeze frames and repeats have no limits.
    ///
    /// An edge of a clip that already reads outside its source gets a limit inside the clip. An invalid clip
    /// gets its present edges.
    pub fn source_trim_limits(&self, source_length: Option<Time>) -> TrimLimits {
        let mut limits = TrimLimits {
            earliest_start: None,
            latest_end: None,
        };
        let Timing::Play {
            source_in,
            speed,
            repeat: None,
        } = &self.timing
        else {
            return limits;
        };
        let Some(length) = source_length else {
            return limits;
        };
        let (Some(covered), Some(ruler)) = (self.covered(), Ruler::new(speed)) else {
            return TrimLimits {
                earliest_start: Some(self.start),
                latest_end: Some(self.start.checked_add(self.duration).unwrap_or(self.start)),
            };
        };
        // Source ticks unused before and after the span the clip plays now.
        let before = wide(*source_in);
        let after = wide(length) - before - ruler.between(covered.start, covered.end);
        let (at_start, at_end) = if speed.reverse {
            (after, before)
        } else {
            (before, after)
        };
        limits.earliest_start = ruler.first_at_least(ruler.at(covered.start) - at_start);
        limits.latest_end = ruler.last_at_most(ruler.at(covered.end) + at_end);
        limits
    }

    /// The strength of the clip's fades at timeline time `t`: 0.0 = invisible or silent, 1.0 = full. Linear.
    /// Multiplies the opacity or the volume; overlapping fades multiply each other. 0.0 outside the clip.
    pub fn fade_at(&self, t: Time) -> f32 {
        let Some(covered) = self.covered().filter(|range| range.contains(t)) else {
            return 0.0;
        };
        let ramp = |distance: i128, length: Time| {
            if wide(length) <= distance {
                1.0
            } else {
                distance as f64 / length.ticks() as f64
            }
        };
        let fade_in = ramp(wide(t) - wide(covered.start), self.fades.fade_in);
        let fade_out = ramp(wide(covered.end) - wide(t), self.fades.fade_out);
        (fade_in * fade_out) as f32
    }
}
