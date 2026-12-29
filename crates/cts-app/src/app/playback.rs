//! Playing, seeking and drag previews, and what the engine, the sound device and its clock report.

use cts_core::id::MediaId;
use cts_core::time::Time;
use cts_engine::audio::AudioEvent;
use cts_engine::audio::mix::AudioWarning;
use cts_engine::clock::MasterClock;
use cts_engine::playback::{self, EngineCmd, EngineEvent, SystemClock};
use cts_engine::timeline::Timeline;

use super::action::{AppAction, DragPreview, NoticeArea, NoticeKey, NoticeLevel, UiUpdate};
use super::events::AppEvent;
use super::media_status::MediaStatus;
use super::state::{AppState, drop_later};

impl AppState {
    // Playback --------------------------------------------------------------------------------------------

    pub(super) fn send(&mut self, command: EngineCmd) {
        if let Some(engine) = &self.engine {
            self.engine_generation = engine.send(command);
        }
    }

    /// Gives the engine the current project, or an empty one.
    pub(super) fn push_timeline(&mut self) {
        let timeline = self.timeline().unwrap_or_else(Timeline::empty);
        self.send(EngineCmd::SetTimeline(timeline));
    }

    pub(super) fn set_playing(&mut self, playing: bool) {
        if self.playing != playing {
            self.playing = playing;
            self.touch(UiUpdate::Playback);
        }
    }

    pub(super) fn set_playhead(&mut self, time: Time) {
        if self.playhead == time {
            return;
        }
        self.playhead = time;
        self.touch(UiUpdate::Playhead);
        if let Some(project) = &mut self.project {
            project.session.playhead = time;
            self.save_session();
        }
    }

    pub(super) fn play(&mut self) {
        let end = self.end();
        if !self.is_open() || self.engine.is_none() || self.playing || end <= Time::ZERO {
            return;
        }
        if self.playhead >= end {
            self.seek(Time::ZERO, EngineCmd::Seek);
        } else if self.drag_preview {
            self.seek(self.playhead, EngineCmd::Seek);
        }
        self.send(EngineCmd::Play);
        self.set_playing(true);
    }

    pub(super) fn pause(&mut self) {
        if self.playing {
            self.stop_at_current();
            self.send(EngineCmd::Pause);
        }
    }

    /// Stops our side of playback. The engine reports the exact position soon after.
    pub(super) fn stop_at_current(&mut self) {
        let position = self.position();
        self.set_playing(false);
        self.set_playhead(position);
    }

    pub(super) fn seek(&mut self, time: Time, command: fn(Time) -> EngineCmd) {
        if !self.is_open() {
            return;
        }
        let time = time.clamp(Time::ZERO, self.end());
        if std::mem::take(&mut self.drag_preview) {
            self.push_timeline(); // The engine still has the drag's scratch project.
        }
        self.set_playhead(time);
        self.send(command(time));
        if self.playing {
            // The engine may just have stopped at the end; that news is dropped as older than this seek.
            self.send(EngineCmd::Play);
        }
    }

    pub(super) fn drag_preview(&mut self, preview: Option<DragPreview>) {
        match (preview, self.timeline()) {
            (Some(preview), Some(timeline)) if self.is_open() => {
                self.stop_at_current();
                self.drag_preview = true;
                self.send(EngineCmd::SetTimeline(Timeline {
                    project: preview.project,
                    ..timeline
                }));
                self.send(EngineCmd::Scrub(preview.at.max(Time::ZERO)));
            }
            (None, _) if self.drag_preview => {
                self.drag_preview = false;
                self.push_timeline();
                self.send(EngineCmd::Scrub(self.playhead));
            }
            _ => {}
        }
    }

    /// Opens the sound device in the background. The engine starts, or is replaced, when that is done.
    pub(super) fn open_clock(&mut self) {
        self.engine_count += 1;
        let no = self.engine_count;
        let open = self.config.clock.clone();
        let events = self.events.clone();
        self.spawn(move || {
            let clock = open(Box::new(move |event| {
                let _ = events.try_send(AppEvent::Audio { no, event });
            }));
            AppEvent::Clock { no, clock }
        });
    }

    pub(super) fn start_engine(&mut self, no: u64, clock: Box<dyn MasterClock>) {
        self.stop_at_current();
        match playback::spawn(clock, self.config.engine) {
            Ok((engine, events)) => {
                if let Some(old) = self.engine.replace(engine) {
                    drop_later(old);
                }
                self.engine_no = no;
                self.engine_events = Some((no, events));
                self.drag_preview = false;
                if let Some((width, height)) = self.preview_size {
                    self.send(EngineCmd::SetPreviewSize(width, height));
                }
                self.push_timeline();
                self.send(EngineCmd::Seek(self.playhead));
                self.touch(UiUpdate::Engine);
            }
            Err(err) => self.notify(
                Some(NoticeKey::Audio),
                NoticeArea::Timeline,
                NoticeLevel::Error,
                format!("The preview can't be started: {err}"),
            ),
        }
    }

    pub(super) fn clock_opened(&mut self, no: u64, clock: Result<Box<dyn MasterClock>, String>) {
        if no != self.engine_count {
            // A newer attempt is running.
            drop_later(clock);
            return;
        }
        match clock {
            Ok(clock) => self.start_engine(no, clock),
            Err(reason) => {
                // After a failed retry, the silent engine is already running.
                if self.engine.is_none() {
                    self.start_engine(no, Box::new(SystemClock::new()));
                }
                self.no_sound(&reason);
            }
        }
    }

    fn no_sound(&mut self, reason: &str) {
        self.notify(
            Some(NoticeKey::Audio),
            NoticeArea::Timeline,
            NoticeLevel::Warning,
            format!("Playing without sound: {reason}"),
        );
        for notice in &mut self.notices {
            if notice.key == Some(NoticeKey::Audio) {
                notice.action = Some(("Try again", AppAction::RetryAudio));
            }
        }
    }

    pub(super) fn audio_event(&mut self, event: AudioEvent) {
        match event {
            AudioEvent::OutputFailed(error) => {
                self.engine_count += 1;
                self.start_engine(self.engine_count, Box::new(SystemClock::new()));
                self.no_sound(&error.to_string());
            }
            // Missing files have a badge already.
            AudioEvent::Warning(AudioWarning::MissingFile { .. }) => {}
            AudioEvent::Warning(AudioWarning::MissingStream { media, .. }) => {
                self.media_problem(media, "its sound track is missing");
            }
            AudioEvent::Warning(AudioWarning::Unreadable { media, message, .. }) => {
                self.media_problem(media, &message);
            }
        }
    }

    pub(super) fn engine_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Frame { .. } => {}
            EngineEvent::Position(time) => {
                if !self.drag_preview && self.project.is_some() {
                    self.set_playhead(time.max(Time::ZERO));
                }
            }
            EngineEvent::Ended => self.set_playing(false),
            EngineEvent::MediaProblem(problem) => {
                self.media_problem(problem.media, &problem.message);
            }
        }
    }

    fn media_problem(&mut self, media: MediaId, message: &str) {
        // Everything else is shown by the badge, or is about to be.
        if self.media_status(media) == Some(MediaStatus::Ready) {
            let name = self.media_name(media);
            self.notify(
                Some(NoticeKey::Media(media)),
                NoticeArea::Timeline,
                NoticeLevel::Warning,
                format!("{name} can't be played properly: {message}"),
            );
        }
    }
}
