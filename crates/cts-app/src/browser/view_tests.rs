//! The browser's two views in a real window.

use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, Instant};

use gtk::prelude::*;

use super::*;
use crate::app::testing::{TestApp, TestDir};

/// Runs the main loop for `time` and returns the longest single step: how long the window was blocked.
fn run_for(time: Duration) -> Duration {
    let context = glib::MainContext::default();
    let (start, mut longest) = (Instant::now(), Duration::ZERO);
    while start.elapsed() < time {
        let step = Instant::now();
        let busy = context.iteration(false);
        longest = longest.max(step.elapsed());
        if !busy {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    longest
}

/// A card window on `folder`, wired to a real app.
fn open_cards(app: &TestApp, folder: &Path) -> (Browser, gtk::Window) {
    let browser = Browser::new(folder.to_owned());
    connect_thumbnails(app, &browser);
    let window = gtk::Window::builder()
        .default_width(350)
        .default_height(720)
        .child(browser.widget())
        .build();
    window.present();
    (browser, window)
}

/// Needs a display, like the other test here: GTK allows one per process, so run them one at a time.
#[test]
#[ignore = "needs a Wayland display"]
fn a_changed_folder_updates_the_cards_and_retries() {
    gtk::init().expect("a display");
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    app.app.start();
    let folder = dir.path().join("media");
    std::fs::create_dir(&folder).unwrap();
    let picture = folder.join("a.png");
    std::fs::write(&picture, b"not a picture").unwrap();
    let (browser, window) = open_cards(&app, &folder);
    let thumbs = browser.inner.listing.thumbs();
    let wait_for = |what: &str, files: &[&Path]| {
        let start = Instant::now();
        while thumbs.pictured() != files {
            run_for(Duration::from_millis(50));
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        }
    };
    // Long enough for a file that was just written to be tried.
    run_for(Duration::from_secs(5));
    assert!(
        thumbs.pictured().is_empty(),
        "a damaged file keeps its icon"
    );

    let pixels = glib::Bytes::from_static(&[200; 16]);
    let good = gdk::MemoryTexture::new(2, 2, gdk::MemoryFormat::R8g8b8a8, &pixels, 8);
    good.save_to_png(&picture).unwrap();
    wait_for("another try for the changed file", &[&picture]);
    let second = folder.join("b.png");
    good.save_to_png(&second).unwrap();
    wait_for("a new file", &[&picture, &second]);
    std::fs::remove_file(&picture).unwrap();
    wait_for("a removed file", &[&second]);

    browser.set_view(View::List);
    wait_for("no cards in the list view", &[]);
    browser.set_view(View::Cards);
    wait_for("cards again", &[&second]);
    browser.open_folder(dir.path());
    wait_for("another folder", &[]);
    window.destroy();
}

/// Times a folder of `CTS_BROWSE_DIR`: until it is listed, and the longest block while scrolling, in both views.
/// Needs a display (a headless compositor is enough).
#[test]
#[ignore = "needs a Wayland display and CTS_BROWSE_DIR"]
fn browsing_time() {
    let folder = std::env::var("CTS_BROWSE_DIR").expect("CTS_BROWSE_DIR");
    gtk::init().expect("a display");
    let dir = TestDir::new();
    let app = TestApp::new(dir.path());
    app.app.start();
    let asked = Rc::new(Cell::new(0));
    let answered = Rc::new(Cell::new(0));
    let count = Rc::clone(&answered);
    app.subscribe_pictures(move |_| count.set(count.get() + 1));

    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let browser = Browser::new(empty.clone());
    connect_thumbnails(&app, &browser);
    let (app2, count) = (app.app.clone(), Rc::clone(&asked));
    let thumbs = browser.inner.listing.thumbs().clone();
    thumbs.connect_wanted(move |keys| {
        count.set(count.get() + keys.len());
        app2.dispatch(AppAction::WantCards(keys));
    });
    let window = gtk::Window::builder()
        .default_width(350)
        .default_height(720)
        .child(browser.widget())
        .build();
    window.present();
    run_for(Duration::from_millis(500));

    for view in [View::Cards, View::List] {
        browser.set_view(view);
        browser.open_folder(&empty);
        run_for(Duration::from_millis(500));
        let start = Instant::now();
        browser.open_folder(Path::new(&folder));
        let context = glib::MainContext::default();
        let mut opening = Duration::ZERO;
        // Listed and watched.
        while !browser.inner.listing.is_listed() {
            let step = Instant::now();
            context.iteration(false);
            opening = opening.max(step.elapsed());
            assert!(start.elapsed() < Duration::from_secs(60));
        }
        let listed = start.elapsed();
        opening = opening.max(run_for(Duration::from_millis(500)));

        let adjustment = browser.inner.listing.scroller().vadjustment();
        let end = adjustment.upper() - adjustment.page_size();
        // A wheel notch or so at a time, then jumps through the whole folder.
        let mut wheel = Duration::ZERO;
        for step in 0..100 {
            adjustment.set_value(f64::from(step) * 60.0);
            wheel = wheel.max(run_for(Duration::from_millis(16)));
        }
        let mut jumps = Duration::ZERO;
        for step in 0..=20 {
            adjustment.set_value(end * f64::from(step) / 20.0);
            jumps = jumps.max(run_for(Duration::from_millis(100)));
        }
        let (asked_before, start) = (answered.get(), Instant::now());
        let after = run_for(Duration::from_secs(3));
        println!(
            "{view:?}: listed after {listed:?}; longest block opening {opening:?}, wheel scrolling {wheel:?}, \
             jumps {jumps:?}, while pictures arrive {after:?}; {} pictures asked for, {} answered ({} in the last {:?})",
            asked.get(),
            answered.get(),
            answered.get() - asked_before,
            start.elapsed(),
        );
    }
    window.destroy();
}
