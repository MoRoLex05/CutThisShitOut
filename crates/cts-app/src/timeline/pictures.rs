//! Thumbnails and waveforms on the clips: which part of the source sits where, what to ask for, and what has
//! arrived. The maths is plain data; only the drawing (`draw.rs`) and the textures are GTK.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use cts_core::id::MediaId;
use cts_core::model::{Clip, Fingerprint, Project, Timing};
use cts_core::time::Time;
use cts_engine::pictures::{Peaks, slot};
use gtk::gdk;

use super::hit::{ClipSpan, HEADER_W, Lanes, View};
use crate::app::TimelineWant;

/// Textures kept at least. See [`Store::limit`].
const MIN_TEXTURES: usize = 384;
/// Clips this far outside the view are asked for too, in pixels.
const MARGIN: f64 = 200.0;
/// Narrower clips get no name, pictures or waveform.
pub const NARROW: f64 = 24.0;

/// One picture in a video clip's row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub x: f64,
    pub width: f64,
    /// See [`slot`].
    pub second: u32,
}

/// The row of pictures of `span` between the pixels `from` and `to`, `height` pixels high. The row starts at the
/// clip's start, and every picture is the one that plays at its left edge.
pub fn tiles<'a>(
    span: &'a ClipSpan,
    height: f64,
    view: View,
    from: f64,
    to: f64,
) -> impl Iterator<Item = Tile> + 'a {
    let (x0, x1) = (view.time_to_x(span.start()), view.time_to_x(span.end()));
    let width = (height * span.aspect).clamp(16.0, 200.0).round();
    let (from, to) = (from.max(x0), to.min(x1));
    let shown = x1 - x0 >= NARROW && to > from;
    let count = if shown {
        ((from - x0) / width) as u64..((to - x0) / width).ceil() as u64
    } else {
        0..0
    };
    // How much source lies between two neighbours decides the grid the slots come from.
    let rate = match &span.clip.timing {
        Timing::Play { speed, .. } => {
            *speed.rate.numer() as f64 / (*speed.rate.denom() as f64).max(1.0)
        }
        Timing::Freeze { .. } => 0.0,
    };
    let spacing =
        Time::from_ticks((width / view.zoom * rate.abs() * Time::TICKS_PER_SECOND as f64) as i64);
    count.filter_map(move |i| {
        let x = x0 + i as f64 * width;
        let second = if span.still {
            0
        } else {
            slot(
                span.clip
                    .source_time_at(inside(&span.clip, view.x_to_time(x)))?,
                spacing,
            )
        };
        Some(Tile { x, width, second })
    })
}

/// `time`, or the nearest time that the clip covers.
fn inside(clip: &Clip, time: Time) -> Time {
    let last = Time::from_ticks(clip.end().ticks() - 1);
    time.min(last).max(clip.start)
}

/// The part of the source that is heard between the timeline times `from` and `to`, for one column of a
/// waveform. `None` outside the clip and for a freeze frame.
///
/// A column that covers a full pass of a repeat, or more, hears the whole repeated part.
pub fn heard(clip: &Clip, from: Time, to: Time) -> Option<(Time, Time)> {
    if to <= clip.start || from >= clip.end() {
        return None;
    }
    let from = inside(clip, from);
    let run = clip.source_run_at(from)?;
    let Timing::Play {
        source_in,
        speed,
        repeat,
    } = &clip.timing
    else {
        return None;
    };
    if let Some(repeat) = repeat {
        // Source ticks in the column, both sides times the speed's denominator.
        let ticks = i128::from(to.min(clip.end()).ticks()) - i128::from(from.ticks());
        let travelled = ticks * i128::from(*speed.rate.numer());
        if travelled >= i128::from(repeat.length.ticks()) * i128::from(*speed.rate.denom()) {
            let end = source_in.ticks().saturating_add(repeat.length.ticks());
            return Some((*source_in, Time::from_ticks(end)));
        }
    }
    let last = inside(clip, Time::from_ticks(to.ticks() - 1)).max(from);
    // The source turns or jumps inside the column: the side that fills more of it stands for it.
    let turn = run.timeline.end;
    if last >= turn {
        if last.ticks() - turn.ticks() > turn.ticks() - from.ticks() {
            return heard(clip, turn, to);
        }
        return Some((run.source.start, run.source.end));
    }
    let (a, b) = (clip.source_time_at(from)?, clip.source_time_at(last)?);
    Some((a.min(b), Time::from_ticks(a.max(b).ticks() + 1)))
}

struct Picture {
    texture: gdk::Texture,
    used: Cell<u64>,
}

/// What has arrived, kept by media: trimming, splitting and moving need nothing new.
#[derive(Default)]
pub struct Store {
    pictures: HashMap<MediaId, BTreeMap<u32, Picture>>,
    /// How many different pictures are on screen.
    on_screen: Cell<usize>,
    clock: Cell<u64>,
    peaks: HashMap<MediaId, (Arc<Peaks>, bool)>,
    /// The files the above was made from.
    files: HashMap<MediaId, Fingerprint>,
}

impl Store {
    /// Drops what belongs to media that the project doesn't have, or has another file for.
    pub fn set_media(&mut self, project: &Project) {
        let same = |id: &MediaId| {
            let file = project.media.get(id).map(|m| &m.fingerprint);
            file.is_some() && file == self.files.get(id)
        };
        self.pictures.retain(|id, _| same(id));
        self.peaks.retain(|id, _| same(id));
        self.files = project
            .media
            .values()
            .map(|m| (m.id, m.fingerprint.clone()))
            .collect();
    }

    fn tick(&self) -> u64 {
        self.clock.set(self.clock.get() + 1);
        self.clock.get()
    }

    pub fn has(&self, media: MediaId, second: u32) -> bool {
        self.pictures
            .get(&media)
            .is_some_and(|seconds| seconds.contains_key(&second))
    }

    /// The picture for `second`, or else the one of this media that is closest to it.
    pub fn nearest(&self, media: MediaId, second: u32) -> Option<&gdk::Texture> {
        let seconds = self.pictures.get(&media)?;
        let before = seconds.range(..=second).next_back();
        let after = seconds.range(second..).next();
        let (_, picture) = [before, after]
            .into_iter()
            .flatten()
            .min_by_key(|(at, _)| at.abs_diff(second))?;
        picture.used.set(self.tick());
        Some(&picture.texture)
    }

    /// Textures kept, the least recently drawn go first: twice what is on screen, so that going back and forth
    /// finds them, and never fewer than [`MIN_TEXTURES`]. Many fit on a screen only when they are narrow and so
    /// small: a picture is at most 320 x 180 x 4 = 230 kB, a portrait one a third of that.
    fn limit(&self) -> usize {
        (2 * self.on_screen.get()).max(MIN_TEXTURES)
    }

    /// Takes note of how many different pictures are on screen.
    fn set_on_screen(&self, on_screen: usize) {
        self.on_screen.set(on_screen);
    }

    pub fn insert(&mut self, media: MediaId, second: u32, texture: gdk::Texture) {
        if !self.files.contains_key(&media) {
            return;
        }
        let used = Cell::new(self.tick());
        let seconds = self.pictures.entry(media).or_default();
        seconds.insert(second, Picture { texture, used });
        if self.len() > self.limit() {
            self.drop_old();
        }
    }

    fn len(&self) -> usize {
        self.pictures.values().map(BTreeMap::len).sum()
    }

    /// Makes room for a while, so that not every new picture has to look for the oldest.
    fn drop_old(&mut self) {
        let mut used: Vec<u64> = self
            .pictures
            .values()
            .flat_map(|seconds| seconds.values().map(|p| p.used.get()))
            .collect();
        used.sort_unstable();
        let limit = used[used.len() - self.limit() * 7 / 8];
        for seconds in self.pictures.values_mut() {
            seconds.retain(|_, picture| picture.used.get() >= limit);
        }
        self.pictures.retain(|_, seconds| !seconds.is_empty());
    }

    pub fn peaks(&self, media: MediaId) -> Option<&Peaks> {
        self.peaks.get(&media).map(|(peaks, _)| &**peaks)
    }

    fn has_waveform(&self, media: MediaId) -> bool {
        self.peaks
            .get(&media)
            .is_some_and(|(_, complete)| *complete)
    }

    pub fn set_peaks(&mut self, media: MediaId, peaks: Arc<Peaks>, complete: bool) {
        if self.files.contains_key(&media) {
            self.peaks.insert(media, (peaks, complete));
        }
    }
}

/// Everything on screen that hasn't arrived yet: the pictures, nearest to the middle of the view first, then the
/// waveforms in the same order.
pub fn wishes(lanes: &Lanes, view: View, width: f64, store: &Store) -> Vec<TimelineWant> {
    let middle = (HEADER_W + width) / 2.0;
    let (from, to) = (HEADER_W - MARGIN, width + MARGIN);
    let mut pictures: Vec<(f64, TimelineWant)> = Vec::new();
    let mut waveforms: Vec<(f64, TimelineWant)> = Vec::new();
    let mut on_screen = HashSet::new();
    for lane in &lanes.lanes {
        for span in lane.clips_between(&view, from, to) {
            let Some(media) = span.media() else {
                continue;
            };
            if lane.audio {
                let (x0, x1) = (view.time_to_x(span.start()), view.time_to_x(span.end()));
                if x1 - x0 >= NARROW && !store.has_waveform(media) {
                    let away = (x0 - middle).max(middle - x1).max(0.0);
                    waveforms.push((away, TimelineWant::Waveform(media)));
                }
            } else {
                for tile in tiles(span, lane.height - 2.0, view, from, to) {
                    on_screen.insert((media, tile.second));
                    if !store.has(media, tile.second) {
                        let away = (tile.x + tile.width / 2.0 - middle).abs();
                        pictures.push((away, TimelineWant::Picture(media, tile.second)));
                    }
                }
            }
        }
    }
    store.set_on_screen(on_screen.len());
    let mut seen = HashSet::new();
    let mut wants = Vec::new();
    for mut group in [pictures, waveforms] {
        group.sort_by(|a, b| a.0.total_cmp(&b.0));
        let new = group.into_iter().map(|(_, want)| want);
        wants.extend(new.filter(|want| seen.insert(*want)));
    }
    wants
}

#[cfg(test)]
mod tests {
    use cts_core::model::{Repeat, RepeatMode, Speed};
    use cts_core::test_support;
    use cts_core::time::Rational;
    use gtk::glib;

    use super::*;
    use crate::timeline::sample::sample_project;

    fn secs(s: i64) -> Time {
        Time::from_seconds(s).unwrap()
    }

    fn view(zoom: f64) -> View {
        View {
            zoom,
            scroll: Time::ZERO,
        }
    }

    /// A video clip from 0 to `length` s with 2:1 pictures, so a tile is 100 px wide at a height of 50.
    fn span(length: i64, timing: Timing) -> ClipSpan {
        let mut span = Lanes::from_project(&sample_project(1)).lanes[0].clips[0].clone();
        (span.clip.start, span.clip.duration) = (Time::ZERO, secs(length));
        span.clip.timing = timing;
        (span.aspect, span.still) = (2.0, false);
        span
    }

    fn play(source_in: i64, rate: i64, reverse: bool, repeat: Option<Repeat>) -> Timing {
        Timing::Play {
            source_in: secs(source_in),
            speed: Speed {
                rate: Rational::from_integer(rate),
                reverse,
            },
            repeat,
        }
    }

    fn seconds(span: &ClipSpan, zoom: f64) -> Vec<u32> {
        tiles(span, 50.0, view(zoom), HEADER_W, HEADER_W + 400.0)
            .map(|t| t.second)
            .collect()
    }

    #[test]
    fn each_picture_is_what_plays_at_its_place() {
        // 100 px = 1 s, one tile per second.
        assert_eq!(
            seconds(&span(4, test_support::play(secs(0))), 100.0),
            [0, 1, 2, 3]
        );
        // Trimmed: starts at source 10 s.
        assert_eq!(
            seconds(&span(4, play(10, 1, false, None)), 100.0),
            [10, 11, 12, 13]
        );
        // Twice as fast: two source seconds per tile.
        assert_eq!(
            seconds(&span(4, play(10, 2, false, None)), 100.0),
            [10, 12, 14, 16]
        );
        // Backwards from the end of 10..14.
        assert_eq!(
            seconds(&span(4, play(10, 1, true, None)), 100.0),
            [13, 12, 11, 10]
        );
        let repeat = |mode, offset| {
            Some(Repeat {
                length: secs(2),
                mode,
                offset: secs(offset),
            })
        };
        let looped = span(4, play(10, 1, false, repeat(RepeatMode::Loop, 0)));
        assert_eq!(seconds(&looped, 100.0), [10, 11, 10, 11]);
        let split = span(4, play(10, 1, false, repeat(RepeatMode::Loop, 1)));
        assert_eq!(seconds(&split, 100.0), [11, 10, 11, 10]);
        let boomerang = span(4, play(10, 1, false, repeat(RepeatMode::Boomerang, 0)));
        assert_eq!(seconds(&boomerang, 100.0), [10, 11, 11, 10]);
        assert_eq!(
            seconds(&span(4, Timing::Freeze { at: secs(7) }), 100.0),
            [7; 4]
        );
        let mut still = span(4, play(3, 1, false, None));
        still.still = true;
        assert_eq!(seconds(&still, 100.0), [0; 4]);
    }

    #[test]
    fn zoom_levels_share_slots_on_doubling_grids() {
        let clip = span(600, play(0, 1, false, None));
        assert_eq!(seconds(&clip, 100.0), [0, 1, 2, 3]);
        // 100 px are 3 s: the grid of 4 s.
        assert_eq!(seconds(&clip, 100.0 / 3.0), [0, 0, 4, 8]);
        assert_eq!(seconds(&clip, 100.0 / 16.0), [0, 16, 32, 48]);
        // Only what is asked for, and nothing for a clip too narrow to show anything.
        let part: Vec<_> =
            tiles(&clip, 50.0, view(100.0), HEADER_W + 250.0, HEADER_W + 350.0).collect();
        assert_eq!(part.len(), 2);
        assert_eq!(part[0].x, HEADER_W + 200.0);
        assert!(seconds(&clip, 0.03).is_empty());
    }

    #[test]
    fn a_waveform_column_follows_the_timing() {
        let clip = |timing| span(4, timing).clip;
        let tick = Time::from_ticks(1);
        let at = |timing, from, to| {
            let (a, b) = heard(&clip(timing), secs(from), secs(to)).unwrap();
            (a, Time::from_ticks(b.ticks() - 1))
        };
        let before = |s: i64| Time::from_ticks(secs(s).ticks() - 1);
        assert_eq!(at(play(10, 1, false, None), 1, 2), (secs(11), before(12)));
        let fast = at(play(10, 2, false, None), 1, 2);
        assert_eq!(fast.0, secs(12));
        assert!(fast.1 < secs(14) && fast.1 > before(13));
        let back = at(play(10, 1, true, None), 0, 1);
        assert_eq!(back, (secs(13), before(14)));
        let looped = Some(Repeat {
            length: secs(2),
            mode: RepeatMode::Loop,
            offset: Time::ZERO,
        });
        assert_eq!(
            at(play(10, 1, false, looped.clone()), 2, 3),
            (secs(10), before(11))
        );
        // The jump is inside a column shorter than a pass, half on each side: the first one.
        let half = Time::from_ticks(Time::TICKS_PER_SECOND / 2);
        let from = Time::from_ticks(secs(1).ticks() + half.ticks());
        let to = Time::from_ticks(secs(2).ticks() + half.ticks());
        let jump = heard(&clip(play(10, 1, false, looped.clone())), from, to).unwrap();
        assert_eq!(jump.1, secs(12));
        // Hardly anything is left of the first one: the start of the next.
        let late = Time::from_ticks(secs(2).ticks() - 10);
        let next = heard(&clip(play(10, 1, false, looped.clone())), late, to).unwrap();
        assert_eq!(
            next,
            (secs(10), Time::from_ticks(secs(10).ticks() + half.ticks()))
        );
        // The last column reaches past the end of the clip, which is no jump.
        let end = heard(
            &clip(play(10, 1, false, None)),
            Time::from_ticks(secs(4).ticks() - 10),
            secs(5),
        );
        assert_eq!(
            end,
            Some((Time::from_ticks(secs(14).ticks() - 10), secs(14)))
        );
        // A full pass or more.
        for (a, b) in [(1, 3), (0, 4)] {
            let all = heard(&clip(play(10, 1, false, looped.clone())), secs(a), secs(b));
            assert_eq!(all, Some((secs(10), secs(12))));
        }
        let outside = clip(play(0, 1, false, None));
        assert_eq!(heard(&outside, secs(4), secs(5)), None);
        assert!(heard(&outside, Time::from_ticks(-1), tick).is_some());
        assert_eq!(
            heard(&clip(Timing::Freeze { at: secs(1) }), secs(1), secs(2)),
            None
        );
    }

    #[test]
    fn a_short_loop_zoomed_far_out_is_not_silent() {
        let half = Time::from_ticks(Time::TICKS_PER_SECOND / 2);
        let repeat = Some(Repeat {
            length: half,
            mode: RepeatMode::Loop,
            offset: Time::ZERO,
        });
        let clip = span(60, play(10, 1, false, repeat)).clip;
        // One second per pixel, starting anywhere in a pass.
        for offset in [0, 1, half.ticks() - 1] {
            let from = Time::from_ticks(secs(3).ticks() + offset);
            let to = Time::from_ticks(from.ticks() + Time::TICKS_PER_SECOND);
            let all = (secs(10), Time::from_ticks(secs(10).ticks() + half.ticks()));
            assert_eq!(heard(&clip, from, to), Some(all));
        }
    }

    fn texture() -> gdk::Texture {
        use gtk::prelude::Cast;
        let bytes = glib::Bytes::from_static(&[0; 4]);
        gdk::MemoryTexture::new(1, 1, gdk::MemoryFormat::R8g8b8a8, &bytes, 4).upcast()
    }

    #[test]
    fn the_store_gives_the_nearest_and_drops_the_least_recently_drawn() {
        let project = sample_project(1);
        let media = MediaId::from_u64(1);
        let mut store = Store::default();
        store.insert(media, 0, texture());
        assert!(!store.has(media, 0), "not a file of the project");
        store.set_media(&project);
        assert!(store.nearest(media, 3).is_none());
        for second in 0..MIN_TEXTURES as u32 {
            store.insert(media, second * 10, texture());
        }
        assert!(store.nearest(media, 4).is_some());
        assert!(!store.has(media, 4));
        store.insert(media, 1, texture());
        assert!(store.len() <= MIN_TEXTURES);
        assert!(store.has(media, 0), "just drawn");
        assert!(store.has(media, 1));
        assert!(!store.has(media, 10));
        // Another file under the same media: what was made from the old one goes.
        let mut changed = project.clone();
        changed.media.get_mut(&media).unwrap().fingerprint.size += 1;
        store.set_media(&changed);
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn more_pictures_are_kept_when_more_are_on_screen() {
        let mut store = Store::default();
        store.set_media(&sample_project(1));
        let media = MediaId::from_u64(1);
        // Portrait video on a wide window with four tracks.
        store.set_on_screen(4 * 128);
        for second in 0..1024 {
            store.insert(media, second, texture());
        }
        assert_eq!(store.len(), 1024);
        store.insert(media, 1024, texture());
        assert!(store.len() <= 1024 && store.len() > 2 * 4 * 128 * 3 / 4);
        // Zoomed in again: back to the floor.
        store.set_on_screen(10);
        store.insert(media, 1025, texture());
        assert!(store.len() <= MIN_TEXTURES);
    }

    #[test]
    fn wishes_are_visible_pictures_from_the_middle_then_waveforms_each_once() {
        let lanes = Lanes::from_project(&sample_project(250));
        let width = 1000.0;
        let mut store = Store::default();
        store.set_media(&sample_project(250));
        let wants = wishes(&lanes, view(60.0), width, &store);
        let first_waveform = wants
            .iter()
            .position(|w| matches!(w, TimelineWant::Waveform(_)))
            .unwrap();
        // Three files, each from its start: the clips share their pictures.
        assert!(first_waveform >= 3);
        assert!(
            wants[first_waveform..]
                .iter()
                .all(|w| matches!(w, TimelineWant::Waveform(_)))
        );
        let mut unique = HashSet::new();
        assert!(wants.iter().all(|w| unique.insert(*w)));
        // 1,200 px of a 500-clip timeline need a fraction of it.
        assert!(wants.len() < 40, "{}", wants.len());
        let TimelineWant::Picture(media, second) = wants[0] else {
            panic!("{:?}", wants[0]);
        };
        store.insert(media, second, texture());
        assert!(!wishes(&lanes, view(60.0), width, &store).contains(&wants[0]));
    }
}
