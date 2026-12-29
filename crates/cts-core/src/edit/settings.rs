//! Canvas, frame rate and background. A new frame rate moves picture edges onto the new grid.

use std::collections::{BTreeMap, HashMap};

use super::place::{check_unlocked, clamp_fades, covered, link_members, refused, reshaped, tidy};
use super::{EditError, Outcome};
use crate::id::{ClipId, MediaId};
use crate::model::{Clip, ClipContent, MediaSource, Project, Sequence, SequenceSettings, Timing};
use crate::time::{FrameRate, Time, TimeRange};
use crate::validate::MAX_CANVAS_SIDE;
use crate::validate::source_length;

pub(super) fn set(project: &mut Project, new: &SequenceSettings) -> Result<Outcome, EditError> {
    let Some(sequence) = project.sequences.values_mut().next() else {
        return refused("The project has no timeline yet");
    };
    apply(sequence, &project.media, new)?;
    Ok(Outcome::default())
}

pub(super) fn apply(
    sequence: &mut Sequence,
    media: &BTreeMap<MediaId, MediaSource>,
    new: &SequenceSettings,
) -> Result<(), EditError> {
    if new.width == 0 || new.height == 0 || new.sample_rate == 0 {
        return refused("Canvas size and sample rate must not be 0");
    }
    if new.width > MAX_CANVAS_SIDE || new.height > MAX_CANVAS_SIDE {
        return refused("The canvas is too large");
    }
    let regrid = sequence.settings.frame_rate != new.frame_rate;
    sequence.settings = new.clone();
    if regrid {
        snap_edges(sequence, media, new.frame_rate)?;
    }
    Ok(())
}

fn is_picture(clip: &Clip) -> bool {
    !matches!(clip.content, ClipContent::Audio { .. })
}

/// The frame start at or after `t`.
fn frame_ceil(t: Time, rate: FrameRate) -> Result<Time, EditError> {
    let floor = Time::from_frame(t.frame_floor(rate), rate)?;
    if floor >= t {
        return Ok(floor);
    }
    Ok(Time::from_frame(
        t.frame_floor(rate).saturating_add(1),
        rate,
    )?)
}

fn frame_down(t: Time, rate: FrameRate) -> Result<Time, EditError> {
    Ok(Time::from_frame(t.frame_floor(rate), rate)?)
}

/// Snaps the edges of every picture clip to the grid of `rate`, earliest first. Link partners get the same
/// change at both edges, so they stay in step. Audio without a picture keeps its edges and is never covered.
///
/// Where the source has no material for a snapped edge, the clip slips by less than a frame instead, or ends
/// a frame early; a picture that touched it follows, so no black frame appears between them.
fn snap_edges(
    sequence: &mut Sequence,
    media: &BTreeMap<MediaId, MediaSource>,
    rate: FrameRate,
) -> Result<(), EditError> {
    let old = sequence.clone();
    let mut pictures: Vec<&Clip> = old.clips.values().filter(|c| is_picture(c)).collect();
    pictures.sort_by_key(|c| (c.start, c.id));
    let mut new_ends: HashMap<ClipId, Time> = HashMap::new();
    let mut done: HashMap<ClipId, Clip> = HashMap::new();

    for reference in pictures {
        if done.contains_key(&reference.id) {
            continue;
        }
        let members = link_members(&old, reference.id)?;
        let span = covered(reference)?;
        // Bounds on the reference clip's new edges, from all members.
        let (mut lower, mut upper) = (Time::ZERO, Time::MAX);
        let (mut earliest, mut latest) = (None::<Time>, None::<Time>);
        let mut touching = None;
        for id in &members {
            let member = &old.clips[id];
            let own = covered(member)?;
            let to_start = span.start.checked_sub(own.start)?;
            let to_end = span.end.checked_sub(own.end)?;
            let track = old.clips_on(member.track);
            let index = track.iter().position(|c| c.id == *id).unwrap_or(0);
            if let Some(previous) = index.checked_sub(1).map(|i| track[i]) {
                let old_end = covered(previous)?.end;
                let end = *new_ends.get(&previous.id).unwrap_or(&old_end);
                lower = lower.max(end.checked_add(to_start)?);
                if *id == reference.id && is_picture(previous) && old_end == own.start {
                    touching = Some(end);
                }
            }
            // Audio without a picture does not move.
            if let Some(next) = track.get(index + 1)
                && !link_members(&old, next.id)?
                    .iter()
                    .any(|n| is_picture(&old.clips[n]))
            {
                upper = upper.min(next.start.checked_add(to_end)?);
            }
            let length = match member.content {
                ClipContent::Visual { media: m, .. } | ClipContent::Audio { media: m, .. } => {
                    media.get(&m).and_then(source_length)
                }
                ClipContent::Text { .. } => None,
            };
            let limits = member.source_trim_limits(length);
            if let Some(limit) = limits.earliest_start {
                let limit = limit.checked_add(to_start)?;
                earliest = Some(earliest.map_or(limit, |e| e.max(limit)));
            }
            if let Some(limit) = limits.latest_end {
                let limit = limit.checked_add(to_end)?;
                latest = Some(latest.map_or(limit, |l| l.min(limit)));
            }
        }

        let start = match touching {
            Some(end) => end,
            None => span
                .start
                .snap_to_frame(rate)?
                .max(frame_ceil(lower, rate)?),
        };
        let one_frame = Time::from_frame(start.frame_floor(rate).saturating_add(1), rate)?;
        let mut end = span.end.snap_to_frame(rate)?.max(one_frame);
        if upper != Time::MAX {
            end = end.min(frame_down(upper, rate)?);
        }
        if let (Some(earliest), Some(latest)) = (earliest, latest) {
            let room = latest.checked_sub(earliest)?;
            if end.checked_sub(start)? > room {
                end = frame_down(start.checked_add(room)?, rate)?;
            }
        }
        if end < one_frame {
            return refused("A clip is too short for the new frame rate");
        }
        // How far the clip has to slip so that the source covers the new edges.
        let slip = match (earliest, latest) {
            (Some(earliest), _) if start < earliest => start.checked_sub(earliest)?,
            (_, Some(latest)) if end > latest => end.checked_sub(latest)?,
            _ => Time::ZERO,
        };

        for id in &members {
            let mut member = old.clips[id].clone();
            let own = covered(&member)?;
            let range = TimeRange::new(
                own.start.checked_add(start.checked_sub(span.start)?)?,
                own.end.checked_add(end.checked_sub(span.end)?)?,
            )?;
            if range != own {
                check_unlocked(&old, member.track)?;
                member.start = member.start.checked_add(slip)?;
                let fades = member.fades.clone();
                member = reshaped(&member, range)?;
                member.fades = fades;
                clamp_fades(&mut member);
                // Text and stills have no source start to respect, and rounding can leave -1 tick.
                if let Timing::Play { source_in, .. } = &mut member.timing {
                    *source_in = (*source_in).max(Time::ZERO);
                }
            }
            new_ends.insert(*id, range.end);
            done.insert(*id, member);
        }
    }
    sequence.clips.extend(done);
    tidy(sequence);
    Ok(())
}

#[cfg(test)]
mod tests {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    use super::*;
    use crate::edit::Command;
    use crate::id::SequentialIds;
    use crate::model::{Fingerprint, MediaKind, Probe, QuickHash, RelPath, VideoInfo};

    fn source(id: u64, length: Time) -> MediaSource {
        MediaSource {
            id: MediaId::from_u64(id),
            name: "a.mp4".to_owned(),
            path: RelPath::new("media/a.mp4"),
            imported_from: None,
            fingerprint: Fingerprint {
                size: 1,
                quick_hash: QuickHash::from_bytes([0; 32]),
            },
            kind: MediaKind::Video,
            probe: Probe {
                duration: Some(length),
                video: Some(VideoInfo {
                    width: 640,
                    height: 480,
                    rotation: 0,
                    mirrored: false,
                    time_base: crate::time::Rational::new(1, 90000),
                    nominal_rate: None,
                    variable_rate: false,
                    pixel_format: None,
                    bit_depth: None,
                    hdr: false,
                }),
                audio: vec![crate::model::AudioInfo {
                    sample_rate: 48000,
                    channels: 2,
                }],
            },
        }
    }

    /// Whole sources placed end to end and cut up, then moved through many frame rates: the result stays
    /// valid, clips that touched still touch, and linked pairs keep equal edges.
    #[test]
    fn many_rate_changes_keep_the_timeline_tight_and_valid() {
        let rates = [
            (24, 1),
            (25, 1),
            (30, 1),
            (60, 1),
            (30000, 1001),
            (24000, 1001),
        ];
        for seed in 0..200 {
            let mut rng = StdRng::seed_from_u64(seed);
            let mut ids = SequentialIds::starting_at(1000);
            let mut project = Project::new("t");
            let mut end = Time::ZERO;
            for media in 0..4 {
                let length =
                    Time::from_ticks(rng.random_range(1..6) * Time::TICKS_PER_SECOND / 3 + 12_345);
                let add = Command::AddMedia {
                    media: source(media + 1, length),
                };
                add.apply(&mut project, &mut ids).unwrap();
                let place = Command::AddToTimeline {
                    media: MediaId::from_u64(media + 1),
                    at: end,
                };
                let added = place.apply(&mut project, &mut ids).unwrap().select;
                let sequence = project.sequences.values().next().unwrap();
                end = covered(&sequence.clips[&added[0]]).unwrap().end;
            }
            for _ in 0..8 {
                let sequence = project.sequences.values().next().unwrap();
                let mut settings = sequence.settings.clone();
                let (n, d) = rates[rng.random_range(0..rates.len())];
                settings.frame_rate = FrameRate::from_fraction(n, d).unwrap();
                let change = Command::SetSequenceSettings { settings };
                change.apply(&mut project, &mut ids).unwrap();
                project
                    .validate()
                    .unwrap_or_else(|e| panic!("{seed}: {e:?}"));

                let sequence = project.sequences.values().next().unwrap();
                let video = sequence.clips_on(sequence.video_tracks[0].id);
                for pair in video.windows(2) {
                    assert_eq!(covered(pair[0]).unwrap().end, pair[1].start, "seed {seed}");
                }
                for clip in video {
                    let span = covered(clip).unwrap();
                    let rate = sequence.settings.frame_rate;
                    assert_eq!(span.end.snap_to_frame(rate).unwrap(), span.end);
                    for id in sequence.link_group(clip.link.unwrap()) {
                        assert_eq!(covered(&sequence.clips[&id]).unwrap(), span, "seed {seed}");
                    }
                }
            }
        }
    }
}
