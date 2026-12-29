//! The selected clip: source name, in/out, duration and mute. Also the `win.mute` action; its shortcut (M) is
//! set with the other editing shortcuts in `actions`.

use std::collections::HashSet;

use cts_core::edit::Command;
use cts_core::id::ClipId;
use cts_core::model::{Clip, ClipContent, Project, Sequence, Timing};
use cts_core::time::Time;
use gtk::gio;
use gtk::prelude::*;

use super::{dim, title, wrapped};
use crate::actions::mute_command;
use crate::app::{App, AppAction, UiUpdate};
use crate::window::Ui;

/// What the selection amounts to. A linked video and audio pair counts as one clip.
#[derive(Debug, PartialEq)]
enum Selected {
    Nothing,
    /// The picture of a pair, else the clip itself.
    One(ClipId),
    Several(usize),
}

fn is_audio(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Audio { .. })
}

fn classify(sequence: &Sequence, selection: &HashSet<ClipId>) -> Selected {
    let mut clips: Vec<&Clip> = selection
        .iter()
        .filter_map(|id| sequence.clips.get(id))
        .collect();
    clips.sort_by_key(|c| (is_audio(c), c.start, c.id));
    let Some(&main) = clips.first() else {
        return Selected::Nothing;
    };
    let one_group =
        clips.len() == 1 || (main.link.is_some() && clips.iter().all(|c| c.link == main.link));
    if !one_group {
        return Selected::Several(clips.len());
    }
    Selected::One(main.id)
}

/// The selection, and what Mute would do with it: the command, and whether it mutes (else it unmutes).
fn current(app: &App) -> (Selected, Option<(Command, bool)>) {
    app.with_state(|s| match s.sequence() {
        Some(sequence) => (
            classify(sequence, &s.selection),
            mute_command(sequence, &s.selection),
        ),
        None => (Selected::Nothing, None),
    })
}

pub(super) fn has_selection(app: &App) -> bool {
    current(app).0 != Selected::Nothing
}

/// "1:02.50", or "1:00:02.50" from an hour on.
fn clock(t: Time) -> String {
    let per_hundredth = Time::TICKS_PER_SECOND / 100;
    let hundredths = t.ticks().max(0).saturating_add(per_hundredth / 2) / per_hundredth;
    let (seconds, rest) = (hundredths / 100, hundredths % 100);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}.{rest:02}")
    } else {
        format!("{minutes}:{seconds:02}.{rest:02}")
    }
}

/// The name shown for a clip, and the rows below it.
fn describe(project: &Project, clip: &Clip) -> (String, Vec<(&'static str, String)>) {
    let (name, still) = match &clip.content {
        ClipContent::Visual { media, .. } | ClipContent::Audio { media, .. } => {
            match project.media.get(media) {
                // No video stream length: a still picture has no in and out points.
                Some(m) => (m.name.clone(), m.probe.duration.is_none()),
                None => ("Unknown file".to_owned(), true),
            }
        }
        ClipContent::Text { text, .. } => (text.content.clone(), true),
    };
    let mut rows = Vec::new();
    if !still {
        match &clip.timing {
            Timing::Freeze { at } => rows.push(("Freeze frame", clock(*at))),
            Timing::Play {
                source_in,
                speed,
                repeat,
            } => {
                let length = match repeat {
                    Some(repeat) => Some(repeat.length),
                    None => clip.duration.mul_rational_floor(speed.rate).ok(),
                };
                rows.push(("In", clock(*source_in)));
                if let Some(out) = length.and_then(|l| source_in.checked_add(l).ok()) {
                    rows.push(("Out", clock(out)));
                }
            }
        }
    }
    rows.push(("Duration", clock(clip.duration)));
    (name, rows)
}

pub fn install(app: &App, ui: &Ui, parent: &gtk::Box) {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    parent.append(&root);
    let heading = title("Clip");
    root.append(&heading);
    let name = wrapped("");
    root.append(&name);
    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(4);
    root.append(&grid);

    let mute = gtk::ToggleButton::with_label("Mute (M)");
    mute.set_action_name(Some("win.mute"));
    root.append(&mute);
    let hint = dim("");
    root.append(&hint);

    let action = gio::SimpleAction::new_stateful("mute", None, &false.to_variant());
    let this = app.clone();
    action.connect_activate(move |_, _| {
        if let Some((command, _)) = current(&this).1 {
            this.dispatch(AppAction::Edit(command));
        }
    });
    ui.window.add_action(&action);

    app.subscribe(
        &[UiUpdate::Selection, UiUpdate::Project, UiUpdate::Phase],
        move |app| {
            let (selected, mute_step) = current(app);
            let has_sound = mute_step.is_some();
            action.set_enabled(has_sound);
            // Muted when the only thing left to do is to unmute.
            let is_muted = matches!(mute_step, Some((_, false)));
            action.set_state(&is_muted.to_variant());
            root.set_visible(selected != Selected::Nothing);
            while let Some(child) = grid.first_child() {
                grid.remove(&child);
            }
            name.set_visible(matches!(selected, Selected::One(_)));
            mute.set_visible(has_sound);
            match selected {
                Selected::Nothing => {}
                Selected::Several(count) => {
                    heading.set_text("Clips");
                    hint.set_text(&format!("{count} clips selected"));
                    hint.set_visible(true);
                }
                Selected::One(main) => {
                    heading.set_text("Clip");
                    hint.set_text("This clip has no sound.");
                    hint.set_visible(!has_sound);
                    let described = app.with_state(|s| {
                        let clip = s.sequence()?.clips.get(&main)?;
                        Some(describe(s.content()?, clip))
                    });
                    let Some((source, rows)) = described else {
                        return;
                    };
                    name.set_text(&source);
                    for (row, (label, value)) in (0..).zip(rows) {
                        let label = gtk::Label::new(Some(label));
                        label.add_css_class("placeholder");
                        label.set_xalign(0.0);
                        let value = gtk::Label::new(Some(&value));
                        value.add_css_class("numeric");
                        value.set_xalign(0.0);
                        grid.attach(&label, 0, row, 1, 1);
                        grid.attach(&value, 1, row, 1, 1);
                    }
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        let seconds = |s: i64| Time::from_seconds(s).unwrap();
        assert_eq!(clock(Time::ZERO), "0:00.00");
        assert_eq!(clock(seconds(62)), "1:02.00");
        assert_eq!(clock(seconds(3661)), "1:01:01.00");
        assert_eq!(
            clock(Time::from_ticks(Time::TICKS_PER_SECOND - 1)),
            "0:01.00"
        );
        assert_eq!(clock(Time::MIN), "0:00.00");
        clock(Time::MAX);
    }

    #[test]
    fn a_linked_pair_is_one_clip() {
        let text = include_str!("../../../../cts-core/tests/fixtures/v1-full.ctso.json");
        let project = Project::from_json_str(text).unwrap();
        let sequence = project.sequences.values().next().unwrap();
        let linked = sequence
            .clips
            .values()
            .find(|c| !is_audio(c) && c.link.is_some())
            .unwrap();
        let pair: HashSet<ClipId> = sequence
            .clips
            .values()
            .filter(|c| c.link == linked.link)
            .map(|c| c.id)
            .collect();
        assert_eq!(classify(sequence, &pair), Selected::One(linked.id));
        let all: HashSet<ClipId> = sequence.clips.keys().copied().collect();
        assert_eq!(classify(sequence, &all), Selected::Several(all.len()));
        assert_eq!(classify(sequence, &HashSet::new()), Selected::Nothing);
        for clip in sequence.clips.values() {
            let (_, rows) = describe(&project, clip);
            assert_eq!(rows.last().map(|r| r.0), Some("Duration"));
        }
    }
}
