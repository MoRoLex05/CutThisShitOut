//! Turns the lanes into render nodes. Colours come from `theme.rs`.

use std::collections::{HashMap, HashSet};

use cts_core::id::{ClipId, MediaId};
use cts_core::time::Time;
use gtk::prelude::*;
use gtk::{gdk, graphene, gsk, pango};

use super::hit::{self, ClipSpan, HEADER_W, Lane, Lanes, RULER_H, View};
use crate::theme;

/// Below these clip widths (pixels) the name, or the rounded corners too, are left out.
const NAME_MIN_W: f64 = 24.0;
const ROUND_MIN_W: f64 = 8.0;
const ICON: f32 = 12.0;
const HANDLE_W: f64 = 4.0;

/// Pango layouts and icons, kept between redraws.
#[derive(Default)]
pub struct Cache {
    layouts: HashMap<String, pango::Layout>,
    icons: HashMap<&'static str, gtk::IconPaintable>,
}

impl Cache {
    pub fn clear(&mut self) {
        self.layouts.clear();
        self.icons.clear();
    }

    fn layout(&mut self, widget: &gtk::Widget, text: &str) -> pango::Layout {
        if let Some(layout) = self.layouts.get(text) {
            return layout.clone();
        }
        // Scrolling makes ever new timecodes; don't keep them all.
        if self.layouts.len() >= 1024 {
            self.layouts.clear();
        }
        let layout = widget.create_pango_layout(Some(text));
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrFloat::new_scale(0.85));
        layout.set_attributes(Some(&attrs));
        self.layouts.insert(text.to_owned(), layout.clone());
        layout
    }

    fn icon(&mut self, widget: &gtk::Widget, name: &'static str) -> gtk::IconPaintable {
        self.icons
            .entry(name)
            .or_insert_with(|| {
                gtk::IconTheme::for_display(&widget.display()).lookup_icon(
                    name,
                    &[],
                    ICON as i32,
                    widget.scale_factor(),
                    widget.direction(),
                    gtk::IconLookupFlags::FORCE_SYMBOLIC,
                )
            })
            .clone()
    }
}

pub struct Painter<'a> {
    pub widget: &'a gtk::Widget,
    pub snapshot: &'a gtk::Snapshot,
    pub cache: &'a mut Cache,
    pub view: View,
    pub width: f64,
    pub height: f64,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
}

pub(super) fn alpha(color: gdk::RGBA, a: f32) -> gdk::RGBA {
    gdk::RGBA::new(color.red(), color.green(), color.blue(), a)
}

impl Painter<'_> {
    pub(super) fn fill(&self, color: gdk::RGBA, x: f64, y: f64, w: f64, h: f64) {
        self.snapshot.append_color(&color, &rect(x, y, w, h));
    }

    fn border(&self, color: gdk::RGBA, width: f32, radius: f32, area: graphene::Rect) {
        let outline = gsk::RoundedRect::from_rect(area, radius);
        self.snapshot
            .append_border(&outline, &[width; 4], &[color; 4]);
    }

    /// Draws one line of text with its top left corner at `(x, y)`.
    pub(super) fn text(&mut self, text: &str, color: gdk::RGBA, x: f64, y: f64) {
        let layout = self.cache.layout(self.widget, text);
        self.snapshot.save();
        self.snapshot
            .translate(&graphene::Point::new(x as f32, y as f32));
        self.snapshot.append_layout(&layout, &color);
        self.snapshot.restore();
    }

    fn icon(&mut self, name: &'static str, x: f64, y: f64) {
        let icon = self.cache.icon(self.widget, name);
        self.snapshot.save();
        self.snapshot
            .translate(&graphene::Point::new(x as f32, y as f32));
        icon.snapshot_symbolic(
            self.snapshot,
            f64::from(ICON),
            f64::from(ICON),
            &[theme::TEXT],
        );
        self.snapshot.restore();
    }

    /// Restricts drawing to the lane area, right of the headers.
    fn push_lane_area(&self) {
        self.snapshot.push_clip(&rect(
            HEADER_W,
            0.0,
            (self.width - HEADER_W).max(0.0),
            self.height,
        ));
    }

    /// Everything that only changes with the project, the selection, the view or the size.
    pub fn content(
        &mut self,
        lanes: &Lanes,
        selection: &HashSet<ClipId>,
        missing: &HashSet<MediaId>,
    ) {
        self.fill(theme::BG_BASE, 0.0, 0.0, self.width, self.height);
        for lane in &lanes.lanes {
            self.fill(
                alpha(theme::BG_PANEL, 0.7),
                HEADER_W,
                lane.y,
                self.width - HEADER_W,
                lane.height,
            );
        }

        self.push_lane_area();
        for lane in &lanes.lanes {
            for clip in lane.clips_between(&self.view, HEADER_W, self.width) {
                let gone = clip.media.is_some_and(|m| missing.contains(&m));
                self.clip(lane, clip, selection.contains(&clip.id), gone);
            }
        }
        self.ruler(lanes);
        self.snapshot.pop();

        self.headers(lanes);
        if lanes.is_empty() {
            self.hint(lanes);
        }
    }

    fn clip(&mut self, lane: &Lane, clip: &ClipSpan, selected: bool, missing: bool) {
        let x0 = self.view.time_to_x(clip.start);
        let x1 = self.view.time_to_x(clip.end);
        // Keep huge clips within a sane range for the f32 renderer.
        let left = x0.max(HEADER_W - 16.0);
        let right = x1.min(self.width + 16.0);
        // A 1 px seam between neighbours; never thinner than 1 px.
        let w = (right - left - 1.0).max(1.0);
        let (y, h) = (lane.y + 1.0, lane.height - 2.0);
        let body = if lane.audio {
            theme::CLIP_AUDIO
        } else {
            theme::CLIP_VIDEO
        };
        if w < ROUND_MIN_W {
            let color = if selected {
                theme::ACCENT
            } else if missing {
                theme::WARNING
            } else {
                body
            };
            self.fill(color, left, y, w, h);
            return;
        }

        let outline = gsk::RoundedRect::from_rect(rect(left, y, w, h), 5.0);
        self.snapshot.push_rounded_clip(&outline);
        self.fill(body, left, y, w, h);
        if selected {
            self.fill(alpha(theme::ACCENT, 0.3), left, y, w, h);
        }
        if missing {
            self.fill(alpha(theme::WARNING, 0.25), left, y, w, h);
        }
        if w >= NAME_MIN_W {
            // Stay readable when the start is scrolled out of view.
            let mut x = left.max(HEADER_W) + 6.0;
            if clip.linked {
                self.icon("insert-link-symbolic", x, y + 5.0);
                x += f64::from(ICON) + 4.0;
            }
            if clip.muted {
                self.icon("audio-volume-muted-symbolic", x, y + 5.0);
                x += f64::from(ICON) + 4.0;
            }
            self.text(&clip.name, theme::TEXT, x, y + 3.0);
            if missing {
                self.text(
                    "Missing",
                    theme::WARNING,
                    left.max(HEADER_W) + 6.0,
                    y + h - 18.0,
                );
            }
        }
        self.snapshot.pop();

        if selected {
            self.border(theme::ACCENT, 2.0, 5.0, rect(left, y, w, h));
        } else if missing {
            self.border(theme::WARNING, 1.0, 5.0, rect(left, y, w, h));
        }
    }

    fn ruler(&mut self, lanes: &Lanes) {
        self.fill(
            theme::BG_PANEL,
            HEADER_W,
            0.0,
            self.width - HEADER_W,
            RULER_H,
        );
        self.fill(
            theme::BORDER,
            HEADER_W,
            RULER_H - 1.0,
            self.width - HEADER_W,
            1.0,
        );
        let ticks = hit::ruler_ticks(&self.view, lanes.rate, self.width);
        for (time, label) in ticks {
            let x = self.view.time_to_x(time);
            self.fill(theme::TEXT_DIM, x, RULER_H - 7.0, 1.0, 7.0);
            self.text(&label, theme::TEXT_DIM, x + 4.0, 2.0);
        }
    }

    fn headers(&mut self, lanes: &Lanes) {
        self.fill(theme::BG_PANEL, 0.0, 0.0, HEADER_W, self.height);
        self.fill(theme::BORDER, HEADER_W - 1.0, 0.0, 1.0, self.height);
        for lane in &lanes.lanes {
            self.fill(theme::BG_RAISED, 4.0, lane.y, HEADER_W - 9.0, lane.height);
            self.text(
                &lane.label,
                theme::TEXT,
                12.0,
                lane.y + lane.height / 2.0 - 8.0,
            );
        }
    }

    fn hint(&mut self, lanes: &Lanes) {
        let Some(lane) = lanes.lanes.first() else {
            return;
        };
        self.text(
            "Drag a clip here",
            theme::TEXT_DIM,
            HEADER_W + 16.0,
            lane.y + lane.height / 2.0 - 8.0,
        );
    }

    /// Highlight of the gap under the mouse.
    pub fn hover_gap(&self, lane: &Lane, start: Time, end: Time) {
        let x0 = self.view.time_to_x(start).max(HEADER_W);
        let x1 = self.view.time_to_x(end).min(self.width);
        if x1 > x0 {
            self.fill(alpha(theme::ACCENT, 0.18), x0, lane.y, x1 - x0, lane.height);
            let area = rect(x0, lane.y, x1 - x0, lane.height);
            self.border(alpha(theme::ACCENT, 0.7), 1.0, 3.0, area);
        }
    }

    /// Trim handles of the clip under the mouse.
    pub fn handles(&self, lane: &Lane, clip: &ClipSpan) {
        let x0 = self.view.time_to_x(clip.start);
        let x1 = self.view.time_to_x(clip.end);
        if x1 - x0 < 3.0 * HANDLE_W {
            return;
        }
        for x in [x0, x1 - 1.0 - HANDLE_W] {
            if x >= HEADER_W && x <= self.width {
                self.fill(
                    alpha(theme::TEXT, 0.85),
                    x,
                    lane.y + 4.0,
                    HANDLE_W,
                    lane.height - 8.0,
                );
            }
        }
    }

    pub fn playhead(&self, time: Time) {
        let x = self.view.time_to_x(time);
        if x < HEADER_W || x > self.width {
            return;
        }
        self.fill(theme::ACCENT, x - 1.0, 0.0, 2.0, self.height);
        self.fill(theme::ACCENT, x - 5.0, 0.0, 10.0, 8.0);
    }
}
