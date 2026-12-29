//! The questions above the timeline: the project file changed outside the app, saving failed on closing, and
//! quitting while an export runs or the outside change is undecided.

use cts_core::autosave::ExternalChange;
use gtk::prelude::*;

use crate::app::{App, AppAction, AppState, UiUpdate};
use crate::widgets::inline_bar::InlineBar;
use crate::window::Ui;

pub fn install(app: &App, ui: &Ui) {
    install_outside(app, ui);
    install_close_error(app, ui);
    install_quitting(app, ui);
}

/// A bar that has to be answered, hidden until needed. Buttons get Alt mnemonics from their labels.
fn question(app: &App, ui: &Ui, text: &str, answers: &[(&str, AppAction)]) -> InlineBar {
    let mut bar = InlineBar::new(text).without_close();
    for (label, action) in answers {
        let (app, action) = (app.clone(), action.clone());
        bar = bar.button(label, move || app.dispatch(action.clone()));
    }
    for index in 0..answers.len() {
        if let Some(button) = bar.button_at(index) {
            button.set_use_underline(true);
        }
    }
    bar.widget().add_css_class("warning");
    bar.dismiss();
    ui.timeline_bars.append(bar.widget());
    bar
}

fn set_shown(bar: &InlineBar, shown: bool) {
    if shown {
        bar.show();
    } else {
        bar.dismiss();
    }
}

fn outside_text(change: &ExternalChange) -> &'static str {
    match change {
        ExternalChange::Changed(_) => "project.ctso.json was changed outside CutThisShitOut.",
        ExternalChange::Missing => "project.ctso.json was deleted or moved outside CutThisShitOut.",
    }
}

fn install_outside(app: &App, ui: &Ui) {
    let bar = question(
        app,
        ui,
        "",
        &[
            ("_Reload", AppAction::ReloadFromDisk),
            ("_Keep mine", AppAction::KeepMine),
        ],
    );
    app.subscribe(&[UiUpdate::ExternalChange], move |app| {
        let change = app.with_state(|s| s.external_change);
        if let Some(change) = &change {
            bar.set_message(outside_text(change));
            // There is nothing to reload from a deleted file.
            if let Some(reload) = bar.button_at(0) {
                reload.set_sensitive(matches!(change, ExternalChange::Changed(_)));
            }
        }
        set_shown(&bar, change.is_some());
    });
}

fn install_close_error(app: &App, ui: &Ui) {
    let bar = question(
        app,
        ui,
        "",
        &[
            ("_Try again", AppAction::CloseProject),
            ("Close _anyway", AppAction::CloseAnyway),
            ("_Stay open", AppAction::StayOpen),
        ],
    );
    app.subscribe(&[UiUpdate::Phase], move |app| {
        let error = app.with_state(|s| s.close_error.clone());
        if let Some(error) = &error {
            bar.set_message(&format!(
                "Can't save the project: {error}. Closing anyway loses the changes that aren't saved."
            ));
        }
        set_shown(&bar, error.is_some());
    });
}

fn exports_running(state: &AppState) -> usize {
    state.exports.iter().filter(|e| !e.is_finished()).count()
}

/// The question before quitting and the label of its first button.
fn quit_question(exports: usize, outside: bool) -> (String, &'static str) {
    let mut reasons = Vec::new();
    match exports {
        0 => {}
        1 => reasons.push("An export is still running."),
        _ => reasons.push("Exports are still running or waiting."),
    }
    if outside {
        reasons.push(
            "The project file was changed or deleted outside CutThisShitOut. If you quit now, it stays that way \
             and your version goes to backups/.",
        );
    }
    let quit = match exports {
        0 => "_Quit anyway",
        1 => "_Quit and cancel it",
        _ => "_Quit and cancel them",
    };
    (reasons.join(" "), quit)
}

fn install_quitting(app: &App, ui: &Ui) {
    let bar = question(
        app,
        ui,
        "",
        &[
            ("_Quit and cancel it", AppAction::QuitAnyway),
            ("_Keep working", AppAction::KeepWorking),
        ],
    );
    app.subscribe(&[UiUpdate::Exports, UiUpdate::ExternalChange], move |app| {
        let (blocked, exports, outside) = app.with_state(|s| {
            (
                s.quit_blocked,
                exports_running(s),
                s.external_change.is_some(),
            )
        });
        let (text, quit) = quit_question(exports, outside);
        bar.set_message(&text);
        if let Some(button) = bar.button_at(0) {
            button.set_label(quit);
        }
        set_shown(&bar, blocked);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quit_question_names_every_reason() {
        let (text, quit) = quit_question(1, false);
        assert_eq!(
            (text.as_str(), quit),
            ("An export is still running.", "_Quit and cancel it")
        );
        let (text, quit) = quit_question(0, true);
        assert!(text.contains("backups/") && !text.contains("xport"));
        assert_eq!(quit, "_Quit anyway");
        let (text, _) = quit_question(2, true);
        assert!(text.contains("Exports") && text.contains("backups/"));
    }
}
