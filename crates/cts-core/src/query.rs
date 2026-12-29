//! What the preview, the export and the audio mixer ask a sequence (ADR 0003, ADR 0005 section 8).
//!
//! Preview and export use the same functions, so they agree frame for frame.

use crate::id::{ClipId, MediaId, TrackId};
use crate::model::{Clip, ClipContent, Sequence, SourceRun};
use crate::time::Time;

/// A clip that is visible or audible at the time asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveItem {
    pub clip: ClipId,
    pub track: TrackId,
    /// Picture, audio or text, with media id, audio stream, look and mix.
    pub content: ClipContent,
    /// The exact source time. Show the frame with the largest timestamp at or before it.
    pub source_time: Time,
    /// How source time continues from here. The mixer can render up to `run.timeline.end`, then asks again.
    pub run: SourceRun,
    /// Fade strength at this moment, 0.0 to 1.0. Multiply it into the opacity or the volume. For a value per
    /// sample use [`Clip::fade_at`].
    pub fade: f32,
}

impl ActiveItem {
    fn new(clip: &Clip, t: Time) -> Option<ActiveItem> {
        Some(ActiveItem {
            clip: clip.id,
            track: clip.track,
            content: clip.content.clone(),
            source_time: clip.source_time_at(t)?,
            run: clip.source_run_at(t)?,
            fade: clip.fade_at(t),
        })
    }

    /// The media file this item reads. `None` for text.
    pub fn media(&self) -> Option<MediaId> {
        match self.content {
            ClipContent::Visual { media, .. } | ClipContent::Audio { media, .. } => Some(media),
            ClipContent::Text { .. } => None,
        }
    }

    /// True for an audio clip that is muted. It is still listed, so the engine can keep its decoder ready.
    pub fn is_muted(&self) -> bool {
        matches!(&self.content, ClipContent::Audio { mix, .. } if mix.muted)
    }
}

impl Sequence {
    /// Everything visible or audible at `t`: video tracks from the bottom layer up, then audio tracks. Clips
    /// on disabled tracks are left out; muted audio clips are included ([`ActiveItem::is_muted`]).
    pub fn active_at(&self, t: Time) -> Vec<ActiveItem> {
        let mut found: Vec<(usize, ActiveItem)> = self
            .clips
            .values()
            .filter_map(|clip| {
                let mut tracks = self.video_tracks.iter().chain(&self.audio_tracks);
                let layer = tracks.position(|track| track.id == clip.track && track.enabled)?;
                Some((layer, ActiveItem::new(clip, t)?))
            })
            .collect();
        // Stable, so clips that overlap on one track (an invalid project) stay in id order.
        found.sort_by_key(|(layer, _)| *layer);
        found.into_iter().map(|(_, item)| item).collect()
    }

    /// The next clip start or end after `t` on any track, disabled ones included. `None` after the last one.
    pub fn next_boundary_after(&self, t: Time) -> Option<Time> {
        self.clips
            .values()
            .flat_map(|clip| [Some(clip.start), clip.start.checked_add(clip.duration).ok()])
            .flatten()
            .filter(|edge| *edge > t)
            .min()
    }
}
