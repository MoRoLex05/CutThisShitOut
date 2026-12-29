//! What the editing commands share: cutting and reshaping clips, tidying up after an edit, finding a clip's
//! sequence and saying why an edit is refused.
//!
//! Video clip edges stay on the frame grid because callers pass grid times; nothing here snaps a range.

use std::collections::{BTreeMap, BTreeSet};

use super::EditError;
use crate::id::{ClipId, IdGen, LinkId, MediaId, TrackId};
use crate::model::{Clip, MediaSource, Project, Sequence, Timing};
use crate::snap::whole_frames;
use crate::time::{Time, TimeRange};
use crate::validate::source_length;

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
    Ok(sequence.link_members(found))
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

/// Why a clip's edges move. It decides what happens to the fades and to a timing the source cannot give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reshape {
    /// The clip is cut or overwritten. An edge that moves loses its fade; the others are clamped to the new
    /// length. Refused if the source cannot give the range.
    Cut,
    /// An edge is dragged, or a move stretches the clip. Both fades stay, clamped to the new length. A still
    /// pulled out for days can run out of source times, but they mean nothing there, so it keeps its timing.
    Stretch,
    /// The frame grid changed. Fades as for [`Reshape::Stretch`], but refused like [`Reshape::Cut`], because
    /// a short sound can be left with no length at all.
    Regrid,
}

/// Cuts a clip down to `range`, keeping the picture where it is.
pub(super) fn reshape(
    sequence: &mut Sequence,
    id: ClipId,
    range: TimeRange,
) -> Result<(), EditError> {
    let clip = sequence
        .clips
        .get_mut(&id)
        .ok_or(EditError::ClipNotFound(id))?;
    *clip = reshaped(clip, range, Reshape::Cut)?;
    Ok(())
}

/// The clip covering `range` instead, with the picture where it was.
pub(super) fn reshaped(clip: &Clip, range: TimeRange, why: Reshape) -> Result<Clip, EditError> {
    let old = covered(clip)?;
    let mut new = clip.clone();
    match clip.timing_for_range(range) {
        Some(timing) => new.timing = timing,
        None if why == Reshape::Stretch => {}
        None => return refused("This clip cannot be cut there"),
    }
    new.start = range.start;
    new.duration = range.duration()?;
    if why == Reshape::Cut {
        if range.start != old.start {
            new.fades.fade_in = Time::ZERO;
        }
        if range.end != old.end {
            new.fades.fade_out = Time::ZERO;
        }
    } else if let Timing::Play { source_in, .. } = &mut new.timing {
        // Stills and text have no source start to respect, and rounding can leave -1 tick.
        *source_in = (*source_in).max(Time::ZERO);
    }
    new.fades.fade_in = new.fades.fade_in.min(new.duration);
    new.fades.fade_out = new.fades.fade_out.min(new.duration);
    Ok(new)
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
    let left = reshaped(clip, left, Reshape::Cut)?;
    let mut right = reshaped(clip, right, Reshape::Cut)?;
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
        let Some(id) = clip.content.media() else {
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
        left.end() == right.start && t.duration <= left.duration.min(right.duration)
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
    if sequence.tracks().any(|t| t.id == track && t.locked) {
        return refused(&format!("Track {} is locked", track_name(sequence, track)));
    }
    Ok(())
}

pub(super) fn refused<T>(why: &str) -> Result<T, EditError> {
    Err(EditError::Refused(why.to_owned()))
}

/// The sequence that holds `clip`, and the media list.
pub(super) fn sequence_of_clip(
    project: &mut Project,
    clip: ClipId,
) -> Result<(&mut Sequence, &BTreeMap<MediaId, MediaSource>), EditError> {
    let sequence = project
        .sequences
        .values_mut()
        .find(|s| s.clips.contains_key(&clip))
        .ok_or(EditError::ClipNotFound(clip))?;
    Ok((sequence, &project.media))
}

/// The sequence that has `track`.
pub(super) fn sequence_of_track(
    project: &mut Project,
    track: TrackId,
) -> Result<&mut Sequence, EditError> {
    project
        .sequences
        .values_mut()
        .find(|s| s.tracks().any(|t| t.id == track))
        .ok_or(EditError::TrackNotFound(track))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::place::new_sequence;
    use crate::id::{SequenceId, SequentialIds, TransitionId};
    use crate::model::{
        ClipContent, Fades, Look, Speed, TextSpec, Track, Transition, TransitionKind,
    };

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
}
