//! Exports a project folder without the app.
//!
//! `cargo run --release -p cts-engine --example export -- <project folder> --out-dir <dir>
//! [--preset mp4-original|mp4-1080p|meme-gif] [--fit-mb <n>] [--software-encoder]`
//!
//! The project must not be open in the app. Prints the finished file and how long it took.

use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use cts_core::file::{ProjectFolder, load};
use cts_engine::export::{ExportOptions, ExportRequest, Preset, export_job_with};
use cts_engine::jobs::{JobEventKind, JobResult, JobRunner};
use cts_engine::timeline::Timeline;

const USAGE: &str = "usage: export <project folder> --out-dir <dir> \
    [--preset mp4-original|mp4-1080p|meme-gif] [--fit-mb <n>] [--software-encoder]";

struct Options {
    folder: PathBuf,
    out_dir: PathBuf,
    preset: Preset,
    fit_mb: Option<u32>,
    software_encoder: bool,
}

fn main() -> ExitCode {
    let options = match parse() {
        Ok(options) => options,
        Err(problem) => {
            eprintln!("{problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn parse() -> Result<Options, String> {
    let (mut folder, mut out_dir) = (None, None);
    let (mut preset, mut fit_mb, mut software_encoder) = (Preset::Mp4Original, None, false);
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        let mut value = || args.next().ok_or(format!("{text} needs a value"));
        match text.as_str() {
            "--out-dir" => out_dir = Some(PathBuf::from(value()?)),
            "--preset" => {
                let slug = value()?;
                preset = Preset::from_slug(&slug.to_string_lossy())
                    .ok_or(format!("unknown preset {}", slug.display()))?;
            }
            "--fit-mb" => {
                let number = value()?.to_string_lossy().parse();
                fit_mb = Some(number.map_err(|_| "--fit-mb needs a whole number")?);
            }
            "--software-encoder" => software_encoder = true,
            _ if text.starts_with("--") => return Err(format!("unknown option {text}")),
            _ if folder.is_none() => folder = Some(PathBuf::from(arg)),
            _ => return Err(format!("unexpected {text}")),
        }
    }
    Ok(Options {
        folder: folder.ok_or("which project?")?,
        out_dir: out_dir.ok_or("--out-dir is missing")?,
        preset,
        fit_mb,
        software_encoder,
    })
}

fn run(options: Options) -> Result<(), Box<dyn Error>> {
    let folder = ProjectFolder::open(&options.folder)?;
    let (project, _) = load(&folder)?;
    let mut media_paths = HashMap::new();
    for source in project.media.values() {
        let path = folder.resolve(&source.path)?;
        if path.exists() {
            media_paths.insert(source.id, path);
        }
    }
    let request = ExportRequest {
        project_name: project.name.clone(),
        timeline: Timeline {
            project: Arc::new(project),
            revision: 0,
            media_paths: Arc::new(media_paths),
            cache_dir: Some(folder.cache_dir()),
        },
        preset: options.preset,
        fit_mb: options.fit_mb,
        out_dir: options.out_dir,
    };
    let encoding = ExportOptions {
        software_encoder: options.software_encoder,
        ..ExportOptions::default()
    };
    let (runner, events) = JobRunner::new()?;
    let started = Instant::now();
    runner.submit(export_job_with(request, encoding)?);
    let mut shown = 0;
    loop {
        match events.recv_blocking()?.kind {
            JobEventKind::Progress(done) => {
                let tenth = (done * 10.0) as u32;
                if tenth != shown {
                    eprintln!("{} %", tenth * 10);
                }
                shown = tenth;
            }
            JobEventKind::Status(text) => eprintln!("{text}"),
            JobEventKind::Failed(reason) => return Err(reason.into()),
            JobEventKind::Done(JobResult::Heavy(output)) => {
                if let Some(file) = output.file {
                    println!("{}", file.display());
                }
                let summary = output.summary.unwrap_or_default();
                println!("{summary} ({:.1} s)", started.elapsed().as_secs_f64());
                return Ok(());
            }
            JobEventKind::Done(_) => return Err("the export was cancelled".into()),
        }
    }
}
