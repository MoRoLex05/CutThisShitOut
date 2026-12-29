//! Selecting clips with the mouse. A click on the picture of a linked pair selects both, a click on its sound
//! only the sound. Shift or Ctrl adds. A click beside the clips selects nothing.
//!
//! Vanished clips are dropped from the selection by the app state.

use std::collections::HashSet;

use cts_core::id::ClipId;
use cts_core::model::Sequence;
use gtk::gdk;
use gtk::prelude::*;

use super::{is_audio, link_members};
use crate::app::{App, AppAction};
use crate::timeline::hit::Hit;
use crate::window::Ui;

/// The selection after a click on `clip`.
pub(super) fn click(
    sequence: &Sequence,
    current: &HashSet<ClipId>,
    clip: ClipId,
    additive: bool,
) -> Vec<ClipId> {
    let group = match sequence.clips.get(&clip) {
        Some(c) if is_audio(c) => vec![clip],
        Some(c) => link_members(sequence, c),
        None => Vec::new(),
    };
    if !additive {
        return group;
    }
    let mut all: Vec<ClipId> = current.iter().copied().collect();
    all.extend(group.into_iter().filter(|id| !current.contains(id)));
    all
}

fn is_additive(modifiers: gdk::ModifierType) -> bool {
    modifiers.intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK)
}

pub fn install(app: &App, ui: &Ui) {
    let on_click = app.clone();
    ui.timeline.connect_clip_clicked(move |_, clip, modifiers| {
        let selection = on_click.with_state(|s| {
            let sequence = s.sequence()?;
            Some(click(sequence, &s.selection, clip, is_additive(modifiers)))
        });
        if let Some(selection) = selection {
            on_click.dispatch(AppAction::Select(selection));
        }
    });

    let beside = gtk::GestureClick::new();
    let app = app.clone();
    let timeline = ui.timeline.clone();
    beside.connect_pressed(move |gesture, _, x, y| {
        let empty = matches!(timeline.hit_at(x, y), Hit::Gap { .. } | Hit::Empty { .. });
        if empty && !is_additive(gesture.current_event_state()) {
            app.dispatch(AppAction::Select(Vec::new()));
        }
    });
    ui.timeline.add_controller(beside);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::sample::sample_project;

    #[test]
    fn picture_selects_the_pair_and_sound_only_itself() {
        let project = sample_project(2);
        let sequence = project.sequences.values().next().unwrap();
        let id = ClipId::from_u64;
        let pick = |current: &[u64], clip, additive| {
            let current = current.iter().map(|&n| id(n)).collect();
            let mut picked = click(sequence, &current, id(clip), additive);
            picked.sort();
            picked
        };
        assert_eq!(pick(&[3], 1, false), [id(1), id(2)]);
        assert_eq!(pick(&[1, 2], 2, false), [id(2)]);
        assert_eq!(pick(&[2], 3, true), [id(2), id(3), id(4)]);
        assert_eq!(pick(&[1, 2], 1, true), [id(1), id(2)]);
        assert_eq!(pick(&[1], 99, false), []);
    }
}
