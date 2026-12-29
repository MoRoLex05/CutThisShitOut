//! Time <-> pixel maths, the lane layout and hit testing. Plain data, no GTK types.

use std::sync::Arc;

use cts_core::edit::Edge;
use cts_core::id::{ClipId, MediaId, TrackId};
use cts_core::model::{Clip, ClipContent, MediaKind, MediaSource, Project, Sequence};
use cts_core::time::{FrameRate, Time, TimeRange};

/// Width of the track headers; time starts to their right.
pub const HEADER_W: f64 = 56.0;
pub const RULER_H: f64 = 24.0;
const VIDEO_H: f64 = 56.0;
const AUDIO_H: f64 = 44.0;
const LANE_SPACING: f64 = 3.0;

/// Zoom limits in pixels per second.
pub const MIN_ZOOM: f64 = 0.05;
pub const MAX_ZOOM: f64 = 2400.0;
pub const DEFAULT_ZOOM: f64 = 60.0;

/// Widest part of an edge zone that lies inside a clip.
const EDGE_INSIDE: f64 = 8.0;
/// An edge zone is at least this wide; narrow clips make up the difference outside the clip.
pub const EDGE_MIN: f64 = 6.0;

const TPS: f64 = Time::TICKS_PER_SECOND as f64;

/// What part of the timeline is on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// Pixels per second.
    pub zoom: f64,
    /// The time at the left edge of the lanes (right of the headers).
    pub scroll: Time,
}

impl Default for View {
    fn default() -> View {
        View {
            zoom: DEFAULT_ZOOM,
            scroll: Time::ZERO,
        }
    }
}

impl View {
    pub fn time_to_x(&self, t: Time) -> f64 {
        let ticks = i128::from(t.ticks()) - i128::from(self.scroll.ticks());
        HEADER_W + ticks as f64 / TPS * self.zoom
    }

    pub fn x_to_time(&self, x: f64) -> Time {
        // `as` saturates, so a wild x cannot overflow.
        let ticks = ((x - HEADER_W) / self.zoom * TPS).round() as i64;
        Time::from_ticks(self.scroll.ticks().saturating_add(ticks))
    }

    /// Zooms by `factor`, keeping the time under `anchor_x` where it is (unless that would scroll before 0).
    pub fn zoomed(&self, factor: f64, anchor_x: f64) -> View {
        let anchor_x = anchor_x.max(HEADER_W);
        let under = self.x_to_time(anchor_x);
        let zoom = clamp_zoom(self.zoom * factor);
        let offset = ((anchor_x - HEADER_W) / zoom * TPS).round() as i64;
        let scroll = under.ticks().saturating_sub(offset).max(0);
        View {
            zoom,
            scroll: Time::from_ticks(scroll),
        }
    }

    /// Scrolls by `dx` pixels, stopping at 0 and where the end of the content reaches the left edge.
    pub fn scrolled_by(&self, dx: f64, end: Time) -> View {
        let delta = (dx / self.zoom * TPS).round() as i64;
        // A scroll restored from elsewhere may already be past the end; don't jump back from there.
        let max = end.ticks().max(self.scroll.ticks());
        let scroll = self.scroll.ticks().saturating_add(delta).clamp(0, max);
        View {
            scroll: Time::from_ticks(scroll),
            ..*self
        }
    }
}

pub fn clamp_zoom(zoom: f64) -> f64 {
    if zoom.is_finite() {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        DEFAULT_ZOOM
    }
}

/// One clip as the widget needs it.
#[derive(Clone, Debug)]
pub struct ClipSpan {
    /// For the pictures and the waveform: which part of the source plays where.
    pub clip: Clip,
    pub name: Arc<str>,
    /// A still or an animation: one picture for the whole file.
    pub still: bool,
    /// Width by height of the upright picture.
    pub aspect: f64,
}

impl ClipSpan {
    pub fn id(&self) -> ClipId {
        self.clip.id
    }

    pub fn start(&self) -> Time {
        self.clip.start
    }

    pub fn end(&self) -> Time {
        self.clip.end()
    }

    pub fn media(&self) -> Option<MediaId> {
        self.clip.content.media()
    }

    pub fn linked(&self) -> bool {
        self.clip.link.is_some()
    }

    pub fn muted(&self) -> bool {
        matches!(&self.clip.content, ClipContent::Audio { mix, .. } if mix.muted)
    }
}

/// Width by height as shown.
fn aspect(media: &MediaSource) -> f64 {
    match &media.probe.video {
        Some(v) if v.width > 0 && v.height > 0 => {
            let (w, h) = (f64::from(v.width), f64::from(v.height));
            if v.rotation % 180 == 90 { h / w } else { w / h }
        }
        _ => 16.0 / 9.0,
    }
}

#[derive(Clone, Debug)]
pub struct Lane {
    /// `None` for the placeholder lanes of a project without a sequence.
    pub track: Option<TrackId>,
    pub label: String,
    pub audio: bool,
    pub y: f64,
    pub height: f64,
    /// Sorted by start. A valid project has no overlaps, so the ends are sorted too.
    pub clips: Vec<ClipSpan>,
    pub gaps: Vec<TimeRange>,
}

impl Lane {
    /// The clips that touch the pixel range `[x0, x1]`.
    pub fn clips_between(&self, view: &View, x0: f64, x1: f64) -> &[ClipSpan] {
        let first = self.clips.partition_point(|c| view.time_to_x(c.end()) < x0);
        let rest = &self.clips[first..];
        let count = rest.partition_point(|c| view.time_to_x(c.start()) <= x1);
        &rest[..count]
    }
}

/// The lanes of the first sequence, top to bottom: highest video track first, then the audio tracks.
#[derive(Clone, Debug)]
pub struct Lanes {
    pub lanes: Vec<Lane>,
    pub end: Time,
    pub rate: FrameRate,
}

impl Default for Lanes {
    fn default() -> Lanes {
        Lanes::from_project(&Project::new(""))
    }
}

impl Lanes {
    pub fn from_project(project: &Project) -> Lanes {
        let sequence = project.sequence();
        let rate = sequence.map_or_else(
            || FrameRate::from_integer(30).expect("30 fps is a valid rate"),
            |s| s.settings.frame_rate,
        );
        let mut lanes = Vec::new();
        let end = sequence.map_or(Time::ZERO, Sequence::end);
        let mut y = RULER_H + LANE_SPACING;
        let mut push = |track: Option<TrackId>, label: String, audio: bool| {
            let mut clips = Vec::new();
            let mut gaps = Vec::new();
            if let (Some(sequence), Some(track)) = (sequence, track) {
                for clip in sequence.clips_on(track) {
                    let source = clip.content.media();
                    let source = source.and_then(|id| project.media.get(&id));
                    let text = match &clip.content {
                        ClipContent::Text { text, .. } => Some(&text.content),
                        ClipContent::Visual { .. } | ClipContent::Audio { .. } => None,
                    };
                    let name = source
                        .map(|m| m.name.as_str())
                        .or(text.map(String::as_str))
                        .unwrap_or("Unknown");
                    clips.push(ClipSpan {
                        clip: clip.clone(),
                        // One line only: a text clip may have several.
                        name: name.lines().next().unwrap_or("").into(),
                        still: source.is_some_and(|m| {
                            matches!(m.kind, MediaKind::Image | MediaKind::AnimatedImage)
                        }),
                        aspect: source.map_or(1.0, aspect),
                    });
                }
                gaps = sequence.gaps(track);
            }
            let height = if audio { AUDIO_H } else { VIDEO_H };
            lanes.push(Lane {
                track,
                label,
                audio,
                y,
                height,
                clips,
                gaps,
            });
            y += height + LANE_SPACING;
        };
        match sequence {
            Some(s) => {
                for (i, t) in s.video_tracks.iter().enumerate().rev() {
                    let label = t.name.clone().unwrap_or_else(|| format!("V{}", i + 1));
                    push(Some(t.id), label, false);
                }
                for (i, t) in s.audio_tracks.iter().enumerate() {
                    let label = t.name.clone().unwrap_or_else(|| format!("A{}", i + 1));
                    push(Some(t.id), label, true);
                }
            }
            None => {
                push(None, "V1".into(), false);
                push(None, "A1".into(), true);
            }
        }
        Lanes { lanes, end, rate }
    }

    pub fn is_empty(&self) -> bool {
        self.lanes.iter().all(|l| l.clips.is_empty())
    }

    pub fn lane_at(&self, y: f64) -> Option<&Lane> {
        self.lanes.iter().find(|l| y >= l.y && y < l.y + l.height)
    }

    /// Height needed to show the ruler and every lane.
    pub fn height(&self) -> f64 {
        self.lanes
            .last()
            .map_or(RULER_H, |l| l.y + l.height + LANE_SPACING)
    }
}

/// What is under a point of the widget.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    /// The square above the track headers.
    Corner,
    Header(Option<TrackId>),
    Ruler(Time),
    ClipBody {
        clip: ClipId,
        track: TrackId,
    },
    ClipEdge {
        clip: ClipId,
        track: TrackId,
        edge: Edge,
    },
    Gap {
        track: TrackId,
        range: TimeRange,
    },
    /// A lane with nothing at this point. `track` is `None` in a project without a sequence.
    Empty {
        track: Option<TrackId>,
        time: Time,
    },
    Nothing,
}

impl Hit {
    /// CSS cursor name to show over this, if not the normal one.
    pub fn cursor_name(&self) -> Option<&'static str> {
        match self {
            Hit::ClipEdge { .. } => Some("ew-resize"),
            _ => None,
        }
    }
}

pub fn hit_test(lanes: &Lanes, view: &View, x: f64, y: f64) -> Hit {
    if y < 0.0 || x < 0.0 {
        return Hit::Nothing;
    }
    if x < HEADER_W {
        return match lanes.lane_at(y) {
            _ if y < RULER_H => Hit::Corner,
            Some(lane) => Hit::Header(lane.track),
            None => Hit::Nothing,
        };
    }
    if y < RULER_H {
        return Hit::Ruler(view.x_to_time(x).max(Time::ZERO));
    }
    let Some(lane) = lanes.lane_at(y) else {
        return Hit::Nothing;
    };
    let time = view.x_to_time(x).max(Time::ZERO);
    let Some(track) = lane.track else {
        return Hit::Empty { track: None, time };
    };

    let near = lane.clips_between(view, x - EDGE_MIN, x + EDGE_MIN);
    let span = |c: &ClipSpan| (view.time_to_x(c.start()), view.time_to_x(c.end()));
    let inner = |x0: f64, x1: f64| ((x1 - x0) / 3.0).min(EDGE_INSIDE);

    // Inside a clip, that clip wins over a neighbour's outer zone.
    for clip in near {
        let (x0, x1) = span(clip);
        if x >= x0 && x < x1 {
            let inside = inner(x0, x1);
            let edge = if x - x0 < inside {
                Edge::In
            } else if x1 - x <= inside {
                Edge::Out
            } else {
                return Hit::ClipBody {
                    clip: clip.id(),
                    track,
                };
            };
            return Hit::ClipEdge {
                clip: clip.id(),
                track,
                edge,
            };
        }
    }

    // Outside every clip: the nearest narrow edge that reaches this far.
    let mut best: Option<(f64, ClipId, Edge)> = None;
    for clip in near {
        let (x0, x1) = span(clip);
        let outer = (EDGE_MIN - inner(x0, x1)).max(0.0);
        for (distance, edge) in [(x0 - x, Edge::In), (x - x1, Edge::Out)] {
            if (0.0..=outer).contains(&distance) && best.is_none_or(|b| distance < b.0) {
                best = Some((distance, clip.id(), edge));
            }
        }
    }
    if let Some((_, clip, edge)) = best {
        return Hit::ClipEdge { clip, track, edge };
    }

    match lane.gaps.iter().find(|g| g.contains(time)) {
        Some(&range) => Hit::Gap { track, range },
        None => Hit::Empty {
            track: Some(track),
            time,
        },
    }
}

/// Labelled ruler positions are at least this far apart.
const LABEL_SPACING: f64 = 90.0;

/// The labelled ticks between `x = HEADER_W` (minus one step) and `width`.
pub fn ruler_ticks(view: &View, rate: FrameRate, width: f64) -> Vec<(Time, String)> {
    let fps = rate.as_f64();
    let min_seconds = LABEL_SPACING / view.zoom;

    // Below one second the ticks sit on frames, above it on whole seconds.
    let frame_step = [1i64, 2, 5, 10, 15, 30]
        .into_iter()
        .find(|&n| n as f64 / fps >= min_seconds && (n as f64) < fps);
    let second_step = [
        1i64, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200,
    ]
    .into_iter()
    .find(|&s| s as f64 >= min_seconds)
    .unwrap_or(14400);

    let left = view.scroll.max(Time::ZERO);
    let right = view.x_to_time(width);
    let mut ticks = Vec::new();
    // The bound is a guard against absurd widths; a screen holds far fewer.
    const LIMIT: usize = 512;
    if let Some(step) = frame_step {
        let mut frame = left.frame_floor(rate) / step * step;
        while ticks.len() < LIMIT {
            let Ok(t) = Time::from_frame(frame, rate) else {
                break;
            };
            if t > right {
                break;
            }
            let second = t.ticks() / Time::TICKS_PER_SECOND;
            let first = Time::from_seconds(second).map_or(0, |s| s.frame_floor(rate));
            let in_second = (frame - first).max(0);
            ticks.push((t, format!("{}:{in_second:02}", timecode(second))));
            frame += step;
        }
    } else {
        let mut second = left.ticks() / Time::TICKS_PER_SECOND / second_step * second_step;
        while ticks.len() < LIMIT {
            let Ok(t) = Time::from_seconds(second) else {
                break;
            };
            if t > right {
                break;
            }
            ticks.push((t, timecode(second)));
            second += second_step;
        }
    }
    ticks
}

/// `m:ss`, or `h:mm:ss` from one hour on.
fn timecode(seconds: i64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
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

    /// One video lane with clips at the given `(start, end)` seconds.
    fn lanes(spans: &[(i64, i64)]) -> Lanes {
        let mut lanes = Lanes::from_project(&sample_project(1));
        let lane = &mut lanes.lanes[0];
        let template = lane.clips[0].clone();
        lane.clips = spans
            .iter()
            .enumerate()
            .map(|(i, &(a, b))| {
                let mut span = template.clone();
                span.clip.id = ClipId::from_u64(i as u64 + 1);
                (span.clip.start, span.clip.duration) = (secs(a), secs(b - a));
                span
            })
            .collect();
        lane.gaps = Vec::new();
        lanes
    }

    #[test]
    fn time_and_pixels_round_trip() {
        let v = View {
            zoom: 100.0,
            scroll: secs(10),
        };
        assert_eq!(v.time_to_x(secs(10)), HEADER_W);
        assert_eq!(v.time_to_x(secs(12)), HEADER_W + 200.0);
        assert_eq!(v.x_to_time(HEADER_W + 200.0), secs(12));
        v.x_to_time(f64::MAX);
        v.x_to_time(f64::MIN);
    }

    #[test]
    fn zoom_keeps_the_time_under_the_mouse() {
        let v = View {
            zoom: 50.0,
            scroll: secs(100),
        };
        for factor in [1.2, 0.8, 7.0, 1e9] {
            let x = 400.0;
            let z = v.zoomed(factor, x);
            let moved = (z.time_to_x(v.x_to_time(x)) - x).abs();
            assert!(moved < 0.01, "factor {factor}: {moved}");
        }
        assert_eq!(view(50.0).zoomed(0.5, 400.0).scroll, Time::ZERO);
        assert_eq!(view(50.0).zoomed(1e12, 100.0).zoom, MAX_ZOOM);
        assert_eq!(view(50.0).zoomed(0.0, 100.0).zoom, MIN_ZOOM);
    }

    #[test]
    fn scroll_stays_between_start_and_end() {
        let v = view(10.0);
        assert_eq!(v.scrolled_by(-500.0, secs(60)).scroll, Time::ZERO);
        assert_eq!(v.scrolled_by(1e9, secs(60)).scroll, secs(60));
    }

    #[test]
    fn edge_zones_are_at_least_six_pixels_at_every_zoom() {
        // An isolated 1 s clip, from sub-pixel to very wide.
        let l = lanes(&[(10, 11)]);
        let y = l.lanes[0].y + 1.0;
        let mut zoom = MIN_ZOOM;
        while zoom <= MAX_ZOOM {
            let v = View {
                zoom,
                scroll: secs(9),
            };
            // Keep the clip on screen with room on both sides.
            let v = View {
                scroll: v.x_to_time(HEADER_W - 100.0 + zoom),
                ..v
            };
            let (x0, x1) = (v.time_to_x(secs(10)), v.time_to_x(secs(11)));
            let (mut ins, mut outs) = (0, 0);
            let mut x = x0 - 20.0;
            while x < x1 + 20.0 {
                if x >= HEADER_W {
                    match hit_test(&l, &v, x, y) {
                        Hit::ClipEdge { edge: Edge::In, .. } => ins += 1,
                        Hit::ClipEdge {
                            edge: Edge::Out, ..
                        } => outs += 1,
                        _ => {}
                    }
                }
                x += 0.25;
            }
            // Counted in quarter pixels. Under 6 px wide, In and Out share the clip's inside.
            assert!(ins >= 23 && outs >= 23, "zoom {zoom}: {ins} {outs}");
            zoom *= 1.7;
        }
    }

    #[test]
    fn body_edges_and_adjacent_clips() {
        let l = lanes(&[(0, 2), (2, 4)]);
        let v = view(100.0);
        let y = l.lanes[0].y + 1.0;
        let at = |x: f64| hit_test(&l, &v, HEADER_W + x, y);
        let id = ClipId::from_u64;
        assert!(matches!(at(100.0), Hit::ClipBody { clip, .. } if clip == id(1)));
        assert!(matches!(at(1.0), Hit::ClipEdge { edge: Edge::In, .. }));
        assert!(matches!(at(199.0), Hit::ClipEdge { clip, edge: Edge::Out, .. } if clip == id(1)));
        assert!(matches!(at(201.0), Hit::ClipEdge { clip, edge: Edge::In, .. } if clip == id(2)));
        assert_eq!(at(199.0).cursor_name(), Some("ew-resize"));
        assert_eq!(at(100.0).cursor_name(), None);
        assert!(matches!(at(900.0), Hit::Empty { .. }));
    }

    #[test]
    fn ruler_header_and_outside() {
        let l = lanes(&[(0, 2)]);
        let v = view(100.0);
        assert_eq!(hit_test(&l, &v, HEADER_W + 100.0, 5.0), Hit::Ruler(secs(1)));
        assert_eq!(hit_test(&l, &v, 3.0, 5.0), Hit::Corner);
        assert!(matches!(
            hit_test(&l, &v, 3.0, l.lanes[0].y + 1.0),
            Hit::Header(Some(_))
        ));
        assert_eq!(hit_test(&l, &v, 300.0, 10_000.0), Hit::Nothing);
    }

    #[test]
    fn gaps_match_the_sequence_and_are_hit() {
        let project = sample_project(20);
        let sequence = project.sequence().unwrap();
        let l = Lanes::from_project(&project);
        for lane in &l.lanes {
            assert_eq!(lane.gaps, sequence.gaps(lane.track.unwrap()));
        }
        let lane = &l.lanes[0];
        let gap = lane.gaps[0];
        let v = view(100.0);
        let x = (v.time_to_x(gap.start) + v.time_to_x(gap.end)) / 2.0;
        assert_eq!(
            hit_test(&l, &v, x, lane.y + 1.0),
            Hit::Gap {
                track: lane.track.unwrap(),
                range: gap
            }
        );
    }

    #[test]
    fn empty_project_has_placeholder_lanes() {
        let l = Lanes::default();
        let labels: Vec<_> = l.lanes.iter().map(|l| l.label.as_str()).collect();
        assert_eq!(labels, ["V1", "A1"]);
        assert!(l.is_empty());
        assert!(matches!(
            hit_test(&l, &view(60.0), 300.0, l.lanes[0].y + 1.0),
            Hit::Empty { track: None, .. }
        ));
    }

    #[test]
    fn visible_clips_are_only_those_on_screen() {
        let spans: Vec<(i64, i64)> = (0..500).map(|i| (i * 2, i * 2 + 1)).collect();
        let l = lanes(&spans);
        let v = View {
            zoom: 100.0,
            scroll: secs(500),
        };
        let shown = l.lanes[0].clips_between(&v, HEADER_W, 1000.0);
        assert_eq!(shown.len(), 5);
        assert_eq!(shown[0].start(), secs(500));
    }

    #[test]
    fn ruler_labels() {
        let rate = FrameRate::from_integer(30).unwrap();
        let labels = |zoom| -> Vec<String> {
            ruler_ticks(&view(zoom), rate, 600.0)
                .into_iter()
                .map(|t| t.1)
                .collect()
        };
        assert_eq!(&labels(100.0)[..3], ["0:00", "0:01", "0:02"]);
        assert_eq!(&labels(1000.0)[..3], ["0:00:00", "0:00:05", "0:00:10"]);
        assert_eq!(&labels(0.1)[..2], ["0:00", "15:00"]);
    }
}
