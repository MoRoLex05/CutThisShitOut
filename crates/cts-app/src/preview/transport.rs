//! Play, step and timecode controls, with Space, the arrow keys, Home and End.

use std::cell::Cell;
use std::rc::Rc;

use cts_core::time::{FrameRate, Time};
use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::app::{App, AppAction, AppState, Phase, UiUpdate};
use crate::playhead_sync::while_playing;
use crate::window::Ui;

const PLAY: (&str, &str) = ("media-playback-start-symbolic", "Play (Space)");
const PAUSE: (&str, &str) = ("media-playback-pause-symbolic", "Pause (Space)");

pub fn install(app: &App, ui: &Ui) {
    ui.preview_slot.append(&controls(app));
    install_keys(app, &ui.window);
}

fn controls(app: &App) -> gtk::CenterBox {
    let back = button(app, "go-previous-symbolic", "One frame back (Left)", |_| {
        AppAction::Step(-1)
    });
    let play = button(app, PLAY.0, PLAY.1, play_or_pause);
    let forward = button(app, "go-next-symbolic", "One frame forward (Right)", |_| {
        AppAction::Step(1)
    });
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    buttons.append(&back);
    buttons.append(&play);
    buttons.append(&forward);

    // Unlike a label, its text can change 30 times a second without a new layout.
    let timecode = gtk::Inscription::new(None);
    timecode.add_css_class("timecode");
    timecode.set_min_chars(19);
    timecode.set_nat_chars(23);
    timecode.set_valign(gtk::Align::Center);

    let row = gtk::CenterBox::new();
    row.add_css_class("transport-row");
    row.set_start_widget(Some(&timecode));
    row.set_center_widget(Some(&buttons));

    let show = move |app: &App, time: Time| {
        let text = app.with_state(|s| timecodes(s, time));
        if timecode.text().as_deref() != Some(text.as_str()) {
            timecode.set_text(Some(&text));
        }
    };
    while_playing(app, &row, show.clone());
    let changes = [UiUpdate::Playhead, UiUpdate::Project, UiUpdate::Playback];
    app.subscribe(&changes, move |app| {
        let (position, playing, has_clips) =
            app.with_state(|s| (s.position(), s.playing, s.end() > Time::ZERO));
        show(app, position);
        let (icon, tooltip) = if playing { PAUSE } else { PLAY };
        play.set_icon_name(icon);
        play.set_tooltip_text(Some(tooltip));
        for button in [&back, &play, &forward] {
            button.set_sensitive(has_clips);
        }
    });
    row
}

fn button(
    app: &App,
    icon: &str,
    tooltip: &str,
    action: impl Fn(&AppState) -> AppAction + 'static,
) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button.set_focus_on_click(false);
    let app = app.clone();
    button.connect_clicked(move |_| app.dispatch(app.with_state(&action)));
    button
}

fn play_or_pause(state: &AppState) -> AppAction {
    if state.playing {
        AppAction::Pause
    } else {
        AppAction::Play
    }
}

/// Position and length: `00:12.08 / 00:40.00`.
fn timecodes(state: &AppState, position: Time) -> String {
    let rate = state.sequence().map(|s| s.settings.frame_rate);
    let show = |time| rate.map_or_else(|| "00:00.00".to_owned(), |rate| timecode(time, rate));
    format!("{} / {}", show(position), show(state.end()))
}

/// Minutes, seconds, and the number of the frame within the second. Hours only if there are any.
fn timecode(time: Time, rate: FrameRate) -> String {
    let start_of = |frame| Time::from_frame(frame, rate).unwrap_or(Time::MAX);
    let frame = time.max(Time::ZERO).frame_floor(rate);
    let seconds = start_of(frame).ticks() / Time::TICKS_PER_SECOND;
    // The first frame that starts in this second. With 29.97 fps, seconds don't begin with a frame.
    let second = Time::from_ticks(seconds * Time::TICKS_PER_SECOND);
    let first = second.frame_floor(rate);
    let first = first + i64::from(start_of(first) < second);
    let (minutes, seconds, frames) = (seconds / 60, seconds % 60, frame - first);
    match minutes / 60 {
        0 => format!("{minutes:02}:{seconds:02}.{frames:02}"),
        hours => format!("{hours}:{:02}:{seconds:02}.{frames:02}", minutes % 60),
    }
}

/// Works wherever the focus is, except where a key means something else.
fn install_keys(app: &App, window: &gtk::ApplicationWindow) {
    // Before the focused widget: Space would press a button, and the arrows would move the focus.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let space_is_down = Rc::new(Cell::new(false));
    let (down, dispatcher, focus) = (Rc::clone(&space_is_down), app.clone(), window.downgrade());
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let focus = focus
            .upgrade()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
        let action = dispatcher.with_state(|s| action_for(s, key, modifiers, focus.as_ref()));
        let Some(action) = action else {
            return glib::Propagation::Proceed;
        };
        // Holding Space down must not switch back and forth. The arrows do repeat.
        if key != gdk::Key::space || !down.replace(true) {
            dispatcher.dispatch(action);
        }
        glib::Propagation::Stop
    });
    let down = Rc::clone(&space_is_down);
    keys.connect_key_released(move |_, key, _, _| {
        if key == gdk::Key::space {
            down.set(false);
        }
    });
    window.add_controller(keys);
    // The release may go to another window.
    window.connect_is_active_notify(move |_| space_is_down.set(false));
}

fn action_for(
    state: &AppState,
    key: gdk::Key,
    modifiers: gdk::ModifierType,
    focus: Option<&gtk::Widget>,
) -> Option<AppAction> {
    use gdk::ModifierType as Mod;
    let held = Mod::CONTROL_MASK | Mod::ALT_MASK | Mod::SHIFT_MASK | Mod::SUPER_MASK;
    if state.phase() != Phase::Open || modifiers.intersects(held) {
        return None;
    }
    let action = match key {
        gdk::Key::space => play_or_pause(state),
        gdk::Key::Left | gdk::Key::KP_Left => AppAction::Step(-1),
        gdk::Key::Right | gdk::Key::KP_Right => AppAction::Step(1),
        gdk::Key::Home | gdk::Key::KP_Home => AppAction::Seek(Time::ZERO),
        gdk::Key::End | gdk::Key::KP_End => AppAction::Seek(last_frame(state)),
        _ => return None,
    };
    let taken = focus.is_some_and(|w| is_text(w) || (key != gdk::Key::space && uses_arrows(w)));
    (!taken).then_some(action)
}

/// Where the last frame starts. The end itself is already past the picture and would show the background.
fn last_frame(state: &AppState) -> Time {
    let end = state.end();
    let Some(rate) = state.sequence().map(|s| s.settings.frame_rate) else {
        return end;
    };
    let last = Time::from_ticks((end.ticks() - 1).max(0)).frame_floor(rate);
    Time::from_frame(last, rate).unwrap_or(end)
}

/// The focus is in something to type into, or in a popover, which has keys of its own.
fn is_text(focus: &gtk::Widget) -> bool {
    focus.is::<gtk::Editable>()
        || focus.is::<gtk::TextView>()
        || focus.ancestor(gtk::Popover::static_type()).is_some()
}

/// The focus is in a list or a slider.
fn uses_arrows(focus: &gtk::Widget) -> bool {
    let types = [
        gtk::ListBase::static_type(),
        gtk::ListBox::static_type(),
        gtk::FlowBox::static_type(),
        gtk::Range::static_type(),
    ];
    types.into_iter().any(|t| focus.ancestor(t).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::{app_with, recorded, recorder};
    use crate::timeline::sample::sample_project;

    fn frame(number: i64, rate: FrameRate) -> String {
        timecode(Time::from_frame(number, rate).unwrap(), rate)
    }

    #[test]
    fn timecodes_count_the_frames_of_each_second() {
        let fps = |num, den| FrameRate::from_fraction(num, den).unwrap();
        assert_eq!(frame(0, fps(30, 1)), "00:00.00");
        assert_eq!(frame(12 * 30 + 8, fps(30, 1)), "00:12.08");
        assert_eq!(frame(3661 * 25 + 24, fps(25, 1)), "1:01:01.24");
        // Just before a frame it is still the one before.
        let time = Time::from_ticks(Time::TICKS_PER_SECOND - 1);
        assert_eq!(timecode(time, fps(30, 1)), "00:00.29");
        // Frame 30 starts at 1.001 s and is the first of its second.
        let ntsc = fps(30_000, 1001);
        assert_eq!(frame(29, ntsc), "00:00.29");
        assert_eq!(frame(30, ntsc), "00:01.00");
        assert_eq!(timecode(Time::MAX, fps(1, 1)).split(':').count(), 3);
    }

    #[test]
    fn every_ntsc_frame_has_its_own_timecode() {
        let ntsc = FrameRate::from_fraction(30_000, 1001).unwrap();
        let codes: Vec<String> = (0..4000).map(|n| frame(n, ntsc)).collect();
        assert!(codes.is_sorted_by(|a, b| a < b));
    }

    #[test]
    fn keys_become_actions() {
        let (_dir, app) = app_with(&sample_project(2));
        let press = |key, held| app.with_state(|s| action_for(s, key, held, None));
        let none = gdk::ModifierType::empty();
        assert_eq!(press(gdk::Key::space, none), Some(AppAction::Play));
        assert_eq!(press(gdk::Key::Left, none), Some(AppAction::Step(-1)));
        assert_eq!(press(gdk::Key::Right, none), Some(AppAction::Step(1)));
        let end = app.with_state(AppState::end);
        let last = app.with_state(last_frame);
        assert!(last < end && end.ticks() - last.ticks() <= Time::TICKS_PER_SECOND / 24);
        assert_eq!(
            press(gdk::Key::Home, none),
            Some(AppAction::Seek(Time::ZERO))
        );
        assert_eq!(press(gdk::Key::End, none), Some(AppAction::Seek(last)));
        assert_eq!(press(gdk::Key::x, none), None);
        assert_eq!(press(gdk::Key::Left, gdk::ModifierType::ALT_MASK), None);
        // Caps Lock and Num Lock are modifiers too.
        let lock = gdk::ModifierType::LOCK_MASK;
        assert_eq!(press(gdk::Key::space, lock), Some(AppAction::Play));

        app.wait_for("the engine", |s| s.clock().is_some());
        app.dispatch(AppAction::Play);
        assert_eq!(press(gdk::Key::space, none), Some(AppAction::Pause));
    }

    #[test]
    fn without_a_project_the_keys_do_nothing() {
        let (_dir, app) = recorder();
        let none = gdk::ModifierType::empty();
        assert_eq!(
            app.with_state(|s| action_for(s, gdk::Key::space, none, None)),
            None
        );
        assert!(recorded(&app).is_empty());
    }

    #[test]
    #[ignore = "needs a Wayland or X display"]
    fn text_fields_and_lists_keep_their_keys() {
        gtk::init().expect("a display");
        let (_dir, app) = app_with(&sample_project(2));
        let window = gtk::Window::new();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.set_child(Some(&content));
        let press = |widget: &gtk::Widget, key| {
            assert!(widget.grab_focus(), "{widget:?}");
            let focus = gtk::prelude::GtkWindowExt::focus(&window);
            let none = gdk::ModifierType::empty();
            app.with_state(|s| action_for(s, key, none, focus.as_ref()).is_some())
        };
        let list = gtk::ListBox::new();
        list.append(&gtk::Label::new(Some("row")));
        let (space, left) = (gdk::Key::space, gdk::Key::Left);
        let cases: [(gtk::Widget, bool, bool); 5] = [
            (gtk::Entry::new().upcast(), false, false),
            (
                gtk::SpinButton::with_range(0.0, 9.0, 1.0).upcast(),
                false,
                false,
            ),
            (gtk::TextView::new().upcast(), false, false),
            (gtk::Button::with_label("b").upcast(), true, true),
            (list.row_at_index(0).unwrap().upcast(), true, false),
        ];
        content.append(&list);
        for (widget, _, _) in &cases[..4] {
            content.append(widget);
        }
        window.present();
        for (widget, on_space, on_left) in &cases {
            assert_eq!(press(widget, space), *on_space, "space in {widget:?}");
            assert_eq!(press(widget, left), *on_left, "left in {widget:?}");
        }
    }
}
