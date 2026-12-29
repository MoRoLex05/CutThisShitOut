//! Putting clips on the timeline, and the canvas and frame rate the first media brings along.

use std::collections::BTreeMap;

use super::tools::{check_unlocked, clear_range, refused};
use super::{EditError, Outcome, settings};
use crate::id::{ClipId, IdGen, LinkId, MediaId, SequenceId, TrackId};
use crate::model::{
    Clip, ClipContent, Color, Fades, Look, MediaKind, MediaSource, Mix, Project, Sequence,
    SequenceSettings, Speed, Timing, Track,
};
use crate::time::{FrameRate, Time, TimeRange};
use crate::validate::MAX_CANVAS_SIDE;
use crate::validate::source_length;

/// How long a still image lasts when it is put on the timeline.
const STILL_SECONDS: i64 = 5;

pub(super) fn add_to_timeline(
    project: &mut Project,
    ids: &mut dyn IdGen,
    media: MediaId,
    at: Time,
) -> Result<Outcome, EditError> {
    let source = project
        .media
        .get(&media)
        .ok_or(EditError::MediaNotFound(media))?
        .clone();
    if at < Time::ZERO {
        return refused("Clips cannot start before the beginning of the timeline");
    }
    let has_picture = source.kind != MediaKind::Audio && source.probe.video.is_some();
    let has_sound = matches!(source.kind, MediaKind::Video | MediaKind::Audio)
        && !source.probe.audio.is_empty();
    if !has_picture && !has_sound {
        return refused(&format!("{} has no picture and no sound", source.name));
    }

    if project.sequence().is_none() {
        let id = SequenceId::generate(ids);
        project.sequences.insert(id, new_sequence(id)?);
    }
    if has_picture {
        apply_first_media_settings(project, &source)?;
    }
    let Some(sequence) = project.sequence_mut() else {
        return refused("The project has no timeline");
    };
    let rate = sequence.settings.frame_rate;
    let start = at.snap_to_frame(rate)?;

    let length = match source.kind {
        MediaKind::Image => Time::from_seconds(STILL_SECONDS)?,
        _ => source_length(&source)
            .filter(|length| *length > Time::ZERO)
            .ok_or_else(|| {
                EditError::Refused(format!("The length of {} is unknown", source.name))
            })?,
    };
    let mut timing = Timing::Play {
        source_in: Time::ZERO,
        speed: Speed::default(),
        repeat: None,
    };
    let duration = if has_picture {
        let frames = length.frame_floor(rate);
        // A source shorter than one frame is held as a still picture.
        if frames == 0 && source.kind != MediaKind::Image {
            timing = Timing::Freeze { at: Time::ZERO };
        }
        let first = start.frame_floor(rate);
        Time::from_frame(first.saturating_add(frames.max(1)), rate)?.checked_sub(start)?
    } else {
        length
    };

    let mut targets = Vec::new();
    if has_picture {
        targets.push((
            first_track(&mut sequence.video_tracks, ids),
            ClipContent::Visual {
                media,
                look: Look::default(),
            },
        ));
    }
    if has_sound {
        targets.push((
            first_track(&mut sequence.audio_tracks, ids),
            ClipContent::Audio {
                media,
                stream: 0,
                mix: Mix::default(),
            },
        ));
    }
    let tracks: Vec<TrackId> = targets.iter().map(|(track, _)| *track).collect();
    for &track in &tracks {
        check_unlocked(sequence, track)?;
    }
    let range = TimeRange::from_start_duration(start, duration)?;
    clear_range(sequence, ids, &tracks, range)?;

    let link = (targets.len() > 1).then(|| LinkId::generate(ids));
    let mut outcome = Outcome::default();
    for (track, content) in targets {
        let id = ClipId::generate(ids);
        let clip = Clip {
            id,
            track,
            start,
            duration,
            link,
            content,
            timing: timing.clone(),
            fades: Fades::default(),
            effects: Vec::new(),
        };
        sequence.clips.insert(id, clip);
        outcome.select.push(id);
    }
    Ok(outcome)
}

pub(super) fn new_sequence(id: SequenceId) -> Result<Sequence, EditError> {
    Ok(Sequence {
        id,
        name: "Main".to_owned(),
        settings: SequenceSettings {
            width: 1920,
            height: 1080,
            frame_rate: FrameRate::from_integer(30)?,
            sample_rate: 48000,
            background: Color::default(),
        },
        video_tracks: Vec::new(),
        audio_tracks: Vec::new(),
        clips: BTreeMap::new(),
        transitions: BTreeMap::new(),
    })
}

/// The first video on a timeline sets canvas and frame rate. A picture on an empty timeline sets the canvas.
fn apply_first_media_settings(
    project: &mut Project,
    source: &MediaSource,
) -> Result<(), EditError> {
    let Some(video) = &source.probe.video else {
        return Ok(());
    };
    let Some(sequence) = project.sequences.values_mut().next() else {
        return Ok(());
    };
    let is_video = source.kind == MediaKind::Video;
    let applies = if is_video {
        !sequence.clips.values().any(|clip| {
            matches!(&clip.content, ClipContent::Visual { media, .. }
                if project.media.get(media).is_some_and(|m| m.kind == MediaKind::Video))
        })
    } else {
        sequence.clips.is_empty()
    };
    if !applies {
        return Ok(());
    }
    let mut new = sequence.settings.clone();
    if video.width > 0 && video.height > 0 {
        (new.width, new.height) = if matches!(video.rotation, 90 | 270) {
            (video.height, video.width)
        } else {
            (video.width, video.height)
        };
        (new.width, new.height) = fit_canvas(new.width, new.height);
    }
    if is_video && let Some(nominal) = video.nominal_rate {
        new.frame_rate = standard_rate(nominal)?;
    }
    settings::apply(sequence, &project.media, &new)
}

/// Shrinks a size over the canvas limit, keeping its shape. The encoder needs even numbers.
fn fit_canvas(width: u32, height: u32) -> (u32, u32) {
    let long = width.max(height);
    if long <= MAX_CANVAS_SIDE {
        return (width, height);
    }
    let fit = |side: u32| {
        let side = u64::from(side) * u64::from(MAX_CANVAS_SIDE) / u64::from(long);
        // At most MAX_CANVAS_SIDE, so it fits.
        (side as u32 & !1).max(2)
    };
    (fit(width), fit(height))
}

/// The standard rate for a file's average rate. An NTSC rate only for a file that really has it, so that a
/// phone's variable 29.7 fps becomes 30.
fn standard_rate(nominal: FrameRate) -> Result<FrameRate, EditError> {
    let fps = |rate: FrameRate| rate.as_f64();
    let wanted = fps(nominal);
    for base in [24, 30, 60] {
        let ntsc = FrameRate::from_fraction(base * 1000, 1001)?;
        if (fps(ntsc) - wanted).abs() < 0.01 {
            return Ok(ntsc);
        }
    }
    let mut best = 30u32;
    for rate in [15u32, 24, 25, 30, 48, 50, 60, 90, 100, 120, 240] {
        // `<=`: a tie goes to the higher rate.
        if (f64::from(rate) - wanted).abs() <= (f64::from(best) - wanted).abs() {
            best = rate;
        }
    }
    Ok(FrameRate::from_integer(best)?)
}

/// The id of V1 or A1, creating the track if there is none.
fn first_track(tracks: &mut Vec<Track>, ids: &mut dyn IdGen) -> TrackId {
    if tracks.is_empty() {
        tracks.push(Track::new(TrackId::generate(ids)));
    }
    tracks[0].id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_pictures_get_a_canvas_that_fits() {
        assert_eq!(fit_canvas(16384, 101), (16384, 101));
        assert_eq!(fit_canvas(32768, 16386), (16384, 8192));
        assert_eq!(fit_canvas(1, 100_000), (2, 16384));
        assert_eq!(fit_canvas(u32::MAX, u32::MAX), (16384, 16384));
    }

    #[test]
    fn average_rates_become_standard_rates() {
        let rate = |n, d| FrameRate::from_fraction(n, d).unwrap();
        for (nominal, expected) in [
            (rate(297, 10), rate(30, 1)),
            (rate(30000, 1001), rate(30000, 1001)),
            (rate(2997, 100), rate(30000, 1001)),
            (rate(2390, 100), rate(24, 1)),
            (rate(599, 10), rate(60, 1)),
            (rate(10, 1), rate(15, 1)),
        ] {
            assert_eq!(standard_rate(nominal).unwrap(), expected, "{nominal:?}");
        }
    }
}
