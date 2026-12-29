//! Right-click menus of clips and gaps: one popover, no submenus. Also on the Menu key or Shift+F10, for the
//! selected clip, or the gap or clip at the playhead.

use cts_core::edit::Command;
use cts_core::id::{ClipId, TrackId};
use cts_core::model::Sequence;
use cts_core::time::{Time, TimeRange};
use gtk::prelude::*;
use gtk::{gdk, gio};

use super::{delete_command, detach_command, mute_command, selection, shortcuts, under};
use crate::app::{App, AppAction, AppState, Phase};
use crate::panels::toolbar;
use crate::timeline::Timeline;
use crate::timeline::hit::{Hit, Lanes};
use crate::window::Ui;

/// One row of a menu.
struct Item {
    label: &'static str,
    /// GTK accelerator, or empty.
    accel: &'static str,
    /// `None`: greyed out.
    action: Option<AppAction>,
}

fn accel_of(action: &str) -> &'static str {
    toolbar::EDIT_ENTRIES
        .iter()
        .find(|e| e.action == action)
        .map_or("", |e| e.accel)
}

/// The menu of `clip`, which is part of the selection by now.
fn clip_items(state: &AppState, clip: ClipId) -> Vec<Item> {
    let Some(sequence) = state.sequence() else {
        return Vec::new();
    };
    let at = state.position();
    // The clicked clip, not another one that happens to be under the playhead.
    let split = sequence
        .clips
        .get(&clip)
        .filter(|c| under(c, at))
        .map(|_| Command::Split { clip, at });
    let mute = mute_command(sequence, &state.selection);
    let unmute = mute.as_ref().is_some_and(|(_, muted)| !muted);
    let item = |label, accel, command: Option<Command>| Item {
        label,
        accel,
        action: command.map(AppAction::Edit),
    };
    vec![
        item("Split at playhead", accel_of("split"), split),
        item(
            "Delete",
            accel_of("delete"),
            delete_command(sequence, &state.selection),
        ),
        item(
            "Detach audio",
            accel_of("detach-audio"),
            detach_command(sequence, &state.selection),
        ),
        item(
            if unmute { "Unmute" } else { "Mute" },
            shortcuts::MUTE,
            mute.map(|(command, _)| command),
        ),
    ]
}

fn gap_items(track: TrackId, range: TimeRange) -> Vec<Item> {
    let item = |label, command| Item {
        label,
        accel: "",
        action: Some(AppAction::Edit(command)),
    };
    vec![
        item(
            "Delete gap",
            Command::CloseGap {
                track,
                at: range.start,
            },
        ),
        item("Close all gaps on track", Command::CloseAllGaps { track }),
    ]
}

/// What a menu belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Clip(ClipId),
    Gap(TrackId, TimeRange),
}

/// What the keyboard opens the menu for: the selected clip, else the gap, else the clip at the playhead.
fn keyboard_target(sequence: &Sequence, state: &AppState, at: Time) -> Option<Target> {
    let mut selected = super::selected(sequence, &state.selection).into_iter();
    if let Some(clip) = selected.next() {
        return Some(Target::Clip(clip.id));
    }
    let tracks = || {
        let video = sequence.video_tracks.iter().rev();
        video.chain(&sequence.audio_tracks)
    };
    let gap = tracks().find_map(|t| {
        let gap = sequence.gaps(t.id).into_iter().find(|g| g.contains(at))?;
        Some(Target::Gap(t.id, gap))
    });
    gap.or_else(|| {
        tracks()
            .find_map(|t| sequence.clip_at(t.id, at))
            .map(|c| Target::Clip(c.id))
    })
}

/// The playhead may have moved on since the menu was opened.
fn at_click(app: &App, action: AppAction) -> AppAction {
    match action {
        AppAction::Edit(Command::Split { clip, .. }) => AppAction::Edit(Command::Split {
            clip,
            at: app.with_state(|s| s.position()),
        }),
        other => other,
    }
}

fn shortcut_text(accel: &str) -> String {
    gtk::accelerator_parse(accel).map_or_else(String::new, |(key, mods)| {
        gtk::accelerator_get_label(key, mods).to_string()
    })
}

fn popover_with(app: &App, items: Vec<Item>) -> gtk::Popover {
    let popover = gtk::Popover::new();
    popover.add_css_class("context-menu");
    popover.set_has_arrow(false);
    popover.set_halign(gtk::Align::Start);
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 2);
    for item in items {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 24);
        let label = gtk::Label::new(Some(item.label));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        content.append(&label);
        let shortcut = gtk::Label::new(Some(&shortcut_text(item.accel)));
        shortcut.add_css_class("placeholder");
        content.append(&shortcut);
        let button = gtk::Button::new();
        button.set_child(Some(&content));
        button.add_css_class("flat");
        button.set_sensitive(item.action.is_some());
        let app = app.clone();
        // Weak: the button is inside the popover, so a strong handle would keep it alive for ever.
        let popover = popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
            if let Some(action) = item.action.clone() {
                app.dispatch(at_click(&app, action));
            }
        });
        rows.append(&button);
    }
    popover.set_child(Some(&rows));
    popover
}

/// Selects the clip if it isn't yet, then shows the target's menu at `(x, y)`.
fn open(app: &App, timeline: &Timeline, target: Target, x: f64, y: f64) {
    if app.with_state(|s| s.phase()) != Phase::Open {
        return;
    }
    if let Target::Clip(clip) = target {
        let select = app.with_state(|s| {
            let sequence = s.sequence()?;
            (!s.selection.contains(&clip))
                .then(|| selection::click(sequence, &s.selection, clip, false))
        });
        if let Some(select) = select {
            app.dispatch(AppAction::Select(select));
        }
    }
    let items = match target {
        Target::Clip(clip) => app.with_state(|s| clip_items(s, clip)),
        Target::Gap(track, range) => gap_items(track, range),
    };
    if items.is_empty() {
        return;
    }
    let popover = popover_with(app, items);
    popover.set_parent(timeline);
    let at = gdk::Rectangle::new(x as i32, y as i32, 1, 1);
    popover.set_pointing_to(Some(&at));
    popover.connect_closed(|popover| {
        // Not from inside its own signal.
        let popover = popover.clone();
        gtk::glib::idle_add_local_once(move || popover.unparent());
    });
    popover.popup();
}

pub fn install(app: &App, ui: &Ui) {
    let right_click = gtk::GestureClick::builder()
        .button(gdk::BUTTON_SECONDARY)
        .build();
    let (on_click, timeline) = (app.clone(), ui.timeline.clone());
    right_click.connect_pressed(move |_, _, x, y| {
        let target = match timeline.hit_at(x, y) {
            Hit::ClipBody { clip, .. } | Hit::ClipEdge { clip, .. } => Target::Clip(clip),
            Hit::Gap { track, range } => Target::Gap(track, range),
            _ => return,
        };
        open(&on_click, &timeline, target, x, y);
    });
    ui.timeline.add_controller(right_click);

    let menu = gio::SimpleAction::new("context-menu", None);
    let (app, timeline) = (app.clone(), ui.timeline.clone());
    menu.connect_activate(move |_, _| {
        let found = app.with_state(|s| {
            let at = s.position();
            let target = keyboard_target(s.sequence()?, s, at)?;
            let lanes = Lanes::from_project(s.content()?);
            let (track, time) = match target {
                Target::Clip(clip) => {
                    let clip = &s.sequence()?.clips[&clip];
                    (clip.track, clip.start)
                }
                Target::Gap(track, range) => (track, range.start),
            };
            let lane = lanes.lanes.iter().find(|l| l.track == Some(track))?;
            Some((target, time, lane.y + lane.height / 2.0))
        });
        if let Some((target, time, y)) = found {
            let view = timeline.view();
            let x = view.time_to_x(time).clamp(
                view.time_to_x(view.scroll),
                f64::from(timeline.width().max(1)),
            );
            open(&app, &timeline, target, x + 8.0, y);
        }
    });
    ui.window.add_action(&menu);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::app_with;
    use crate::timeline::sample::sample_project;

    fn labels(items: &[Item]) -> Vec<(&'static str, bool)> {
        items
            .iter()
            .map(|i| (i.label, i.action.is_some()))
            .collect()
    }

    #[test]
    fn clip_menu_offers_what_applies() {
        let (_dir, app) = app_with(&sample_project(3));
        let id = ClipId::from_u64;
        app.dispatch(AppAction::Seek(Time::from_seconds(1).unwrap()));
        app.dispatch(AppAction::Select(vec![id(4)]));
        let items = app.with_state(|s| clip_items(s, id(4)));
        assert_eq!(
            labels(&items),
            [
                ("Split at playhead", false),
                ("Delete", true),
                ("Detach audio", true),
                ("Unmute", true),
            ]
        );
        app.dispatch(AppAction::Select(vec![id(1), id(2)]));
        let items = app.with_state(|s| clip_items(s, id(1)));
        assert!(items[0].action.is_some());
        assert_eq!(items[3].label, "Mute");
    }

    #[test]
    fn keyboard_menu_goes_to_the_selection_then_the_gap() {
        // Three pairs, a second's gap, then another pair: gap at 9 to 10 s.
        let (_dir, app) = app_with(&sample_project(4));
        let at = |s| Time::from_seconds(s).unwrap();
        let target = |time| app.with_state(|s| keyboard_target(s.sequence().unwrap(), s, time));
        assert!(matches!(target(at(9)), Some(Target::Gap(..))));
        assert_eq!(target(at(1)), Some(Target::Clip(ClipId::from_u64(1))));
        app.dispatch(AppAction::Select(vec![ClipId::from_u64(2)]));
        assert_eq!(target(at(9)), Some(Target::Clip(ClipId::from_u64(2))));
    }

    #[test]
    fn split_takes_the_playhead_when_clicked() {
        let (_dir, app) = app_with(&sample_project(3));
        let at = |s| Time::from_seconds(s).unwrap();
        let clip = ClipId::from_u64(1);
        let split = |at| AppAction::Edit(Command::Split { clip, at });
        app.dispatch(AppAction::Select(vec![clip]));
        app.dispatch(AppAction::Seek(Time::from_ticks(at(1).ticks() / 2)));
        let items = app.with_state(|s| clip_items(s, clip));
        app.dispatch(AppAction::Seek(at(1)));
        let action = items[0].action.clone().unwrap();
        assert_ne!(action, split(at(1)));
        assert_eq!(at_click(&app, action), split(at(1)));
        assert_eq!(at_click(&app, AppAction::Undo), AppAction::Undo);
    }

    /// Menus and message bars are made again and again, so they must not keep themselves alive.
    #[test]
    #[ignore = "needs a Wayland display"]
    fn menus_and_bars_are_freed() {
        gtk::init().expect("a display");
        let (_dir, app) = crate::app::testing::recorder();
        let parent = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let item = Item {
            label: "x",
            accel: "",
            action: None,
        };
        let popover = popover_with(&app, vec![item]);
        popover.set_parent(&parent);
        let weak = popover.downgrade();
        popover.unparent();
        drop(popover);
        assert!(weak.upgrade().is_none(), "the menu is still there");

        let bar = crate::widgets::inline_bar::InlineBar::new("x");
        let weak = bar.widget().downgrade();
        drop(bar);
        assert!(weak.upgrade().is_none(), "the bar is still there");
    }

    /// Writes a picture of the clip menu to `$CTS_MENU_PNG`. Needs a display.
    #[test]
    #[ignore = "needs a Wayland display and CTS_MENU_PNG"]
    fn write_menu_picture() {
        let path = std::env::var("CTS_MENU_PNG").expect("CTS_MENU_PNG");
        gtk::init().expect("a display");
        gtk::gio::resources_register_include!("cts.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/org/cutthisshitout/style.css");
        let display = gtk::gdk::Display::default().unwrap();
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        let (_dir, app) = app_with(&sample_project(3));
        app.dispatch(AppAction::Select(vec![ClipId::from_u64(4)]));
        let items = app.with_state(|s| clip_items(s, ClipId::from_u64(4)));
        // Only the rows, in a window: the headless compositor can't show a popover.
        let popover = popover_with(&app, items);
        let rows = popover.child().unwrap();
        popover.set_child(gtk::Widget::NONE);
        let window = gtk::Window::builder().child(&rows).build();
        window.present();
        let context = gtk::glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < until {
            context.iteration(false);
        }
        let paintable = gtk::WidgetPaintable::new(Some(&window));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(
            &snapshot,
            f64::from(window.width()),
            f64::from(window.height()),
        );
        let renderer = window.native().and_then(|n| n.renderer()).unwrap();
        renderer
            .render_texture(snapshot.to_node().unwrap(), None)
            .save_to_png(path)
            .unwrap();
    }
}
