//! The window's editing actions, which the toolbar buttons, shortcuts and context menus trigger.
//!
//! What each action would do is worked out by the plain functions here; a button is greyed out when there is
//! nothing to do.

mod context_menus;
mod selection;
mod shortcuts;

use std::collections::HashSet;

use cts_core::edit::Command;
use cts_core::id::ClipId;
use cts_core::model::{Clip, ClipContent, Sequence};
use cts_core::time::Time;
use gtk::gio;
use gtk::prelude::*;

use crate::app::{App, AppAction, AppState, NoticeArea, NoticeLevel, Phase, UiUpdate};
use crate::panels::toolbar;
use crate::window::Ui;

fn is_audio(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Audio { .. })
}

/// The clip and its link partners.
fn link_members(sequence: &Sequence, clip: &Clip) -> Vec<ClipId> {
    clip.link
        .map_or_else(|| vec![clip.id], |link| sequence.link_group(link))
}

/// The selected clips that exist, picture first, then by start: a fixed order for the functions below.
fn selected<'a>(sequence: &'a Sequence, selection: &HashSet<ClipId>) -> Vec<&'a Clip> {
    let mut clips: Vec<&Clip> = selection
        .iter()
        .filter_map(|id| sequence.clips.get(id))
        .collect();
    clips.sort_by_key(|c| (is_audio(c), c.start, c.id));
    clips
}

/// Strictly inside: a cut at an edge would do nothing.
fn under(clip: &Clip, at: Time) -> bool {
    at > clip.start && at.ticks() < clip.start.ticks().saturating_add(clip.duration.ticks())
}

/// What "Split at playhead" cuts: the selected clip under the playhead, else the clip under it (top video track
/// first, then the audio tracks).
fn split_target(sequence: &Sequence, selection: &HashSet<ClipId>, at: Time) -> Option<ClipId> {
    let picked = selected(sequence, selection)
        .into_iter()
        .find(|c| under(c, at));
    if let Some(clip) = picked {
        return Some(clip.id);
    }
    let tracks = sequence
        .video_tracks
        .iter()
        .rev()
        .chain(&sequence.audio_tracks);
    tracks
        .flat_map(|track| sequence.clips_on(track.id))
        .find(|c| under(c, at))
        .map(|c| c.id)
}

fn delete_command(sequence: &Sequence, selection: &HashSet<ClipId>) -> Option<Command> {
    let clips: Vec<ClipId> = selected(sequence, selection).iter().map(|c| c.id).collect();
    (!clips.is_empty()).then_some(Command::Delete { clips })
}

/// One command, or several as one undo step.
fn one_or_group(label: &str, mut commands: Vec<Command>) -> Option<Command> {
    match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(Command::Group {
            label: label.to_owned(),
            commands,
        }),
    }
}

/// Unlinks every selected clip that has a partner.
fn detach_command(sequence: &Sequence, selection: &HashSet<ClipId>) -> Option<Command> {
    let mut done = HashSet::new();
    let mut commands = Vec::new();
    for clip in selected(sequence, selection) {
        let members = link_members(sequence, clip);
        if members.len() > 1 && !done.contains(&clip.id) {
            done.extend(members);
            commands.push(Command::DetachAudio { clip: clip.id });
        }
    }
    one_or_group("Detach audio", commands)
}

/// Mutes the sound of the selection, or unmutes it if all of it is muted already. The flag says which.
pub(crate) fn mute_command(
    sequence: &Sequence,
    selection: &HashSet<ClipId>,
) -> Option<(Command, bool)> {
    // The audio clips that are meant: the clip itself, or the audio linked to a picture.
    let mut targets: Vec<ClipId> = Vec::new();
    for clip in selected(sequence, selection) {
        let ids = if is_audio(clip) {
            vec![clip.id]
        } else {
            link_members(sequence, clip)
        };
        for id in ids {
            if sequence.clips.get(&id).is_some_and(is_audio) && !targets.contains(&id) {
                targets.push(id);
            }
        }
    }
    let is_muted = |id: &ClipId| matches!(&sequence.clips[id].content, ClipContent::Audio { mix, .. } if mix.muted);
    let muted = !targets.iter().all(is_muted);
    let commands = targets
        .into_iter()
        .map(|clip| Command::SetMuted { clip, muted })
        .collect();
    let label = if muted { "Mute" } else { "Unmute" };
    one_or_group(label, commands).map(|command| (command, muted))
}

/// The action for "Split at playhead", or a hint why there is none.
fn split_action(state: &AppState) -> AppAction {
    let at = state.position();
    let target = state
        .sequence()
        .and_then(|s| split_target(s, &state.selection, at));
    match target {
        Some(clip) => AppAction::Edit(Command::Split { clip, at }),
        None => AppAction::ShowNotice {
            area: NoticeArea::Timeline,
            level: NoticeLevel::Info,
            text: "Move the playhead inside a clip to split it".to_owned(),
        },
    }
}

fn edit_action(state: &AppState, name: &str) -> Option<AppAction> {
    if state.phase() != Phase::Open {
        return None;
    }
    let sequence = state.sequence();
    let selection = &state.selection;
    match name {
        "split" => sequence
            .is_some_and(|s| !s.clips.is_empty())
            .then(|| split_action(state)),
        "delete" => delete_command(sequence?, selection).map(AppAction::Edit),
        "detach-audio" => detach_command(sequence?, selection).map(AppAction::Edit),
        "undo" => state.can_undo().then_some(AppAction::Undo),
        "redo" => state.can_redo().then_some(AppAction::Redo),
        _ => None,
    }
}

/// `win.mute` is registered by the right panel, which has the toggle for it; its shortcut is in `shortcuts`.
const ACTIONS: [&str; 5] = ["split", "delete", "detach-audio", "undo", "redo"];

/// "Undo Split clip (Ctrl+Z)"
fn history_tooltip(verb: &str, label: Option<&str>, accel: &str) -> String {
    let what = label.map_or_else(|| verb.to_owned(), |label| format!("{verb} {label}"));
    match gtk::accelerator_parse(accel) {
        Some((key, mods)) => format!("{what} ({})", gtk::accelerator_get_label(key, mods)),
        None => what,
    }
}

/// The toolbar button of an action.
fn toolbar_button(bar: &gtk::Box, action: &str) -> Option<gtk::Button> {
    let name = format!("win.{action}");
    let mut child = bar.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(button) = widget.downcast::<gtk::Button>()
            && button.action_name().as_deref() == Some(name.as_str())
        {
            return Some(button);
        }
    }
    None
}

pub fn install(app: &App, ui: &Ui) {
    let actions = ACTIONS.map(|name| {
        let action = gio::SimpleAction::new(name, None);
        action.set_enabled(false);
        let app = app.clone();
        action.connect_activate(move |_, _| {
            if let Some(edit) = app.with_state(|s| edit_action(s, name)) {
                app.dispatch(edit);
            }
        });
        ui.window.add_action(&action);
        action
    });
    let bar = ui.toolbar.clone();
    app.subscribe(
        &[UiUpdate::Project, UiUpdate::Selection, UiUpdate::Phase],
        move |app| {
            let (enabled, undo, redo) = app.with_state(|s| {
                (
                    ACTIONS.map(|name| edit_action(s, name).is_some()),
                    s.undo_label().map(str::to_owned),
                    s.redo_label().map(str::to_owned),
                )
            });
            for (action, enabled) in actions.iter().zip(enabled) {
                action.set_enabled(enabled);
            }
            for (name, verb, label) in [("undo", "Undo", undo), ("redo", "Redo", redo)] {
                let entry = toolbar::EDIT_ENTRIES.iter().find(|e| e.action == name);
                if let (Some(button), Some(entry)) = (toolbar_button(&bar, name), entry) {
                    let text = history_tooltip(verb, label.as_deref(), entry.accel);
                    button.set_tooltip_text(Some(&text));
                }
            }
        },
    );

    let snap = gio::SimpleAction::new_stateful(toolbar::SNAP.action, None, &true.to_variant());
    let toggler = app.clone();
    snap.connect_activate(move |_, _| {
        let on = toggler.with_state(|s| s.snapping);
        toggler.dispatch(AppAction::SetSnapping(!on));
    });
    ui.window.add_action(&snap);
    app.subscribe(&[UiUpdate::Settings], move |app| {
        snap.set_state(&app.with_state(|s| s.snapping).to_variant());
    });

    shortcuts::install(app, ui);
    context_menus::install(app, ui);
    selection::install(app, ui);
}

#[cfg(test)]
mod tests {
    use cts_core::id::ClipId;

    use super::*;
    use crate::app::testing::app_with;
    use crate::timeline::sample::sample_project;

    fn id(n: u64) -> ClipId {
        ClipId::from_u64(n)
    }

    fn seconds(s: i64) -> Time {
        Time::from_seconds(s).unwrap()
    }

    fn set(ids: &[u64]) -> HashSet<ClipId> {
        ids.iter().map(|&n| id(n)).collect()
    }

    // sample_project(3): pairs (1,2) 0-2 s, (3,4) 2-5 s, (5,6) 5-9 s; odd ids are video. Pair 2's audio is
    // muted.

    #[test]
    fn split_takes_the_selected_clip_under_the_playhead_else_the_one_under_it() {
        let project = sample_project(3);
        let sequence = project.sequences.values().next().unwrap();
        let split = |sel: &[u64], at| split_target(sequence, &set(sel), at);
        assert_eq!(split(&[], seconds(1)), Some(id(1)), "picture first");
        assert_eq!(split(&[2], seconds(1)), Some(id(2)));
        assert_eq!(split(&[2], seconds(3)), Some(id(3)), "selection elsewhere");
        assert_eq!(split(&[], seconds(2)), None, "on a cut");
        assert_eq!(split(&[], seconds(20)), None);
    }

    #[test]
    fn mute_toggles_the_sound_of_the_selection() {
        let project = sample_project(3);
        let sequence = project.sequences.values().next().unwrap();
        let mute = |sel: &[u64]| mute_command(sequence, &set(sel));
        let one = |clip, muted| {
            Some((
                Command::SetMuted {
                    clip: id(clip),
                    muted,
                },
                muted,
            ))
        };
        assert_eq!(mute(&[1, 2]), one(2, true));
        assert_eq!(mute(&[3]), one(4, false), "the muted sound of a picture");
        assert!(matches!(
            mute(&[1, 2, 3, 4]),
            Some((Command::Group { .. }, true))
        ));
        assert_eq!(mute(&[]), None);
    }

    #[test]
    fn delete_of_audio_removes_only_the_audio_and_the_selection_follows_edits() {
        let (_dir, app) = app_with(&sample_project(3));
        let act = |name: &str| {
            let action = app.with_state(|s| edit_action(s, name)).expect("enabled");
            app.dispatch(action);
        };
        let has = |n| app.with_state(|s| s.sequence().unwrap().clips.contains_key(&id(n)));

        assert!(app.with_state(|s| edit_action(s, "delete")).is_none());
        app.dispatch(AppAction::Select(vec![id(2)]));
        act("delete");
        assert!(has(1) && !has(2));
        assert!(app.with_state(|s| s.selection.is_empty()), "vanished");
        act("undo");
        assert!(has(2));

        app.dispatch(AppAction::Select(vec![id(1), id(2)]));
        act("delete");
        assert!(!has(1) && !has(2));
        act("undo");

        app.dispatch(AppAction::Select(vec![id(3), id(4)]));
        app.dispatch(AppAction::Seek(seconds(3)));
        act("split");
        let parts = app.with_state(|s| s.selection.clone());
        assert_eq!(parts.len(), 2, "the new right halves");
        assert!(!parts.contains(&id(3)));
        act("undo");
        assert!(app.with_state(|s| s.selection.is_empty()));
        act("redo");

        app.dispatch(AppAction::Select(vec![id(5), id(6)]));
        act("detach-audio");
        assert_eq!(app.with_state(|s| s.selection.clone()), set(&[6]));
        assert!(app.with_state(|s| edit_action(s, "detach-audio")).is_none());
    }
}
