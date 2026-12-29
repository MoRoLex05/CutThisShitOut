//! Shows the state's [`Notice`]s as inline bars.

use std::cell::RefCell;

use gtk::glib;
use gtk::prelude::*;

use crate::app::{App, AppAction, INFO_TIME, Notice, NoticeArea, NoticeLevel, UiUpdate};
use crate::widgets::inline_bar::InlineBar;
use crate::window::Ui;

pub fn install(app: &App, ui: &Ui) {
    let (timeline, media) = (ui.timeline_bars.clone(), ui.media_bars.clone());
    let shown: RefCell<Vec<(Notice, InlineBar)>> = RefCell::default();
    app.subscribe(&[UiUpdate::Notices], move |app| {
        let notices = app.with_state(|s| s.notices.clone());
        let mut shown = shown.borrow_mut();
        shown.retain(|(notice, bar)| {
            let keep = notices.contains(notice);
            if !keep && let Some(slot) = bar.widget().parent().and_downcast::<gtk::Box>() {
                slot.remove(bar.widget());
            }
            keep
        });
        for notice in notices {
            if shown.iter().any(|(known, _)| *known == notice) {
                continue;
            }
            let bar = bar_for(app, &notice);
            match notice.area {
                NoticeArea::Timeline => timeline.append(bar.widget()),
                NoticeArea::Media => media.append(bar.widget()),
            }
            shown.push((notice, bar));
        }
    });
}

fn bar_for(app: &App, notice: &Notice) -> InlineBar {
    let id = notice.id;
    let on_close = app.clone();
    let mut bar = InlineBar::new(&notice.text)
        .on_close(move || on_close.dispatch(AppAction::DismissNotice(id)));
    if let Some((label, action)) = notice.action.clone() {
        let app = app.clone();
        bar = bar.button(label, move || app.dispatch(action.clone()));
    }
    match notice.level {
        NoticeLevel::Info => {
            let app = app.clone();
            glib::timeout_add_local_once(INFO_TIME, move || {
                app.dispatch(AppAction::DismissNotice(id));
            });
        }
        NoticeLevel::Warning => bar.widget().add_css_class("warning"),
        NoticeLevel::Error => bar.widget().add_css_class("error"),
    }
    bar
}
