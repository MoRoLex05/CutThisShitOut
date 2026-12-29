//! Project settings, shown while nothing is selected.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cts_core::edit::Command;
use cts_core::file::ImportMode;
use cts_core::model::SequenceSettings;
use cts_core::time::FrameRate;
use gtk::glib;
use gtk::prelude::*;

use super::{dim, title, wrapped};
use crate::app::{App, AppAction, UiUpdate};

const SIZES: [(u32, u32); 6] = [
    (1920, 1080),
    (1080, 1920),
    (1080, 1080),
    (1280, 720),
    (2560, 1440),
    (3840, 2160),
];

const RATES: [(i64, i64); 8] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
];

const MIN_SIDE: u32 = 16;
const MAX_SIDE: u32 = 8192;

/// "29.97 fps", "30 fps".
fn rate_label(rate: FrameRate) -> String {
    let r = rate.as_rational();
    let value = format!("{:.3}", *r.numer() as f64 / *r.denom() as f64);
    let value = value.trim_end_matches('0').trim_end_matches('.');
    format!("{value} fps")
}

/// The standard rates, plus the current one if it is none of them.
fn rates(current: FrameRate) -> Vec<FrameRate> {
    let mut rates: Vec<FrameRate> = RATES
        .iter()
        .filter_map(|&(num, den)| FrameRate::from_fraction(num, den).ok())
        .collect();
    if !rates.contains(&current) {
        rates.push(current);
    }
    rates
}

/// One side of a custom canvas. The encoder needs even numbers.
fn parse_side(text: &str) -> Option<u32> {
    let side: u32 = text.trim().parse().ok()?;
    ((MIN_SIDE..=MAX_SIDE).contains(&side) && side.is_multiple_of(2)).then_some(side)
}

fn settings(app: &App) -> Option<SequenceSettings> {
    app.with_state(|s| s.sequence().map(|sequence| sequence.settings.clone()))
}

/// Runs one undo step, unless nothing would change.
fn change(app: &App, edit: impl FnOnce(&mut SequenceSettings)) {
    let Some(old) = settings(app) else {
        return;
    };
    let mut new = old.clone();
    edit(&mut new);
    if new != old {
        app.dispatch(AppAction::Edit(Command::SetSequenceSettings {
            settings: new,
        }));
    }
}

fn field(name: &str, widget: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
    row.append(&dim(name));
    row.append(widget);
    row
}

fn side_entry(name: &str) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_input_purpose(gtk::InputPurpose::Digits);
    entry.set_width_chars(4);
    entry.set_max_width_chars(4);
    entry.set_max_length(5);
    entry.set_hexpand(true);
    entry.set_tooltip_text(Some(&format!("{name} in pixels (Enter applies)")));
    entry
}

pub fn install(app: &App, parent: &gtk::Box) {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    parent.append(&root);
    root.append(&title("Project"));
    let name = wrapped("");
    root.append(&name);

    let timeline = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let labels: Vec<String> = SIZES
        .iter()
        .map(|(w, h)| format!("{w} × {h}"))
        .chain(["Custom".to_owned()])
        .collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let size = gtk::DropDown::from_strings(&labels);
    timeline.append(&field("Canvas size", &size));

    let width = side_entry("Width");
    let height = side_entry("Height");
    let apply = gtk::Button::with_label("Apply");
    let sides = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    sides.append(&width);
    sides.append(&gtk::Label::new(Some("×")));
    sides.append(&height);
    let error = wrapped(&format!("Use even numbers from {MIN_SIDE} to {MAX_SIDE}."));
    error.add_css_class("warning-text");
    error.set_visible(false);
    let custom = gtk::Box::new(gtk::Orientation::Vertical, 6);
    custom.append(&sides);
    custom.append(&error);
    custom.append(&apply);
    custom.set_visible(false);
    timeline.append(&custom);

    let rate = gtk::DropDown::from_strings(&[]);
    timeline.append(&field("Frame rate", &rate));
    root.append(&timeline);
    let no_timeline = dim("Canvas size and frame rate are set by the first clip.");
    root.append(&no_timeline);

    let import = wrapped("");
    let reset = gtk::Button::with_label("Ask again");
    reset.set_tooltip_text(Some("Forget the remembered choice"));
    let import_box = field("Importing files", &import);
    import_box.append(&reset);
    root.append(&import_box);

    // Set while the widgets are filled from the state, so that this doesn't count as input.
    let filling = Rc::new(Cell::new(false));
    let shown_rates: Rc<RefCell<Vec<FrameRate>>> = Rc::default();
    let shown_size: Rc<Cell<(u32, u32)>> = Rc::default();

    let (this, busy, c) = (app.clone(), Rc::clone(&filling), custom.clone());
    let (w, h) = (width.clone(), height.clone());
    size.connect_selected_notify(move |size| {
        if busy.get() {
            return;
        }
        match SIZES.get(size.selected() as usize) {
            Some(&(width, height)) => {
                c.set_visible(false);
                change(&this, |s| (s.width, s.height) = (width, height));
            }
            None => {
                c.set_visible(true);
                if let Some(s) = settings(&this) {
                    w.set_text(&s.width.to_string());
                    h.set_text(&s.height.to_string());
                }
                w.grab_focus();
            }
        }
    });

    let submit = {
        let (this, w, h, error) = (app.clone(), width.clone(), height.clone(), error.clone());
        Rc::new(move || {
            let sides = (parse_side(&w.text()), parse_side(&h.text()));
            error.set_visible(!matches!(sides, (Some(_), Some(_))));
            if let (Some(width), Some(height)) = sides {
                change(&this, |s| (s.width, s.height) = (width, height));
            }
        })
    };
    for entry in [&width, &height] {
        let submit = Rc::clone(&submit);
        entry.connect_activate(move |_| submit());
        let error = error.clone();
        entry.connect_changed(move |_| error.set_visible(false));
    }
    apply.connect_clicked(move |_| submit());

    let (this, busy, list) = (app.clone(), Rc::clone(&filling), Rc::clone(&shown_rates));
    rate.connect_selected_notify(move |rate| {
        if busy.get() {
            return;
        }
        let chosen = list.borrow().get(rate.selected() as usize).copied();
        if let Some(chosen) = chosen {
            change(&this, |s| s.frame_rate = chosen);
        }
    });

    let this = app.clone();
    reset.connect_clicked(move |_| this.dispatch(AppAction::SetImportMode(None)));

    app.subscribe(
        &[UiUpdate::Project, UiUpdate::Phase, UiUpdate::Settings],
        move |app| {
            let (project_name, mode) = app.with_state(|s| {
                (
                    s.content().map(|p| p.name.clone()).unwrap_or_default(),
                    s.import_mode(),
                )
            });
            name.set_text(&project_name);
            import.set_text(match mode {
                Some(ImportMode::Copy) => "Copy into the project",
                Some(ImportMode::Link) => "Link to the original",
                None => "Ask each time",
            });
            reset.set_visible(mode.is_some());

            let current = settings(app);
            timeline.set_visible(current.is_some());
            no_timeline.set_visible(current.is_none());
            let Some(current) = current else {
                shown_size.set((0, 0));
                return;
            };
            filling.set(true);
            let pixels = (current.width, current.height);
            // Only when it changed: other edits must not overwrite what is being typed.
            if shown_size.replace(pixels) != pixels {
                let index = SIZES.iter().position(|&s| s == pixels);
                size.set_selected(index.unwrap_or(SIZES.len()) as u32);
                width.set_text(&pixels.0.to_string());
                height.set_text(&pixels.1.to_string());
                custom.set_visible(index.is_none());
                error.set_visible(false);
            }
            let list = rates(current.frame_rate);
            if *shown_rates.borrow() != list {
                let labels: Vec<String> = list.iter().map(|&r| rate_label(r)).collect();
                let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
                rate.set_model(Some(&gtk::StringList::new(&labels)));
                shown_rates.replace(list.clone());
            }
            let index = list.iter().position(|&r| r == current.frame_rate);
            rate.set_selected(index.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
            filling.set(false);
        },
    );

    // Hidden while a clip is selected.
    let root = glib::object::ObjectExt::downgrade(&root);
    app.subscribe(
        &[UiUpdate::Selection, UiUpdate::Project, UiUpdate::Phase],
        move |app| {
            if let Some(root) = root.upgrade() {
                root.set_visible(!super::clip::has_selection(app));
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_read_as_usual() {
        let labels: Vec<String> = rates(FrameRate::from_integer(30).unwrap())
            .into_iter()
            .map(rate_label)
            .collect();
        assert_eq!(
            labels,
            [
                "23.976 fps",
                "24 fps",
                "25 fps",
                "29.97 fps",
                "30 fps",
                "50 fps",
                "59.94 fps",
                "60 fps"
            ]
        );
        let odd = FrameRate::from_integer(12).unwrap();
        assert_eq!(rates(odd).last(), Some(&odd));
    }

    #[test]
    fn custom_sides_are_even_and_in_range() {
        assert_eq!(parse_side(" 1920 "), Some(1920));
        assert_eq!(parse_side("16"), Some(16));
        assert_eq!(parse_side("8192"), Some(8192));
        for bad in ["", "0", "15", "1081", "8194", "-2", "1e3", "99999999999"] {
            assert_eq!(parse_side(bad), None, "{bad}");
        }
    }
}
