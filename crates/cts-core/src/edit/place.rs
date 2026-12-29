//! Putting clips on the timeline, and the helpers every command that moves edges shares.
//!
//! Video clip edges stay on the frame grid because callers pass grid times; nothing here snaps a range.

use std::collections::{BTreeMap, BTreeSet};

use super::{EditError, Outcome, settings};
use crate::id::{ClipId, IdGen, LinkId, MediaId, SequenceId, TrackId};
use crate::model::{
    Clip, ClipContent, Color, Fades, Look, MediaKind, MediaSource, Mix, Project, Sequence,
    SequenceSettings, Speed, Timing, Track,
};
use crate::snap::whole_frames;
use crate::time::{FrameRate, Rational, Time, TimeRange};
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

    if project.sequences.is_empty() {
        let id = SequenceId::generate(ids);
        project.sequences.insert(id, new_sequence(id)?);
    }
    if has_picture {
        apply_first_media_settings(project, &source)?;
    }
    let media_by_id = &project.media;
    let Some(sequence) = project.sequences.values_mut().next() else {
        return refused("The project has no timeline");
    };
    let rate = sequence.settings.frame_rate;
    let start = at.snap_to_frame(rate)?;

    let length = match source.kind {
        MediaKind::Image => Time::from_seconds(STILL_SECONDS)?,
        _ => media_by_id
            .get(&media)
            .and_then(source_length)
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

fn new_sequence(id: SequenceId) -> Result<Sequence, EditError> {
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
    let fps = |rate: Rational| *rate.numer() as f64 / *rate.denom() as f64;
    let wanted = fps(nominal.as_rational());
    for base in [24, 30, 60] {
        let ntsc = FrameRate::from_fraction(base * 1000, 1001)?;
        if (fps(ntsc.as_rational()) - wanted).abs() < 0.01 {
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

/// Overwrite: removes `range` from the clips on `tracks`. Clips are shortened, split or deleted, nothing else
/// moves. Link partners, on whatever track, lose the same time. The right-hand pieces of a clip cut in the
/// middle get new ids, and a new link of their own.
///
/// `range` should lie on the frame grid. Refused if a clip that would change is on a locked track.
pub fn clear_range(
    sequence: &mut Sequence,
    ids: &mut dyn IdGen,
    tracks: &[TrackId],
    range: TimeRange,
) -> Result<(), EditError> {
    if range.is_empty() {
        return Ok(());
    }
    // One unit per link group or single clip that is hit, with the time it loses.
    let mut units: BTreeMap<ClipId, (BTreeSet<ClipId>, TimeRange)> = BTreeMap::new();
    for clip in sequence.clips.values() {
        if !tracks.contains(&clip.track) {
            continue;
        }
        let Some(lost) = covered(clip)?.intersection(range) else {
            continue;
        };
        // Sound can end between two frames. The picture linked to it must still be cut on the grid.
        let frames = whole_frames(lost, sequence.settings.frame_rate);
        let lost = frames.intersection(range).unwrap_or(lost);
        let members = link_members(sequence, clip.id)?;
        let key = members.first().copied().unwrap_or(clip.id);
        let unit = units
            .entry(key)
            .or_insert_with(|| (members.into_iter().collect(), lost));
        unit.1.start = unit.1.start.min(lost.start);
        unit.1.end = unit.1.end.max(lost.end);
    }

    for (members, lost) in units.into_values() {
        let mut right_side = Vec::new();
        let mut cut_in_two = false;
        for id in members {
            let clip = sequence.clips.get(&id).ok_or(EditError::ClipNotFound(id))?;
            let span = covered(clip)?;
            let (before, after) = (span.start < lost.start, span.end > lost.end);
            if !span.overlaps(lost) {
                if after {
                    right_side.push(id);
                }
                continue;
            }
            check_unlocked(sequence, clip.track)?;
            let left = TimeRange {
                start: span.start,
                end: lost.start,
            };
            let right = TimeRange {
                start: lost.end,
                end: span.end,
            };
            match (before, after) {
                (false, false) => {
                    sequence.clips.remove(&id);
                }
                (true, false) => reshape(sequence, id, left)?,
                (false, true) => {
                    reshape(sequence, id, right)?;
                    right_side.push(id);
                }
                (true, true) => {
                    right_side.push(cut(sequence, ids, id, left, right)?);
                    cut_in_two = true;
                }
            }
        }
        if cut_in_two {
            relink(sequence, ids, &right_side);
        }
    }
    tidy(sequence);
    Ok(())
}

/// The time a clip covers.
pub(super) fn covered(clip: &Clip) -> Result<TimeRange, EditError> {
    Ok(TimeRange::from_start_duration(clip.start, clip.duration)?)
}

/// The clip and its link partners, in id order.
pub(super) fn link_members(sequence: &Sequence, clip: ClipId) -> Result<Vec<ClipId>, EditError> {
    let found = sequence
        .clips
        .get(&clip)
        .ok_or(EditError::ClipNotFound(clip))?;
    Ok(found
        .link
        .map_or_else(|| vec![clip], |link| sequence.link_group(link)))
}

/// Gives the clips a new shared link. A lone clip is left to [`tidy`].
pub(super) fn relink(sequence: &mut Sequence, ids: &mut dyn IdGen, clips: &[ClipId]) {
    let link = LinkId::generate(ids);
    for id in clips {
        if let Some(clip) = sequence.clips.get_mut(id) {
            clip.link = Some(link);
        }
    }
}

/// Moves a clip's edges to `range`, keeping the picture where it is.
pub(super) fn reshape(
    sequence: &mut Sequence,
    id: ClipId,
    range: TimeRange,
) -> Result<(), EditError> {
    let clip = sequence
        .clips
        .get_mut(&id)
        .ok_or(EditError::ClipNotFound(id))?;
    *clip = reshaped(clip, range)?;
    Ok(())
}

/// The clip covering `range` instead. An edge that moves loses its fade.
pub(super) fn reshaped(clip: &Clip, range: TimeRange) -> Result<Clip, EditError> {
    let old = covered(clip)?;
    let timing = clip
        .timing_for_range(range)
        .ok_or_else(|| EditError::Refused("This clip cannot be cut there".to_owned()))?;
    let mut new = clip.clone();
    new.timing = timing;
    new.start = range.start;
    new.duration = range.duration()?;
    if range.start != old.start {
        new.fades.fade_in = Time::ZERO;
    }
    if range.end != old.end {
        new.fades.fade_out = Time::ZERO;
    }
    clamp_fades(&mut new);
    Ok(new)
}

pub(super) fn clamp_fades(clip: &mut Clip) {
    clip.fades.fade_in = clip.fades.fade_in.min(clip.duration);
    clip.fades.fade_out = clip.fades.fade_out.min(clip.duration);
}

/// Turns one clip into two: `left` keeps the id, `right` is returned under a new one. The link is copied.
pub(super) fn cut(
    sequence: &mut Sequence,
    ids: &mut dyn IdGen,
    id: ClipId,
    left: TimeRange,
    right: TimeRange,
) -> Result<ClipId, EditError> {
    let clip = sequence.clips.get(&id).ok_or(EditError::ClipNotFound(id))?;
    let left = reshaped(clip, left)?;
    let mut right = reshaped(clip, right)?;
    right.id = ClipId::generate(ids);
    let new_id = right.id;
    // A transition at the clip's end now belongs to the right part.
    for transition in sequence.transitions.values_mut() {
        if transition.left == id {
            transition.left = new_id;
        }
    }
    sequence.clips.insert(id, left);
    sequence.clips.insert(new_id, right);
    Ok(new_id)
}

/// At speeds like 13/11, moving a clip can make it read one tick (4 ps) past the end of its source, and cutting
/// it afterwards a second one, which validation refuses. Such a clip starts one source tick earlier instead.
pub(super) fn absorb_rounding(project: &mut Project) {
    let one = Time::from_ticks(1);
    let media = &project.media;
    let sequences = project.sequences.values_mut();
    for clip in sequences.flat_map(|s| s.clips.values_mut()) {
        let (ClipContent::Visual { media: id, .. } | ClipContent::Audio { media: id, .. }) =
            clip.content
        else {
            continue;
        };
        let Timing::Play {
            source_in,
            speed,
            repeat: None,
        } = &mut clip.timing
        else {
            continue;
        };
        let Some(length) = media.get(&id).and_then(source_length) else {
            continue;
        };
        // The same end that validation computes, with the duration rounded up.
        let end = clip
            .duration
            .checked_neg()
            .and_then(|d| d.mul_rational_floor(speed.rate))
            .and_then(|span| source_in.checked_sub(span));
        let two_past = length.checked_add(Time::from_ticks(2));
        if *source_in > Time::ZERO && end.is_ok() && end == two_past {
            *source_in = source_in.checked_sub(one).unwrap_or(*source_in);
        }
    }
}

/// Clears links with only one clip left, and drops transitions whose clips are gone, no longer touch or are
/// too short.
pub(super) fn tidy(sequence: &mut Sequence) {
    let mut members: BTreeMap<LinkId, u32> = BTreeMap::new();
    for link in sequence.clips.values().filter_map(|clip| clip.link) {
        *members.entry(link).or_default() += 1;
    }
    for clip in sequence.clips.values_mut() {
        if clip.link.is_some_and(|link| members.get(&link) == Some(&1)) {
            clip.link = None;
        }
    }
    let clips = &sequence.clips;
    sequence.transitions.retain(|_, t| {
        let on_track = |id| clips.get(&id).filter(|c| c.track == t.track);
        let (Some(left), Some(right)) = (on_track(t.left), on_track(t.right)) else {
            return false;
        };
        left.start.checked_add(left.duration) == Ok(right.start)
            && t.duration <= left.duration.min(right.duration)
    });
}

/// "V1", "A2", or the name the user gave the track.
pub(super) fn track_name(sequence: &Sequence, track: TrackId) -> String {
    for (letter, tracks) in [('V', &sequence.video_tracks), ('A', &sequence.audio_tracks)] {
        if let Some(index) = tracks.iter().position(|t| t.id == track) {
            let name = tracks[index].name.clone();
            return name.unwrap_or_else(|| format!("{letter}{}", index + 1));
        }
    }
    track.to_string()
}

pub(super) fn check_unlocked(sequence: &Sequence, track: TrackId) -> Result<(), EditError> {
    let mut tracks = sequence.video_tracks.iter().chain(&sequence.audio_tracks);
    if tracks.any(|t| t.id == track && t.locked) {
        return refused(&format!("Track {} is locked", track_name(sequence, track)));
    }
    Ok(())
}

pub(super) fn refused<T>(why: &str) -> Result<T, EditError> {
    Err(EditError::Refused(why.to_owned()))
}

/// The sequence that holds `clip`.
pub(super) fn sequence_of_clip(
    project: &mut Project,
    clip: ClipId,
) -> Result<&mut Sequence, EditError> {
    project
        .sequences
        .values_mut()
        .find(|s| s.clips.contains_key(&clip))
        .ok_or(EditError::ClipNotFound(clip))
}

/// The sequence that has `track`.
pub(super) fn sequence_of_track(
    project: &mut Project,
    track: TrackId,
) -> Result<&mut Sequence, EditError> {
    project
        .sequences
        .values_mut()
        .find(|s| {
            s.video_tracks
                .iter()
                .chain(&s.audio_tracks)
                .any(|t| t.id == track)
        })
        .ok_or(EditError::TrackNotFound(track))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{SequentialIds, TransitionId};
    use crate::model::{TextSpec, Transition, TransitionKind};

    #[test]
    fn huge_pictures_get_a_canvas_that_fits() {
        assert_eq!(fit_canvas(16384, 101), (16384, 101));
        assert_eq!(fit_canvas(32768, 16386), (16384, 8192));
        assert_eq!(fit_canvas(1, 100_000), (2, 16384));
        assert_eq!(fit_canvas(u32::MAX, u32::MAX), (16384, 16384));
    }

    fn secs(seconds: i64) -> Time {
        Time::from_seconds(seconds).unwrap()
    }

    fn range(start: i64, end: i64) -> TimeRange {
        TimeRange::new(secs(start), secs(end)).unwrap()
    }

    fn clip(id: u64, track: u64, start: i64, end: i64, link: Option<u64>) -> Clip {
        Clip {
            id: ClipId::from_u64(id),
            track: TrackId::from_u64(track),
            start: secs(start),
            duration: secs(end - start),
            link: link.map(LinkId::from_u64),
            content: ClipContent::Text {
                text: TextSpec {
                    content: "x".to_owned(),
                },
                look: Look::default(),
            },
            timing: Timing::Play {
                source_in: secs(100),
                speed: Speed::default(),
                repeat: None,
            },
            fades: Fades {
                fade_in: secs(3),
                fade_out: secs(3),
            },
            effects: Vec::new(),
        }
    }

    fn sequence(clips: Vec<Clip>) -> Sequence {
        let mut sequence = new_sequence(SequenceId::from_u64(1)).unwrap();
        sequence.video_tracks = vec![Track::new(TrackId::from_u64(2))];
        sequence.audio_tracks = vec![Track::new(TrackId::from_u64(3))];
        sequence.clips = clips.into_iter().map(|c| (c.id, c)).collect();
        sequence
    }

    fn source_in(clip: &Clip) -> Time {
        match clip.timing {
            Timing::Play { source_in, .. } => source_in,
            Timing::Freeze { at } => at,
        }
    }

    #[test]
    fn a_middle_cut_splits_both_partners_and_links_the_right_pieces() {
        let mut s = sequence(vec![
            clip(10, 2, 0, 10, Some(5)),
            clip(11, 3, 0, 10, Some(5)),
        ]);
        let mut ids = SequentialIds::starting_at(100);
        let video = [TrackId::from_u64(2)];
        clear_range(&mut s, &mut ids, &video, range(2, 6)).unwrap();

        assert_eq!(s.clips.len(), 4);
        for track in [2, 3] {
            let parts = s.clips_on(TrackId::from_u64(track));
            assert_eq!(covered(parts[0]).unwrap(), range(0, 2));
            assert_eq!(covered(parts[1]).unwrap(), range(6, 10));
            assert_eq!(source_in(parts[1]), secs(106));
            assert_eq!(parts[0].fades.fade_in, secs(2), "clamped to the clip");
            assert_eq!(parts[0].fades.fade_out, Time::ZERO);
            assert_eq!(parts[1].fades.fade_in, Time::ZERO);
            assert_eq!(parts[1].fades.fade_out, secs(3));
        }
        let parts = s.clips_on(TrackId::from_u64(2));
        assert_eq!(parts[0].link, Some(LinkId::from_u64(5)));
        assert_ne!(parts[1].link, parts[0].link);
        assert_eq!(s.link_group(parts[1].link.unwrap()).len(), 2);
    }

    #[test]
    fn a_reversed_clip_changes_the_source_in_of_the_left_piece() {
        let mut reversed = clip(10, 2, 0, 10, None);
        if let Timing::Play { speed, .. } = &mut reversed.timing {
            speed.reverse = true;
        }
        let mut s = sequence(vec![reversed]);
        let track = [TrackId::from_u64(2)];
        clear_range(&mut s, &mut SequentialIds::new(), &track, range(4, 6)).unwrap();
        let parts = s.clips_on(track[0]);
        assert_eq!(source_in(parts[0]), secs(106));
        assert_eq!(source_in(parts[1]), secs(100));
    }

    #[test]
    fn tidy_drops_lonely_links_and_broken_transitions() {
        let mut s = sequence(vec![clip(10, 2, 0, 4, Some(5)), clip(11, 2, 4, 8, None)]);
        let id = TransitionId::from_u64(7);
        let transition = Transition {
            id,
            track: TrackId::from_u64(2),
            left: ClipId::from_u64(10),
            right: ClipId::from_u64(11),
            kind: TransitionKind::CrossFade,
            duration: secs(1),
        };
        s.transitions.insert(id, transition);
        tidy(&mut s);
        assert_eq!(s.clips[&ClipId::from_u64(10)].link, None);
        assert_eq!(s.transitions.len(), 1);
        reshape(&mut s, ClipId::from_u64(11), range(5, 8)).unwrap();
        tidy(&mut s);
        assert!(s.transitions.is_empty());
    }

    #[test]
    fn a_locked_track_is_not_cut() {
        let mut s = sequence(vec![clip(10, 2, 0, 4, Some(5)), clip(11, 3, 0, 4, Some(5))]);
        s.audio_tracks[0].locked = true;
        let video = [TrackId::from_u64(2)];
        let error = clear_range(&mut s, &mut SequentialIds::new(), &video, range(1, 2));
        assert_eq!(error, refused("Track A1 is locked"));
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
