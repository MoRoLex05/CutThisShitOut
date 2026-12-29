//! The one owner of the picture service (`cts_engine::pictures`): what is wanted, what can't be made, when to
//! pause, and whose events still count.
//!
//! Pictures are a help, never a condition: without the service everything else works as before.

use std::path::PathBuf;
use std::sync::Arc;

use async_channel::Receiver;
use cts_core::id::MediaId;
use cts_engine::pictures::{CardKey, Made, Pictures, PicturesEvent, Source, Wanted};

use super::media_status::MediaStatus;
use super::state::AppState;

/// One thing the timeline wants to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimelineWant {
    /// The picture for a time slot, see [`cts_engine::pictures::slot`].
    Picture(MediaId, u32),
    Waveform(MediaId),
}

/// The service and the two lists that make up its wish list.
pub(super) struct PictureService {
    pictures: Option<Pictures>,
    /// Sent before the browser's.
    timeline: Vec<Wanted>,
    browser: Vec<Wanted>,
    /// The project's items that can't be made. A changed or relinked file makes a different item. Cards are not
    /// kept here: a path says nothing about which version of the file failed, so the browser remembers them.
    failed: Vec<Wanted>,
    paused: bool,
}

impl PictureService {
    /// The receiver is closed if the service can't be started.
    pub(super) fn new(cards_dir: PathBuf) -> (PictureService, Receiver<PicturesEvent>) {
        let (pictures, events) = match Pictures::new(cards_dir) {
            Ok((pictures, events)) => (Some(pictures), events),
            Err(err) => {
                eprintln!("no thumbnails: {err}");
                (None, async_channel::bounded(1).1)
            }
        };
        let service = PictureService {
            pictures,
            timeline: Vec::new(),
            browser: Vec::new(),
            failed: Vec::new(),
            paused: false,
        };
        (service, events)
    }

    fn merged(&self) -> Vec<Wanted> {
        let both = self.timeline.iter().chain(&self.browser);
        both.filter(|wanted| !self.failed.contains(wanted))
            .cloned()
            .collect()
    }

    fn send(&self) {
        if let Some(pictures) = &self.pictures {
            pictures.want(self.merged());
        }
    }

    fn pause(&mut self, paused: bool) {
        if std::mem::replace(&mut self.paused, paused) != paused
            && let Some(pictures) = &self.pictures
        {
            pictures.pause(paused);
        }
    }

    /// Forgets what the browser wants. Sent with the next list.
    pub(super) fn forget_cards(&mut self) {
        self.browser.clear();
    }

    /// Ends the thread and waits for it.
    pub(super) fn stop(&mut self) {
        self.pictures = None;
    }
}

/// The project's media file that is wanted. `None` for a card.
fn project_source(wanted: &Wanted) -> Option<&Source> {
    match wanted {
        Wanted::Slot { source, .. } | Wanted::Waveform(source) => Some(source),
        Wanted::Card(_) => None,
    }
}

impl AppState {
    /// Whether pictures can be made of `media` right now: its file is known to be there.
    pub fn can_picture(&self, media: MediaId) -> bool {
        !matches!(
            self.media_status(media),
            None | Some(MediaStatus::Checking | MediaStatus::Missing | MediaStatus::Changed)
        )
    }

    /// How `media` is read right now. `None` while that isn't known or the file can't be used.
    fn picture_source(&self, media: MediaId) -> Option<Source> {
        let project = self.project.as_ref()?;
        if !self.can_picture(media) {
            return None;
        }
        Some(Source {
            media,
            path: project.media.paths().get(&media)?.clone(),
            fingerprint: self.content()?.media.get(&media)?.fingerprint.clone(),
            cache_dir: project.folder.cache_dir(),
        })
    }

    /// Replaces what the timeline wants. Nothing is asked for while no project is open.
    pub(super) fn want_pictures(&mut self, wants: &[TimelineWant]) {
        // A file that was missing or different gets another try when it is back.
        let mut failed = std::mem::take(&mut self.pictures.failed);
        failed.retain(|wanted| project_source(wanted).is_some_and(|s| self.can_picture(s.media)));
        self.pictures.failed = failed;

        let mut sources: Vec<Arc<Source>> = Vec::new();
        let mut list = Vec::with_capacity(wants.len());
        if self.is_open() {
            for &want in wants {
                let (TimelineWant::Picture(media, _) | TimelineWant::Waveform(media)) = want;
                let source = match sources.iter().find(|s| s.media == media) {
                    Some(source) => Arc::clone(source),
                    None => {
                        let Some(source) = self.picture_source(media) else {
                            continue;
                        };
                        let source = Arc::new(source);
                        sources.push(Arc::clone(&source));
                        source
                    }
                };
                list.push(match want {
                    TimelineWant::Picture(_, second) => Wanted::Slot { source, second },
                    TimelineWant::Waveform(_) => Wanted::Waveform(source),
                });
            }
        }
        self.pictures.timeline = list;
        self.pictures.send();
    }

    /// Replaces what the file browser wants.
    pub(super) fn want_cards(&mut self, cards: Vec<CardKey>) {
        self.pictures.browser = cards.into_iter().map(Wanted::Card).collect();
        self.pictures.send();
    }

    /// Takes note of an event. `false` if it belongs to a project that is gone and must be dropped.
    pub(super) fn picture_made(&mut self, event: &PicturesEvent) -> bool {
        if let Some(source) = project_source(&event.wanted) {
            let current = self.project.as_ref().is_some_and(|p| {
                p.folder.cache_dir() == source.cache_dir
                    && (p.editor.project().media.get(&source.media))
                        .is_some_and(|m| m.fingerprint == source.fingerprint)
            });
            if !current {
                return false;
            }
        }
        match &event.made {
            Made::Waveform {
                complete: false, ..
            } => return true,
            Made::NotPossible if project_source(&event.wanted).is_some() => {
                self.pictures.failed.push(event.wanted.clone());
            }
            _ => {}
        }
        // Done with: a later change of the other list must not ask again.
        for list in [&mut self.pictures.timeline, &mut self.pictures.browser] {
            list.retain(|wanted| *wanted != event.wanted);
        }
        true
    }

    /// Making pictures must not take anything away from playing, exporting or reading new files.
    pub(super) fn pictures_must_pause(&self) -> bool {
        self.playing
            || self.exports.iter().any(|export| !export.is_finished())
            || self
                .imports
                .iter()
                .any(|batch| batch.running().next().is_some())
    }

    /// Call after everything that can change [`pictures_must_pause`](Self::pictures_must_pause).
    pub(super) fn update_picture_pause(&mut self) {
        let paused = self.pictures_must_pause();
        self.pictures.pause(paused);
    }

    /// Forgets the project's pictures. The returned function waits until nothing more is written into its
    /// folder; call it off the main thread, before the folder's lock is released.
    pub(super) fn forget_pictures(&mut self) -> impl FnOnce() + Send + 'static {
        self.pictures.timeline.clear();
        self.pictures.failed.clear();
        let wait = self.pictures.pictures.as_ref().map(Pictures::clear);
        self.pictures.send(); // The browser's go on.
        move || {
            if let Some(wait) = wait {
                wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::Command;
    use std::rc::Rc;
    use std::time::{Duration, Instant, SystemTime};

    use cts_engine::export::Preset;

    use super::*;
    use crate::app::testing::{TestApp, TestDir, write_wav};
    use crate::app::{AppAction, Phase};

    /// A project with one imported and placed sound file, saved in `media/`.
    fn app_with_sound() -> (TestDir, TestApp, MediaId) {
        let dir = TestDir::new();
        let sound = dir.path().join("sound.wav");
        write_wav(&sound, 2, 1);
        let (app, media) = app_with_file(&dir, sound);
        (dir, app, media)
    }

    fn app_with_file(dir: &TestDir, file: PathBuf) -> (TestApp, MediaId) {
        let app = TestApp::new(dir.path());
        app.dispatch(AppAction::NewProject);
        app.wait_for("open", |s| s.phase() == Phase::Open);
        app.dispatch(AppAction::Import {
            paths: vec![file],
            place_at: Some(cts_core::time::Time::ZERO),
        });
        app.wait_for("import", |s| s.sequence().is_some());
        let mode = cts_core::file::ImportMode::Copy;
        app.wait_for("choice", |s| s.pending_imports().is_some());
        app.dispatch(AppAction::ChooseImportMode {
            mode,
            remember: false,
        });
        let media = app.with_state(|s| *s.content().unwrap().media.keys().next().unwrap());
        app.wait_for("copy", |s| {
            s.media_status(media) == Some(MediaStatus::Ready)
        });
        (app, media)
    }

    fn lists(app: &TestApp) -> (usize, usize) {
        app.with_state(|s| (s.pictures.timeline.len(), s.pictures.merged().len()))
    }

    #[test]
    fn the_timeline_goes_first_and_failed_items_are_left_out() {
        let (_dir, app, media) = app_with_sound();
        let state = &mut *app.0.state.borrow_mut();
        state.want_cards(vec![CardKey {
            path: Path::new("/nowhere/a.mp4").to_owned(),
            ..CardKey::default()
        }]);
        state.want_pictures(&[
            TimelineWant::Picture(media, 0),
            TimelineWant::Picture(MediaId::from_u64(99), 0),
            TimelineWant::Waveform(media),
        ]);
        let merged = state.pictures.merged();
        assert!(matches!(merged[0], Wanted::Slot { second: 0, .. }));
        assert!(matches!(merged[1], Wanted::Waveform(_)));
        assert!(matches!(merged[2], Wanted::Card(_)));
        assert_eq!(merged.len(), 3);

        // A sound file has no picture.
        let event = PicturesEvent {
            wanted: merged[0].clone(),
            made: Made::NotPossible,
        };
        assert!(state.picture_made(&event));
        state.want_pictures(&[
            TimelineWant::Picture(media, 0),
            TimelineWant::Waveform(media),
        ]);
        assert_eq!(state.pictures.merged().len(), 2);
    }

    #[test]
    fn the_engine_reports_and_events_of_a_closed_project_are_dropped() {
        let (_dir, app, media) = app_with_sound();
        app.dispatch(AppAction::WantPictures(vec![TimelineWant::Picture(
            media, 0,
        )]));
        app.wait_for("not possible", |s| !s.pictures.failed.is_empty());
        app.dispatch(AppAction::WantPictures(vec![TimelineWant::Picture(
            media, 0,
        )]));
        assert_eq!(lists(&app), (1, 0));

        let event = app.with_state(|s| PicturesEvent {
            wanted: s.pictures.failed[0].clone(),
            made: Made::NotPossible,
        });
        app.close();
        assert!(!app.0.state.borrow_mut().picture_made(&event));
        // Nothing is asked for without a project.
        app.dispatch(AppAction::WantPictures(vec![TimelineWant::Waveform(media)]));
        assert_eq!(lists(&app), (0, 0));
    }

    /// An hour of noise (the same minute again and again): reading its waveform takes seconds.
    fn long_sound(dir: &Path) -> Option<PathBuf> {
        let (minute, hour) = (dir.join("minute.m4a"), dir.join("hour.m4a"));
        let run = |args: &[&str], out: &Path| {
            let quiet = ["-nostdin", "-v", "error", "-y"];
            let mut command = Command::new("ffmpeg");
            let status = command.args(quiet).args(args).arg(out).status();
            status.is_ok_and(|status| status.success())
        };
        let noise = "anoisesrc=a=0.3:r=48000:d=60:seed=1";
        let made = run(&["-f", "lavfi", "-i", noise, "-c:a", "aac"], &minute) && {
            let minute = minute.to_str()?;
            run(&["-stream_loop", "59", "-i", minute, "-c", "copy"], &hour)
        };
        made.then_some(hour)
    }

    /// Every file under `folder` with its size and time of the last change.
    fn files_in(folder: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
        let mut files = BTreeMap::new();
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                files.append(&mut files_in(&entry.path()));
            } else {
                let changed = metadata.modified().unwrap();
                files.insert(entry.path(), (metadata.len(), changed));
            }
        }
        files
    }

    #[test]
    fn closing_while_a_waveform_is_made_ends_it() {
        for anyway in [false, true] {
            let dir = TestDir::new();
            let Some(sound) = long_sound(dir.path()) else {
                eprintln!("SKIPPED: this test needs `ffmpeg` on PATH");
                return;
            };
            let (app, media) = app_with_file(&dir, sound);
            let cache = app.with_state(|s| s.project.as_ref().unwrap().folder.cache_dir());
            let parts = Rc::new(Cell::new(0));
            let count = Rc::clone(&parts);
            app.subscribe_pictures(move |event| {
                if let Made::Waveform { complete, .. } = event.made {
                    assert!(!complete, "the sound is too short for this test");
                    count.set(count.get() + 1);
                }
            });
            app.dispatch(AppAction::WantPictures(vec![TimelineWant::Waveform(media)]));
            let start = Instant::now();
            while parts.get() == 0 {
                app.deliver_for(Duration::from_millis(1));
                assert!(start.elapsed() < Duration::from_secs(60), "no waveform");
            }

            if anyway {
                app.dispatch(AppAction::CloseProject);
                app.dispatch(AppAction::CloseAnyway);
                app.wait_for("closed", |s| s.phase() == Phase::NoProject);
            } else {
                app.close();
            }
            assert_eq!(lists(&app), (0, 0));
            let closed = files_in(&cache);
            // A waveform that goes on reports twice a second, and writes its file at the end. So this waits until
            // it has been quiet for much longer than that.
            let events = app.0.inbox.borrow().as_ref().unwrap().pictures.clone();
            let mut last = Instant::now();
            while last.elapsed() < Duration::from_secs(2) {
                match events.try_recv() {
                    Ok(event) => {
                        let done = matches!(event.made, Made::Waveform { complete: true, .. });
                        assert!(!done, "went on after closing");
                        last = Instant::now();
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
            assert_eq!(files_in(&cache), closed);
        }
    }

    #[test]
    fn paused_while_playing_exporting_or_reading_files() {
        let (dir, app, _) = app_with_sound();
        let paused = |app: &TestApp| app.with_state(|s| s.pictures.paused);
        assert!(!paused(&app));
        app.wait_for("engine", |s| s.clock().is_some());
        app.dispatch(AppAction::Play);
        assert!(paused(&app));
        app.dispatch(AppAction::Pause);
        assert!(!paused(&app));

        let sound = dir.path().join("second.wav");
        write_wav(&sound, 1, 2);
        app.dispatch(AppAction::Import {
            paths: vec![sound],
            place_at: None,
        });
        assert!(paused(&app));
        app.wait_for("read", |s| s.imports.is_empty());
        assert!(!paused(&app));

        app.wait_for("ffmpeg", |s| s.ffmpeg_available.is_some());
        if app.with_state(|s| s.ffmpeg_available == Some(true)) {
            app.dispatch(AppAction::Export {
                preset: Preset::Mp4Original,
                fit_mb: None,
            });
            assert!(paused(&app));
            app.wait_for("export", |s| s.exports.iter().all(|e| e.is_finished()));
            assert!(!paused(&app));
        }
    }

    #[test]
    fn without_a_project_nothing_is_wanted() {
        let dir = TestDir::new();
        let app = TestApp::new(dir.path());
        app.dispatch(AppAction::WantPictures(vec![TimelineWant::Waveform(
            MediaId::from_u64(1),
        )]));
        assert_eq!(lists(&app), (0, 0));
    }
}
