//! The export page: presets, size limit and the queue; also the `win.export` action of the toolbar button.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

use cts_core::id::MediaId;
use cts_core::model::{ClipContent, Sequence};
use cts_engine::export::Preset;
use cts_engine::jobs::JobId;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use super::{EXPORT_PAGE, INFO, dim, scrolled, title, wrapped};
use crate::app::{
    App, AppAction, ExportEntry, ExportState, NoticeArea, NoticeLevel, Phase, UiUpdate,
};
use crate::panels::toolbar::EXPORT;
use crate::window::Ui;

fn description(preset: Preset) -> &'static str {
    match preset {
        Preset::Mp4Original => "Same size and frame rate as the project",
        Preset::Mp4_1080p => "Shorter side at most 1080 pixels",
        Preset::MemeGif => "At most 480 pixels and 15 fps, no sound",
    }
}

/// The "Fit under" field: empty is no limit, otherwise a whole number of at least 1.
fn parse_fit(text: &str) -> Result<Option<u32>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse() {
        Ok(mb) if mb >= 1 && text.bytes().all(|b| b.is_ascii_digit()) => Ok(Some(mb)),
        _ => Err(()),
    }
}

/// The media an export of this sequence would see or hear.
fn used_media(sequence: &Sequence, preset: Preset) -> HashSet<MediaId> {
    sequence
        .clips
        .values()
        .filter_map(|clip| match &clip.content {
            ClipContent::Visual { media, .. } => Some(*media),
            ClipContent::Audio { media, mix, .. } if !preset.is_gif() && !mix.muted => Some(*media),
            _ => None,
        })
        .collect()
}

/// Why the export button is off.
fn refusal(app: &App, preset: Preset) -> Option<String> {
    app.with_state(|s| {
        if s.ffmpeg_available == Some(false) {
            return Some("Exporting needs the ffmpeg program, which was not found.".to_owned());
        }
        let Some(sequence) = s.sequence().filter(|q| !q.clips.is_empty()) else {
            return Some("The timeline is empty.".to_owned());
        };
        let used = used_media(sequence, preset);
        let missing: Vec<String> = s
            .missing_media()
            .into_iter()
            .filter(|(id, _)| used.contains(id))
            .map(|(_, name)| name)
            .collect();
        (!missing.is_empty()).then(|| format!("Missing media:\n{}", missing.join("\n")))
    })
}

fn open_folder(app: &App, window: &gtk::ApplicationWindow, file: &Path) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(file)));
    let app = app.clone();
    // Asks the file manager over D-Bus; returns at once.
    launcher.open_containing_folder(Some(window), gio::Cancellable::NONE, move |result| {
        if let Err(err) = result {
            app.dispatch(AppAction::ShowNotice {
                area: NoticeArea::Timeline,
                level: NoticeLevel::Warning,
                text: format!("Can't open the folder: {err}"),
            });
        }
    });
}

/// One entry of the queue on screen.
struct Row {
    id: JobId,
    /// Which [`ExportState`] it was built for.
    state: std::mem::Discriminant<ExportState>,
    root: gtk::Box,
    progress: Option<(gtk::ProgressBar, gtk::Label)>,
}

fn progress_text(entry: &ExportEntry) -> String {
    let percent = (entry.progress.clamp(0.0, 1.0) * 100.0).round();
    match (&entry.state, &entry.status) {
        (ExportState::Waiting, _) => "Waiting".to_owned(),
        (_, Some(status)) => format!("{percent} %, {status}"),
        (_, None) => format!("{percent} %"),
    }
}

fn row(app: &App, window: &gtk::ApplicationWindow, entry: &ExportEntry) -> Row {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
    root.add_css_class("export-entry");
    let preset = wrapped(entry.preset.name());
    preset.add_css_class("heading");
    root.append(&preset);
    let limit = match entry.fit_mb {
        Some(mb) => format!("under {mb} MB"),
        None => "no size limit".to_owned(),
    };
    root.append(&dim(&format!("{}, {limit}", entry.project_name)));

    let mut progress = None;
    match &entry.state {
        ExportState::Waiting | ExportState::Running => {
            let bar = gtk::ProgressBar::new();
            let text = dim(&progress_text(entry));
            root.append(&bar);
            root.append(&text);
            bar.set_fraction(f64::from(entry.progress));
            progress = Some((bar, text));
            let cancel = gtk::Button::with_label("Cancel");
            let (app, id) = (app.clone(), entry.id);
            cancel.connect_clicked(move |_| app.dispatch(AppAction::CancelJob(id)));
            root.append(&cancel);
        }
        ExportState::Done(output) => {
            if let Some(file) = &output.file {
                let name = file.file_name().unwrap_or(file.as_os_str());
                let label = wrapped(&name.to_string_lossy());
                label.set_tooltip_text(Some(&file.to_string_lossy()));
                root.append(&label);
            }
            if let Some(summary) = &output.summary {
                root.append(&dim(summary));
            }
            if let Some(file) = output.file.clone() {
                let open = gtk::Button::with_label("Open folder");
                let (app, window) = (app.clone(), window.clone());
                open.connect_clicked(move |_| open_folder(&app, &window, &file));
                root.append(&open);
            }
        }
        ExportState::Failed(reason) => {
            let label = wrapped(&format!("Failed: {reason}"));
            label.add_css_class("error-text");
            root.append(&label);
        }
        ExportState::Cancelled => root.append(&dim("Cancelled")),
    }
    Row {
        id: entry.id,
        state: std::mem::discriminant(&entry.state),
        root,
        progress,
    }
}

/// Keeps the rows in step with the queue. A row is only built anew when its state changes, so that progress
/// doesn't take the keyboard focus away from Cancel.
fn sync_queue(
    app: &App,
    window: &gtk::ApplicationWindow,
    list: &gtk::Box,
    rows: &mut Vec<Row>,
    entries: &[ExportEntry],
) {
    rows.retain(|row| {
        let keep = entries
            .iter()
            .any(|e| e.id == row.id && std::mem::discriminant(&e.state) == row.state);
        if !keep {
            list.remove(&row.root);
        }
        keep
    });
    for (index, entry) in entries.iter().enumerate() {
        match rows.iter().position(|row| row.id == entry.id) {
            Some(at) => {
                if let Some((bar, text)) = &rows[at].progress {
                    bar.set_fraction(f64::from(entry.progress));
                    text.set_text(&progress_text(entry));
                }
            }
            None => {
                let new = row(app, window, entry);
                let after = index.checked_sub(1).and_then(|i| rows.get(i));
                list.insert_child_after(&new.root, after.map(|r| &r.root));
                rows.insert(index.min(rows.len()), new);
            }
        }
    }
}

pub fn install(app: &App, ui: &Ui, stack: &gtk::Stack) {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
    stack.add_named(&scrolled(&page), Some(EXPORT_PAGE));

    let back = gtk::Button::from_icon_name("window-close-symbolic");
    back.add_css_class("flat");
    back.set_tooltip_text(Some("Close export (Escape)"));
    back.set_valign(gtk::Align::Start);
    let heading = title("Export");
    heading.set_hexpand(true);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    header.append(&heading);
    header.append(&back);
    page.append(&header);

    let chosen = Rc::new(Cell::new(Preset::Mp4Original));
    let cards: Vec<(Preset, gtk::ToggleButton)> = Preset::ALL
        .into_iter()
        .map(|preset| {
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let name = wrapped(preset.name());
            name.add_css_class("heading");
            text.append(&name);
            text.append(&dim(description(preset)));
            let card = gtk::ToggleButton::new();
            card.add_css_class("preset-card");
            card.set_child(Some(&text));
            page.append(&card);
            (preset, card)
        })
        .collect();

    let fit = gtk::Entry::new();
    fit.set_input_purpose(gtk::InputPurpose::Digits);
    fit.set_width_chars(6);
    fit.set_max_width_chars(6);
    fit.set_max_length(7);
    fit.set_hexpand(true);
    fit.set_tooltip_text(Some(
        "Largest file size. Empty means no limit (Enter exports)",
    ));
    let fit_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    fit_row.append(&gtk::Label::new(Some("Fit under")));
    fit_row.append(&fit);
    fit_row.append(&gtk::Label::new(Some("MB")));
    page.append(&fit_row);
    let fit_error = wrapped("Enter a whole number of 1 or more, or leave it empty.");
    fit_error.add_css_class("warning-text");
    page.append(&fit_error);

    let reason = wrapped("");
    reason.add_css_class("warning-text");
    page.append(&reason);

    let start = gtk::Button::with_label("Export");
    start.add_css_class("suggested");
    start.set_tooltip_text(Some("Start the export (Ctrl+E, then Enter)"));
    page.append(&start);
    let folder = app.with_state(|s| s.out_dir().to_string_lossy().into_owned());
    page.append(&dim(&format!("Saved in {folder}")));

    let queue = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let clear = gtk::Button::with_label("Clear finished");
    queue.append(&title("Queue"));
    queue.append(&list);
    queue.append(&clear);
    page.append(&queue);

    let refresh = {
        let (chosen, fit, fit_error) = (Rc::clone(&chosen), fit.clone(), fit_error.clone());
        let (reason, start) = (reason.clone(), start.clone());
        Rc::new(move |app: &App| {
            let valid = parse_fit(&fit.text()).is_ok();
            fit_error.set_visible(!valid);
            let why = refusal(app, chosen.get());
            reason.set_visible(why.is_some());
            reason.set_text(why.as_deref().unwrap_or_default());
            start.set_sensitive(valid && why.is_none());
        })
    };

    let first = cards[0].1.clone();
    for (preset, card) in &cards {
        card.set_group((card != &first).then_some(&first));
        let (preset, app, chosen, refresh) = (
            *preset,
            app.clone(),
            Rc::clone(&chosen),
            Rc::clone(&refresh),
        );
        card.connect_toggled(move |card| {
            if card.is_active() {
                chosen.set(preset);
                refresh(&app);
            }
        });
    }
    first.set_active(true);

    let submit = {
        let (app, chosen, fit) = (app.clone(), Rc::clone(&chosen), fit.clone());
        Rc::new(move || {
            let preset = chosen.get();
            if let Ok(fit_mb) = parse_fit(&fit.text())
                && refusal(&app, preset).is_none()
            {
                app.dispatch(AppAction::Export { preset, fit_mb });
            }
        })
    };
    let on_click = Rc::clone(&submit);
    start.connect_clicked(move |_| on_click());
    fit.connect_activate(move |_| submit());
    let (this, on_change) = (app.clone(), Rc::clone(&refresh));
    fit.connect_changed(move |_| on_change(&this));

    let this = app.clone();
    clear.connect_clicked(move |_| this.dispatch(AppAction::ClearFinishedExports));

    let close = {
        let stack = stack.clone();
        Rc::new(move || stack.set_visible_child_name(INFO))
    };
    let on_back = Rc::clone(&close);
    back.connect_clicked(move |_| on_back());
    let keys = gtk::EventControllerKey::new();
    let on_escape = Rc::clone(&close);
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            on_escape();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    page.add_controller(keys);

    let action = gio::SimpleAction::new(EXPORT.action, None);
    let (shown, button, card) = (stack.clone(), start.clone(), first.clone());
    action.connect_activate(move |_, _| {
        shown.set_visible_child_name(EXPORT_PAGE);
        if !button.grab_focus() {
            card.grab_focus();
        }
    });
    ui.window.add_action(&action);
    ui.gtk_app
        .set_accels_for_action(&format!("win.{}", EXPORT.action), &[EXPORT.accel]);

    let on_state = Rc::clone(&refresh);
    app.subscribe(
        &[UiUpdate::Tools, UiUpdate::MediaStatus, UiUpdate::Project],
        move |app| on_state(app),
    );

    let shown_fit: Cell<Option<Option<u32>>> = Cell::new(None);
    let entry = fit.clone();
    app.subscribe(&[UiUpdate::Settings, UiUpdate::Phase], move |app| {
        let (open, stored) = app.with_state(|s| (s.phase() == Phase::Open, s.fit_mb()));
        action.set_enabled(open);
        if !open {
            close();
            shown_fit.set(None);
            return;
        }
        // Only when the stored value changed, not over what is being typed.
        if shown_fit.replace(Some(stored)) != Some(stored) {
            entry.set_text(&stored.map(|mb| mb.to_string()).unwrap_or_default());
        }
        refresh(app);
    });

    let rows: RefCell<Vec<Row>> = RefCell::default();
    let window = ui.window.clone();
    app.subscribe(&[UiUpdate::Exports], move |app| {
        let entries = app.with_state(|s| s.exports.clone());
        sync_queue(app, &window, &list, &mut rows.borrow_mut(), &entries);
        queue.set_visible(!entries.is_empty());
        clear.set_visible(entries.iter().any(ExportEntry::is_finished));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_field() {
        assert_eq!(parse_fit(""), Ok(None));
        assert_eq!(parse_fit("  "), Ok(None));
        assert_eq!(parse_fit("1"), Ok(Some(1)));
        assert_eq!(parse_fit(" 25 "), Ok(Some(25)));
        for bad in ["0", "-1", "+5", "2.5", "8 MB", "99999999999"] {
            assert_eq!(parse_fit(bad), Err(()), "{bad}");
        }
    }
}
