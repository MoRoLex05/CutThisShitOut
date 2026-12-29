//! The project's media in the media panel: what has been imported and what is being read right now.

use std::cell::RefCell;
use std::rc::Rc;

use cts_core::edit::Command;
use cts_core::id::MediaId;
use cts_core::model::MediaKind;
use cts_core::time::Time;
use cts_engine::jobs::JobId;
use gtk::gdk;
use gtk::prelude::*;

use super::MediaDrag;
use crate::app::{App, AppAction, AppState, MediaStatus, UiUpdate};
use crate::window::Ui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Media(MediaId),
    /// Being read; not in the project yet.
    Reading(JobId),
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    key: Key,
    icon: &'static str,
    name: String,
    /// Empty for pictures.
    length: String,
    /// Text and CSS class.
    badge: Option<(String, &'static str)>,
}

fn icon(kind: &MediaKind) -> &'static str {
    match kind {
        MediaKind::Video => "video-x-generic-symbolic",
        MediaKind::Audio => "audio-x-generic-symbolic",
        MediaKind::Image | MediaKind::AnimatedImage | MediaKind::ImageSequence { .. } => {
            "image-x-generic-symbolic"
        }
    }
}

/// "0:07", "12:30", "1:02:03"
fn length(duration: Time) -> String {
    let second = Time::TICKS_PER_SECOND;
    let seconds = duration.ticks().max(0).saturating_add(second / 2) / second;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn percent(progress: f32) -> u32 {
    (progress.clamp(0.0, 1.0) * 100.0) as u32
}

fn badge(status: MediaStatus) -> Option<(String, &'static str)> {
    let (text, class) = match status {
        MediaStatus::Checking | MediaStatus::Ready => return None,
        MediaStatus::Pending => ("not copied yet".to_owned(), "info"),
        MediaStatus::Linking => ("linking".to_owned(), "info"),
        MediaStatus::Copying(progress) => (format!("copying {} %", percent(progress)), "info"),
        MediaStatus::Missing => ("missing".to_owned(), "error"),
        MediaStatus::Changed => ("changed".to_owned(), "warning"),
    };
    Some((text, class))
}

fn rows(state: &AppState) -> Vec<Row> {
    let Some(project) = state.content() else {
        return Vec::new();
    };
    let mut rows: Vec<Row> = project
        .media
        .values()
        .map(|media| Row {
            key: Key::Media(media.id),
            icon: icon(&media.kind),
            name: media.name.clone(),
            length: media.probe.duration.map(length).unwrap_or_default(),
            badge: state.media_status(media.id).and_then(badge),
        })
        .collect();
    rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.name.clone()));
    let reading = state.imports.iter().flat_map(|batch| &batch.items);
    rows.extend(reading.map(|item| Row {
        key: Key::Reading(item.job),
        icon: "content-loading-symbolic",
        name: item.name.clone(),
        length: String::new(),
        badge: Some((format!("reading {} %", percent(item.progress)), "info")),
    }));
    rows
}

/// What Enter or a double click on a row does: the media goes to the end of the timeline, over nothing.
fn activate(state: &AppState, key: Key) -> Option<AppAction> {
    let Key::Media(media) = key else {
        return None;
    };
    Some(AppAction::Edit(Command::AddToTimeline {
        media,
        at: state.end(),
    }))
}

struct RowWidgets {
    row: gtk::ListBoxRow,
    length: gtk::Label,
    badge: gtk::Label,
}

fn row_widgets(app: &App, row: &Row) -> RowWidgets {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.append(&gtk::Image::from_icon_name(row.icon));
    let name = gtk::Label::new(Some(&row.name));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    name.set_max_width_chars(16);
    content.append(&name);
    let badge = gtk::Label::new(None);
    badge.add_css_class("media-badge");
    content.append(&badge);
    let length = gtk::Label::new(None);
    length.add_css_class("placeholder");
    content.append(&length);

    let widget = gtk::ListBoxRow::new();
    widget.set_child(Some(&content));
    match row.key {
        Key::Media(media) => {
            widget.set_tooltip_text(Some(&format!(
                "{}\nDrag onto the timeline, or press Enter to add it at the end",
                row.name
            )));
            let drag = gtk::DragSource::new();
            drag.set_actions(gdk::DragAction::COPY);
            drag.connect_prepare(move |_, _, _| {
                Some(gdk::ContentProvider::for_value(
                    &MediaDrag(media).to_value(),
                ))
            });
            widget.add_controller(drag);
        }
        Key::Reading(job) => {
            widget.set_tooltip_text(Some(&row.name));
            let cancel = gtk::Button::from_icon_name("process-stop-symbolic");
            cancel.add_css_class("flat");
            cancel.set_tooltip_text(Some("Cancel import (Tab to it, then Enter)"));
            let app = app.clone();
            cancel.connect_clicked(move |_| app.dispatch(AppAction::CancelJob(job)));
            content.append(&cancel);
        }
    }
    RowWidgets {
        row: widget,
        length,
        badge,
    }
}

fn update(widgets: &RowWidgets, row: &Row) {
    widgets.length.set_text(&row.length);
    widgets.badge.set_visible(row.badge.is_some());
    let (text, class) = row.badge.clone().unwrap_or_default();
    widgets.badge.set_text(&text);
    for other in ["info", "warning", "error"] {
        widgets.badge.remove_css_class(other);
    }
    if !class.is_empty() {
        widgets.badge.add_css_class(class);
    }
}

/// Puts the list into the media panel, between the bars and the browser, and returns it.
pub fn install(app: &App, ui: &Ui) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 4);
    section.add_css_class("media-section");
    let title = gtk::Label::new(Some("In this project"));
    title.add_css_class("placeholder");
    title.set_xalign(0.0);
    let list = gtk::ListBox::new();
    list.add_css_class("media-list");
    list.set_activate_on_single_click(false);
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_child(Some(&list));
    scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
    scroller.set_propagate_natural_height(true);
    scroller.set_max_content_height(140);
    let empty = gtk::Label::new(Some(
        "Nothing imported yet. Double-click a file below, or drop one here.",
    ));
    empty.add_css_class("placeholder");
    empty.set_wrap(true);
    empty.set_max_width_chars(28);
    empty.set_xalign(0.0);
    section.append(&title);
    section.append(&scroller);
    section.append(&empty);
    ui.media_panel
        .insert_child_after(&section, Some(&ui.media_bars));

    let shown: Rc<RefCell<Vec<(Key, RowWidgets)>>> = Rc::default();
    let (on_activate, keys) = (app.clone(), Rc::clone(&shown));
    list.connect_row_activated(move |_, activated| {
        let key = keys
            .borrow()
            .iter()
            .find(|(_, widgets)| widgets.row == *activated)
            .map(|(key, _)| *key);
        if let Some(action) = key.and_then(|key| on_activate.with_state(|s| activate(s, key))) {
            on_activate.dispatch(action);
        }
    });

    let root = section.clone();
    app.subscribe(
        &[UiUpdate::Project, UiUpdate::MediaStatus, UiUpdate::Imports],
        move |app| {
            let (open, rows) = app.with_state(|s| (s.content().is_some(), rows(s)));
            section.set_visible(open);
            empty.set_visible(rows.is_empty());
            scroller.set_visible(!rows.is_empty());
            // Rows are only rebuilt when the set of files changes: progress must not steal the focus.
            let same = shown
                .borrow()
                .iter()
                .map(|(key, _)| *key)
                .eq(rows.iter().map(|r| r.key));
            if !same {
                list.remove_all();
                let mut new = Vec::new();
                for row in &rows {
                    let widgets = row_widgets(app, row);
                    list.append(&widgets.row);
                    new.push((row.key, widgets));
                }
                shown.replace(new);
            }
            for ((_, widgets), row) in shown.borrow().iter().zip(&rows) {
                update(widgets, row);
            }
        },
    );
    root
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use cts_core::file::ImportMode;

    use super::*;
    use crate::app::Phase;
    use crate::app::testing::{TestApp, TestDir};

    /// A short test video with sound, made by the ffmpeg program.
    fn write_video(path: &Path) {
        let status = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=30:duration=2",
            ])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(path)
            .status()
            .expect("the ffmpeg program");
        assert!(status.success());
    }

    #[test]
    fn a_video_import_shows_up_with_badges_until_it_is_copied() {
        let dir = TestDir::new();
        let app = TestApp::new(dir.path());
        app.dispatch(AppAction::NewProject);
        app.wait_for("the new project", |s| s.phase() == Phase::Open);
        let video = dir.path().join("clip.mp4");
        write_video(&video);
        app.dispatch(AppAction::Import {
            paths: vec![video],
            place_at: None,
        });
        let reading = app.with_state(rows);
        assert!(matches!(
            reading[..],
            [Row {
                key: Key::Reading(_),
                ..
            }]
        ));

        app.wait_for("the question", |s| {
            s.pending_imports().is_some_and(|p| p.can_link)
        });
        let row = app.with_state(rows).remove(0);
        assert_eq!(row.icon, "video-x-generic-symbolic");
        assert_eq!(row.name, "clip.mp4");
        assert_eq!(row.length, "0:02");
        assert_eq!(row.badge, Some(("not copied yet".to_owned(), "info")));

        app.dispatch(AppAction::ChooseImportMode {
            mode: ImportMode::Copy,
            remember: false,
        });
        app.wait_for("the copy", |s| rows(s).iter().all(|r| r.badge.is_none()));
        assert!(app.with_state(|s| s.pending_imports().is_none()));

        // Enter on the row: appended, then appended again behind the first.
        for clips in [2, 4] {
            let action = app.with_state(|s| activate(s, row.key)).unwrap();
            app.dispatch(action);
            app.wait_for("the clip", |s| {
                s.sequence().is_some_and(|q| q.clips.len() == clips)
            });
        }
        let end = app.with_state(|s| s.end());
        assert_eq!(length(end), "0:04");
    }

    #[test]
    fn lengths() {
        let secs = |s| Time::from_seconds(s).unwrap();
        assert_eq!(length(Time::ZERO), "0:00");
        assert_eq!(length(secs(75)), "1:15");
        assert_eq!(length(secs(3723)), "1:02:03");
        assert_eq!(length(Time::MAX).split(':').count(), 3);
    }

    #[test]
    fn badges() {
        assert_eq!(badge(MediaStatus::Ready), None);
        assert_eq!(
            badge(MediaStatus::Copying(0.425)).unwrap().0,
            "copying 42 %"
        );
        assert_eq!(
            badge(MediaStatus::Missing),
            Some(("missing".to_owned(), "error"))
        );
    }
}
