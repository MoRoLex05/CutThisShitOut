//! The rules a project always keeps (ADR 0005, section 7).
//!
//! [`Project::validate`] runs after every edit and after loading a file. It never panics, whatever values the
//! project holds.
//!
//! Rule 7 (video clip edges on the frame grid) is deliberately not checked here: the editing commands keep it,
//! and a hand-edited file with an off-grid value must still open.

use std::collections::{BTreeMap, BTreeSet};

use crate::id::{ClipId, LinkId, MediaId, SequenceId, TrackId, TransitionId};
use crate::model::{
    Clip, ClipContent, MediaKind, MediaSource, Project, Sequence, Timing, is_positive_rational,
};
use crate::time::Time;

/// How far a clip may read past the end of its source. Rounding time × speed can leave one tick too many.
const ROUNDING_SURPLUS: Time = Time::from_ticks(1);

/// The longest canvas side. Bigger frames would need gigabytes each, and a failed allocation ends the program.
pub const MAX_CANVAS_SIDE: u32 = 16384;

/// One broken rule.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    /// A map key differs from the id inside its value. Ids are shown as text, e.g. `what` = `"clip"`.
    #[error("the {what} stored under id {key} says its id is {id}")]
    KeyMismatch {
        what: &'static str,
        key: String,
        id: String,
    },
    #[error("sequence {sequence}: the canvas size {width}x{height} must not be 0")]
    ZeroCanvas {
        sequence: SequenceId,
        width: u32,
        height: u32,
    },
    #[error(
        "sequence {sequence}: the canvas size {width}x{height} is over {MAX_CANVAS_SIDE} per side"
    )]
    HugeCanvas {
        sequence: SequenceId,
        width: u32,
        height: u32,
    },
    #[error("sequence {sequence}: the sample rate must not be 0")]
    ZeroSampleRate { sequence: SequenceId },
    #[error("sequence {sequence} has more than one track with id {track}")]
    DuplicateTrack {
        sequence: SequenceId,
        track: TrackId,
    },
    #[error("clip {clip} on track {track} has a fade shorter than 0")]
    NegativeFade { clip: ClipId, track: TrackId },
    #[error("media {media}: rotation {rotation} is not 0, 90, 180 or 270 degrees")]
    BadRotation { media: MediaId, rotation: u32 },

    /// Rule 1.
    #[error("clips {first} and {second} overlap on track {track}")]
    Overlap {
        track: TrackId,
        first: ClipId,
        second: ClipId,
    },
    /// Rule 2.
    #[error("clip {clip} on track {track} starts before 0 (at {start} s)")]
    NegativeStart {
        clip: ClipId,
        track: TrackId,
        start: Time,
    },
    /// Rule 2.
    #[error(
        "clip {clip} on track {track} has a duration of {duration} s; it must be longer than 0"
    )]
    EmptyClip {
        clip: ClipId,
        track: TrackId,
        duration: Time,
    },
    #[error("clip {clip} on track {track} ends beyond the largest representable time")]
    EndOutOfRange { clip: ClipId, track: TrackId },
    /// Rule 3.
    #[error("clip {clip} is on track {track}, which does not exist")]
    UnknownTrack { clip: ClipId, track: TrackId },
    /// Rule 3.
    #[error(
        "clip {clip} does not fit track {track}: video and text go on video tracks, audio on audio tracks"
    )]
    WrongTrackKind { clip: ClipId, track: TrackId },
    /// Rule 4.
    #[error("clip {clip} on track {track} uses media {media}, which is not in the project")]
    UnknownMedia {
        clip: ClipId,
        track: TrackId,
        media: MediaId,
    },
    /// Rule 4.
    #[error("clip {clip} on track {track} reads past the end of media {media} ({length} s long)")]
    PastSourceEnd {
        clip: ClipId,
        track: TrackId,
        media: MediaId,
        length: Time,
    },
    #[error("clip {clip} on track {track} reads from before the start of its source (at {at} s)")]
    NegativeSourceTime {
        clip: ClipId,
        track: TrackId,
        at: Time,
    },
    #[error("clip {clip} on track {track} has a speed that is not greater than 0")]
    BadSpeed { clip: ClipId, track: TrackId },
    #[error("clip {clip} on track {track} repeats a span that is not longer than 0")]
    EmptyRepeat { clip: ClipId, track: TrackId },
    /// Rule 5.
    #[error("link {link} has only one clip ({clip} on track {track})")]
    LonelyLink {
        link: LinkId,
        clip: ClipId,
        track: TrackId,
    },
    /// Rule 5.
    #[error("link {link} joins clips {first} and {second}, which are both on track {track}")]
    LinkOnOneTrack {
        link: LinkId,
        track: TrackId,
        first: ClipId,
        second: ClipId,
    },
    /// Rule 6.
    #[error("transition {transition} on track {track} needs clip {clip}, which does not exist")]
    TransitionUnknownClip {
        transition: TransitionId,
        track: TrackId,
        clip: ClipId,
    },
    /// Rule 6.
    #[error("transition {transition} is on track {track}, but clip {clip} is not")]
    TransitionWrongTrack {
        transition: TransitionId,
        track: TrackId,
        clip: ClipId,
    },
    /// Rule 6.
    #[error(
        "transition {transition} on track {track}: clip {left} does not end where clip {right} starts"
    )]
    TransitionNotTouching {
        transition: TransitionId,
        track: TrackId,
        left: ClipId,
        right: ClipId,
    },
    /// Rule 6.
    #[error(
        "transition {transition} on track {track} must be longer than 0 and no longer than clip {clip}"
    )]
    TransitionLength {
        transition: TransitionId,
        track: TrackId,
        clip: ClipId,
    },
}

use ValidationError as E;

impl Project {
    /// Checks rules 1 to 6 of ADR 0005, section 7, plus basic sanity (map keys, canvas size, sample rate,
    /// media rotation), and returns every violation found, in a stable order.
    pub fn validate(&self) -> Result<(), Vec<ValidationError>> {
        let mut errors = Vec::new();
        for (key, media) in &self.media {
            check_key("media", key, &media.id, &mut errors);
            if let Some(video) = &media.probe.video
                && !matches!(video.rotation, 0 | 90 | 180 | 270)
            {
                errors.push(E::BadRotation {
                    media: media.id,
                    rotation: video.rotation,
                });
            }
        }
        for (key, sequence) in &self.sequences {
            check_key("sequence", key, &sequence.id, &mut errors);
            check_settings(sequence, &mut errors);
            for (key, clip) in &sequence.clips {
                check_key("clip", key, &clip.id, &mut errors);
                check_placement(sequence, clip, &mut errors);
                check_source(&self.media, clip, &mut errors);
            }
            check_overlaps(sequence, &mut errors);
            check_links(sequence, &mut errors);
            check_transitions(sequence, &mut errors);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn check_key<Id: PartialEq + ToString>(what: &'static str, key: &Id, id: &Id, errors: &mut Vec<E>) {
    if key != id {
        errors.push(E::KeyMismatch {
            what,
            key: key.to_string(),
            id: id.to_string(),
        });
    }
}

fn check_settings(sequence: &Sequence, errors: &mut Vec<E>) {
    let settings = &sequence.settings;
    if settings.width == 0 || settings.height == 0 {
        errors.push(E::ZeroCanvas {
            sequence: sequence.id,
            width: settings.width,
            height: settings.height,
        });
    }
    if settings.width > MAX_CANVAS_SIDE || settings.height > MAX_CANVAS_SIDE {
        errors.push(E::HugeCanvas {
            sequence: sequence.id,
            width: settings.width,
            height: settings.height,
        });
    }
    if settings.sample_rate == 0 {
        errors.push(E::ZeroSampleRate {
            sequence: sequence.id,
        });
    }
    let mut seen = BTreeSet::new();
    for track in sequence.video_tracks.iter().chain(&sequence.audio_tracks) {
        if !seen.insert(track.id) {
            errors.push(E::DuplicateTrack {
                sequence: sequence.id,
                track: track.id,
            });
        }
    }
}

/// Rules 2 and 3.
fn check_placement(sequence: &Sequence, clip: &Clip, errors: &mut Vec<E>) {
    let (id, track) = (clip.id, clip.track);
    if clip.start < Time::ZERO {
        errors.push(E::NegativeStart {
            clip: id,
            track,
            start: clip.start,
        });
    }
    if clip.duration <= Time::ZERO {
        errors.push(E::EmptyClip {
            clip: id,
            track,
            duration: clip.duration,
        });
    } else if clip.start.checked_add(clip.duration).is_err() {
        errors.push(E::EndOutOfRange { clip: id, track });
    }

    if clip.fades.fade_in < Time::ZERO || clip.fades.fade_out < Time::ZERO {
        errors.push(E::NegativeFade { clip: id, track });
    }

    let on_video = sequence.video_tracks.iter().any(|t| t.id == track);
    let on_audio = sequence.audio_tracks.iter().any(|t| t.id == track);
    let fits = match clip.content {
        ClipContent::Visual { .. } | ClipContent::Text { .. } => on_video,
        ClipContent::Audio { .. } => on_audio,
    };
    if !on_video && !on_audio {
        errors.push(E::UnknownTrack { clip: id, track });
    } else if !fits {
        errors.push(E::WrongTrackKind { clip: id, track });
    }
}

/// Rule 4, and the values of `Timing` that would make source mapping meaningless.
fn check_source(media: &BTreeMap<MediaId, MediaSource>, clip: &Clip, errors: &mut Vec<E>) {
    let (id, track) = (clip.id, clip.track);
    let source = match clip.content {
        ClipContent::Visual { media: m, .. } | ClipContent::Audio { media: m, .. } => {
            let source = media.get(&m);
            if source.is_none() {
                errors.push(E::UnknownMedia {
                    clip: id,
                    track,
                    media: m,
                });
            }
            source
        }
        ClipContent::Text { .. } => None,
    };

    let first = match &clip.timing {
        Timing::Play { source_in, .. } => *source_in,
        Timing::Freeze { at } => *at,
    };
    if first < Time::ZERO {
        errors.push(E::NegativeSourceTime {
            clip: id,
            track,
            at: first,
        });
    }
    if let Timing::Play { speed, repeat, .. } = &clip.timing {
        // `is_positive_rational` does not divide, unlike `Ratio`'s comparisons.
        if !is_positive_rational(&speed.rate) {
            errors.push(E::BadSpeed { clip: id, track });
            return;
        }
        if repeat.as_ref().is_some_and(|r| r.length <= Time::ZERO) {
            errors.push(E::EmptyRepeat { clip: id, track });
        }
    }

    let Some(source) = source else { return };
    let Some(length) = source_length(source) else {
        return;
    };
    let fits = match &clip.timing {
        Timing::Play {
            repeat: Some(_), ..
        } => true,
        Timing::Play {
            source_in, speed, ..
        } => {
            // ceil(duration × rate), written as -floor(-duration × rate). Too large to compute = too long.
            let span = clip
                .duration
                .checked_neg()
                .and_then(|d| d.mul_rational_floor(speed.rate))
                .and_then(Time::checked_neg);
            let end = span.and_then(|span| source_in.checked_add(span));
            end.is_ok_and(|end| within(end, length))
        }
        Timing::Freeze { at } => within(*at, length),
    };
    if !fits {
        errors.push(E::PastSourceEnd {
            clip: id,
            track,
            media: source.id,
            length,
        });
    }
}

/// `end <= length`, allowing [`ROUNDING_SURPLUS`].
fn within(end: Time, length: Time) -> bool {
    length
        .checked_add(ROUNDING_SURPLUS)
        .map_or(true, |limit| end <= limit)
}

/// How long the source is, or `None` if it has no end (a still image) or the length is unknown.
pub(crate) fn source_length(source: &MediaSource) -> Option<Time> {
    match source.kind {
        MediaKind::Image => None,
        MediaKind::ImageSequence { frame_rate, count } => source
            .probe
            .duration
            .or_else(|| Time::from_frame(i64::from(count), frame_rate).ok()),
        MediaKind::Video | MediaKind::Audio | MediaKind::AnimatedImage => source.probe.duration,
    }
}

/// Rule 1. Clips without a positive duration are left to rule 2.
fn check_overlaps(sequence: &Sequence, errors: &mut Vec<E>) {
    let mut clips: Vec<&Clip> = sequence
        .clips
        .values()
        .filter(|c| c.duration > Time::ZERO)
        .collect();
    clips.sort_by_key(|c| (c.track, c.start, c.id));
    // The clip that reaches furthest so far on the current track, and where it ends.
    let mut furthest: Option<(&Clip, Time)> = None;
    for clip in clips {
        let end = clip.start.checked_add(clip.duration).unwrap_or(Time::MAX);
        match furthest {
            Some((other, other_end)) if other.track == clip.track => {
                if clip.start < other_end {
                    errors.push(E::Overlap {
                        track: clip.track,
                        first: other.id,
                        second: clip.id,
                    });
                }
                if end > other_end {
                    furthest = Some((clip, end));
                }
            }
            _ => furthest = Some((clip, end)),
        }
    }
}

/// Rule 5.
fn check_links(sequence: &Sequence, errors: &mut Vec<E>) {
    let mut links: BTreeMap<LinkId, Vec<&Clip>> = BTreeMap::new();
    for clip in sequence.clips.values() {
        if let Some(link) = clip.link {
            links.entry(link).or_default().push(clip);
        }
    }
    for (link, clips) in links {
        if let [only] = clips[..] {
            errors.push(E::LonelyLink {
                link,
                clip: only.id,
                track: only.track,
            });
        }
        let mut tracks = BTreeMap::new();
        for clip in clips {
            if let Some(first) = tracks.insert(clip.track, clip.id) {
                errors.push(E::LinkOnOneTrack {
                    link,
                    track: clip.track,
                    first,
                    second: clip.id,
                });
            }
        }
    }
}

/// Rule 6.
fn check_transitions(sequence: &Sequence, errors: &mut Vec<E>) {
    for (key, t) in &sequence.transitions {
        check_key("transition", key, &t.id, errors);
        let (transition, track) = (t.id, t.track);
        let mut find = |clip: ClipId| {
            let found = sequence.clips.get(&clip);
            match found {
                None => errors.push(E::TransitionUnknownClip {
                    transition,
                    track,
                    clip,
                }),
                Some(c) if c.track != track => errors.push(E::TransitionWrongTrack {
                    transition,
                    track,
                    clip,
                }),
                Some(_) => {}
            }
            found.filter(|c| c.track == track)
        };
        let (left, right) = (find(t.left), find(t.right));
        let (Some(left), Some(right)) = (left, right) else {
            continue;
        };
        if left.start.checked_add(left.duration) != Ok(right.start) {
            errors.push(E::TransitionNotTouching {
                transition,
                track,
                left: left.id,
                right: right.id,
            });
        }
        let shorter = if left.duration <= right.duration {
            left
        } else {
            right
        };
        if t.duration <= Time::ZERO || t.duration > shorter.duration {
            errors.push(E::TransitionLength {
                transition,
                track,
                clip: shorter.id,
            });
        }
    }
}
