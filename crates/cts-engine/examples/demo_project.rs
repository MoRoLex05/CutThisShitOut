//! Makes a real project folder from one video clip, to check the file format and validation on real media.
//!
//! `cargo run -p cts-engine --example demo_project -- <empty folder> <clip>`
//!
//! The clip appears as three pieces (with linked audio) and a one second gap before the third. The pieces are
//! built straight from the model types, not with the editing commands.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cts_core::file::{PROJECT_FILE, ProjectFolder, plan_media_name, save_bytes};
use cts_core::id::{ClipId, LinkId, MediaId, RandomIds, SequenceId, TrackId};
use cts_core::model::{
    Clip, ClipContent, Fades, MediaKind, MediaSource, Mix, Project, Sequence, SequenceSettings,
    Speed, Timing, Track,
};
use cts_core::time::{FrameRate, Time};
use cts_engine::jobs::{Imported, Job, JobEventKind, JobResult, JobRunner};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [folder, clip] = args.as_slice() else {
        eprintln!("usage: demo_project <empty folder> <clip>");
        return ExitCode::from(2);
    };
    match run(folder, clip) {
        Ok(file) => {
            println!("wrote {}", file.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(folder: &Path, clip: &Path) -> Result<PathBuf> {
    let clip = std::path::absolute(clip)?;
    let folder = open_new_project(folder)?;
    let name = folder_name(folder.path());
    let (runner, events) = JobRunner::new()?;
    // Runs one job to its end.
    let finish = |job: Job| -> Result<JobResult> {
        let id = runner.submit(job);
        loop {
            let event = events.recv_blocking()?;
            match event.kind {
                _ if event.id != id => {}
                JobEventKind::Done(result) => return Ok(result),
                JobEventKind::Failed(reason) => return Err(reason.into()),
                JobEventKind::Progress(_) | JobEventKind::Status(_) => {}
            }
        }
    };

    let mut ids = RandomIds;
    let media = MediaId::generate(&mut ids);
    let JobResult::Imported(imported) = finish(Job::Import {
        path: clip.clone(),
        media,
        cache_dir: folder.cache_dir(),
    })?
    else {
        return Err("the probe was cancelled".into());
    };

    let path = plan_media_name(&folder, &BTreeSet::new(), &clip)?;
    finish(Job::Copy {
        source: clip.clone(),
        dest: folder.resolve(&path)?,
    })?;

    let mut project = Project::new(name);
    let sequence = build_sequence(&imported, media, &mut ids)?;
    project.media.insert(
        media,
        MediaSource {
            id: media,
            name: clip
                .file_name()
                .map_or_else(|| "clip".into(), |n| n.to_string_lossy().into_owned()),
            path,
            imported_from: clip.to_str().map(str::to_owned),
            fingerprint: imported.fingerprint,
            kind: imported.kind,
            probe: imported.probe,
        },
    );
    project.sequences.insert(sequence.id, sequence);
    if let Err(errors) = project.validate() {
        let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
        return Err(format!("the project is not valid: {}", errors.join("; ")).into());
    }
    folder.write_project(&save_bytes(&project)?)?;
    Ok(folder.project_file())
}

fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map_or_else(|| "demo".into(), |n| n.to_string_lossy().into_owned())
}

/// Turns the empty (or not yet existing) folder itself into a project folder. Never touches a folder with
/// anything in it.
fn open_new_project(folder: &Path) -> Result<ProjectFolder> {
    let folder = std::path::absolute(folder)?;
    fs::create_dir_all(&folder)?;
    if fs::read_dir(&folder)?.next().is_some() {
        return Err(format!("{} is not empty", folder.display()).into());
    }
    let empty = save_bytes(&Project::new(folder_name(&folder)))?;
    cts_core::fs::atomic_write(&folder.join(PROJECT_FILE), &empty)?;
    Ok(ProjectFolder::open(&folder)?)
}

fn build_sequence(imported: &Imported, media: MediaId, ids: &mut RandomIds) -> Result<Sequence> {
    let (Some(video), Some(length), MediaKind::Video | MediaKind::AnimatedImage) = (
        &imported.probe.video,
        imported.probe.duration,
        &imported.kind,
    ) else {
        return Err("the demo needs a video clip or animation with a known length".into());
    };
    let rate = match video.nominal_rate {
        Some(rate) if (1..=120).contains(&rate.as_rational().to_integer()) => rate,
        _ => FrameRate::from_integer(30)?,
    };
    let frames = length.frame_floor(rate);
    if frames < 3 {
        return Err("the clip is too short to cut into three pieces".into());
    }
    let (width, height) = if video.rotation % 180 == 90 {
        (video.height, video.width)
    } else {
        (video.width, video.height)
    };

    let video_track = TrackId::generate(ids);
    let audio_track = TrackId::generate(ids);
    let gap = rate.as_rational().to_integer();
    let third = frames / 3;
    // (first source frame, number of frames, first timeline frame)
    let pieces = [
        (0, third, 0),
        (third, third, third),
        (2 * third, frames - 2 * third, 2 * third + gap),
    ];
    let mut clips = BTreeMap::new();
    for (source, length, start) in pieces {
        let source_in = Time::from_frame(source, rate)?;
        let end = Time::from_frame(start + length, rate)?;
        let start = Time::from_frame(start, rate)?;
        let link = (!imported.probe.audio.is_empty()).then(|| LinkId::generate(ids));
        let mut add = |track, content| {
            let id = ClipId::generate(ids);
            let clip = Clip {
                id,
                track,
                start,
                duration: end.checked_sub(start)?,
                link,
                content,
                timing: Timing::Play {
                    source_in,
                    speed: Speed::default(),
                    repeat: None,
                },
                fades: Fades::default(),
                effects: Vec::new(),
            };
            clips.insert(id, clip);
            Result::Ok(())
        };
        add(
            video_track,
            ClipContent::Visual {
                media,
                look: Default::default(),
            },
        )?;
        if link.is_some() {
            add(
                audio_track,
                ClipContent::Audio {
                    media,
                    stream: 0,
                    mix: Mix::default(),
                },
            )?;
        }
    }

    Ok(Sequence {
        id: SequenceId::generate(ids),
        name: "Sequence 1".to_owned(),
        settings: SequenceSettings {
            width,
            height,
            frame_rate: rate,
            sample_rate: 48_000,
            background: Default::default(),
        },
        video_tracks: vec![Track::new(video_track)],
        audio_tracks: vec![Track::new(audio_track)],
        clips,
        transitions: BTreeMap::new(),
    })
}
