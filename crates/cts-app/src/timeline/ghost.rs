//! Where a dragged clip will land: drawn above the clips and below the playhead.

use cts_core::id::{ClipId, TrackId};
use cts_core::time::{Time, TimeRange};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, graphene, gsk};

use super::Timeline;
use super::draw::Painter;
use super::hit::{HEADER_W, Lane, Lanes, RULER_H};
use crate::app::App;
use crate::theme;
use crate::window::Ui;

/// What is drawn on top of the clips while something is dragged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ghost {
    /// The dragged clips where they will be.
    pub clips: Vec<(ClipId, TrackId, TimeRange)>,
    /// Where they are now.
    pub left: Vec<(TrackId, TimeRange)>,
    /// What other clips lose.
    pub removed: Vec<(TrackId, TimeRange)>,
    /// The line that was snapped to.
    pub snap: Option<Time>,
    /// Where dropped files go.
    pub marker: Option<Time>,
}

/// Shows `ghost`, or takes it away.
pub(super) fn show(timeline: &Timeline, ghost: Option<Ghost>) {
    timeline.imp().ghost.replace(ghost);
    timeline.queue_draw();
}

fn alpha(color: gdk::RGBA, a: f32) -> gdk::RGBA {
    gdk::RGBA::new(color.red(), color.green(), color.blue(), a)
}

fn fill(painter: &Painter, color: gdk::RGBA, x: f64, y: f64, w: f64, h: f64) {
    let area = graphene::Rect::new(x as f32, y as f32, w as f32, h as f32);
    painter.snapshot.append_color(&color, &area);
}

/// The part of `range` on `lane` that is on screen.
fn area(painter: &Painter, lane: &Lane, range: TimeRange) -> Option<graphene::Rect> {
    let x0 = painter.view.time_to_x(range.start).max(HEADER_W);
    let x1 = painter.view.time_to_x(range.end).min(painter.width);
    (x1 > x0).then(|| {
        graphene::Rect::new(
            x0 as f32,
            (lane.y + 1.0) as f32,
            (x1 - x0).max(1.0) as f32,
            (lane.height - 2.0) as f32,
        )
    })
}

fn boxed(painter: &Painter, area: graphene::Rect, body: gdk::RGBA, border: gdk::RGBA) {
    painter.snapshot.append_color(&body, &area);
    let outline = gsk::RoundedRect::from_rect(area, 4.0);
    painter
        .snapshot
        .append_border(&outline, &[2.0; 4], &[border; 4]);
}

impl Ghost {
    pub(super) fn draw(&self, painter: &mut Painter, lanes: &Lanes) {
        let lane = |track: TrackId| lanes.lanes.iter().find(|l| l.track == Some(track));
        for &(track, range) in &self.left {
            if let Some(area) = lane(track).and_then(|l| area(painter, l, range)) {
                let dim = alpha(theme::BG_BASE, 0.75);
                painter.snapshot.append_color(&dim, &area);
            }
        }
        for &(track, range) in &self.removed {
            if let Some(area) = lane(track).and_then(|l| area(painter, l, range)) {
                boxed(painter, area, alpha(theme::BG_BASE, 0.6), theme::WARNING);
            }
        }
        for &(clip, track, range) in &self.clips {
            let Some(lane) = lane(track) else {
                continue;
            };
            let Some(area) = area(painter, lane, range) else {
                continue;
            };
            let body = if lane.audio {
                theme::CLIP_AUDIO
            } else {
                theme::CLIP_VIDEO
            };
            painter.snapshot.append_color(&body, &area);
            boxed(painter, area, alpha(theme::ACCENT, 0.3), theme::ACCENT);
            if let Some(span) = lane.clips.iter().find(|c| c.id == clip) {
                painter.snapshot.push_clip(&area);
                painter.text(
                    &span.name,
                    theme::TEXT,
                    f64::from(area.x()) + 6.0,
                    f64::from(area.y()) + 2.0,
                );
                painter.snapshot.pop();
            }
        }
        let line = |time: Time, color: gdk::RGBA, head: f64| {
            let x = painter.view.time_to_x(time);
            if x < HEADER_W || x > painter.width {
                return;
            }
            let height = lanes.height() - RULER_H;
            fill(painter, color, x - 0.5, RULER_H, 1.0, height);
            fill(painter, color, x - head / 2.0, RULER_H, head, 4.0);
        };
        if let Some(at) = self.snap {
            line(at, theme::WARNING, 1.0);
        }
        if let Some(at) = self.marker {
            line(at, theme::TEXT, 11.0);
        }
    }
}

/// Nothing to set up: `drag` and `drop` call [`show`].
pub fn install(_app: &App, _ui: &Ui) {}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use cts_core::id::ClipId;

    use super::*;
    use crate::timeline::drag::Session;
    use crate::timeline::hit::{Edge, Hit};
    use crate::timeline::sample::sample_project;

    /// Writes pictures of the move, trim and drop states into `$CTS_GHOST_DIR`. Needs a display (a headless
    /// compositor is enough).
    #[test]
    #[ignore = "needs a Wayland display and CTS_GHOST_DIR"]
    fn write_ghost_pictures() {
        let dir = std::path::PathBuf::from(std::env::var("CTS_GHOST_DIR").expect("CTS_GHOST_DIR"));
        gtk::init().expect("a display");
        let provider = gtk::CssProvider::new();
        provider.load_from_string("window { background: #1b1c20; color: #e6e8ee; }");
        let timeline = Timeline::new();
        let window = gtk::Window::builder()
            .default_width(900)
            .default_height(140)
            .child(&timeline)
            .build();
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&window),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        window.present();
        let mut project = sample_project(4);
        for media in project.media.values_mut() {
            media.probe.duration = Some(Time::from_seconds(20).unwrap());
        }
        let project = Arc::new(project);
        timeline.set_project(project.clone());
        let context = gtk::glib::MainContext::default();
        let until = Instant::now() + std::time::Duration::from_secs(1);
        while Instant::now() < until {
            context.iteration(false);
        }
        let renderer = window.native().and_then(|n| n.renderer()).unwrap();
        let save = |name: &str, ghost: Ghost| {
            show(&timeline, Some(ghost));
            let snapshot = gtk::Snapshot::new();
            gtk::subclass::widget::WidgetImpl::snapshot(timeline.imp(), &snapshot);
            let node = snapshot.to_node().unwrap();
            renderer
                .render_texture(&node, None)
                .save_to_png(dir.join(name))
                .unwrap();
        };
        let seconds = |s: i64| Time::from_seconds(s).unwrap();
        let drag = |hit, grab, to| {
            let mut session =
                Session::begin(project.clone(), seconds(12), hit, seconds(grab)).unwrap();
            let update = session.update(to, Time::from_ticks(Time::TICKS_PER_SECOND / 8), true);
            update.unwrap().ghost
        };
        let track = TrackId::from_u64(1);
        let clip = ClipId::from_u64(1);
        save(
            "move.png",
            drag(Hit::ClipBody { clip, track }, 0, seconds(3)),
        );
        let edge = Edge::Out;
        let clip = ClipId::from_u64(5);
        save(
            "trim.png",
            drag(Hit::ClipEdge { clip, track, edge }, 9, seconds(7)),
        );
        save(
            "drop.png",
            Ghost {
                marker: Some(seconds(9)),
                snap: Some(seconds(9)),
                ..Ghost::default()
            },
        );
    }
}
