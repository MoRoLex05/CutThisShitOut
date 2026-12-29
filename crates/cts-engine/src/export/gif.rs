//! GIF: the timeline is rendered once into a small lossless file, and every attempt starts from that
//! (`palettegen`, then `paletteuse`).

use std::fs;
use std::io;
use std::path::PathBuf;

use super::colour::PixelFormat;
use super::ffmpeg_cli::{Args, RunError, run, run_with_frames, write_error};
use super::naming::WorkDir;
use super::size_target::{GifStep, best_gif, search_gif};
use super::source::{Plan, Renderer, SizeLimit};
use super::{impossible, megabytes};
use crate::jobs::{JobContext, JobError};

/// Part of the first progress run that rendering takes.
const RENDERING: f32 = 0.7;

pub(super) fn export(
    plan: &Plan,
    context: &JobContext,
    work: &WorkDir,
    mut renderer: Renderer,
) -> Result<(PathBuf, String), JobError> {
    let gif = GifExport {
        plan,
        context,
        work,
    };
    if plan.limit.is_some() {
        context.progress_text("attempt 1");
    }
    gif.render(&mut renderer)?;
    // Closes the source files.
    drop(renderer);

    let best = best_gif(plan.size, plan.rate);
    let Some(limit) = plan.limit else {
        gif.encode(best, None, RENDERING)?;
        let file = gif.attempt();
        let bytes = fs::metadata(&file).map_err(|err| write_error(&err))?.len();
        let summary = format!("{}, {}", describe(best), megabytes(bytes));
        return Ok((file, summary));
    };

    let fitting = work.file("fits.gif");
    let mut attempts = 0;
    let found = search_gif(best, |step| {
        attempts += 1;
        context.progress_text(&format!("attempt {attempts}"));
        let from = if attempts == 1 { RENDERING } else { 0.0 };
        if !gif.encode(step, Some(limit), from)? {
            return Ok(false);
        }
        // A later attempt that fits is a better one.
        fs::rename(gif.attempt(), &fitting).map_err(|err| write_error(&err))?;
        Ok::<_, JobError>(true)
    })?;
    match found {
        Some(step) => {
            let plural = if attempts == 1 { "" } else { "s" };
            let summary = format!(
                "fit {} MB: {}, {attempts} attempt{plural}",
                limit.mb,
                describe(step)
            );
            Ok((fitting, summary))
        }
        None => Err(impossible(plan, limit)),
    }
}

fn describe(step: GifStep) -> String {
    let fps = step.rate.as_rational();
    let fps = *fps.numer() as f64 / *fps.denom() as f64;
    format!(
        "{} × {}, {} fps, {} colours",
        step.size.0,
        step.size.1,
        (fps * 100.0).round() / 100.0,
        step.colours
    )
}

struct GifExport<'a> {
    plan: &'a Plan,
    context: &'a JobContext,
    work: &'a WorkDir,
}

impl GifExport<'_> {
    /// NUT, because it keeps the timestamps exact (Matroska rounds to milliseconds).
    fn frames_file(&self) -> PathBuf {
        self.work.file("frames.nut")
    }

    fn attempt(&self) -> PathBuf {
        self.work.file("attempt.gif")
    }

    /// Renders all frames into [`GifExport::frames_file`].
    fn render(&self, renderer: &mut Renderer) -> Result<(), JobError> {
        let (plan, context) = (self.plan, self.context);
        let fps = plan.rate.as_rational();
        let args = Args::default()
            .words("-f rawvideo -pixel_format rgba")
            .words(&format!("-video_size {}x{}", plan.size.0, plan.size.1))
            .words(&format!("-framerate {}/{}", fps.numer(), fps.denom()))
            .words("-i pipe:0 -fps_mode passthrough")
            .words("-c:v ffv1 -level 3 -g 1 -pix_fmt bgr0 -f nut")
            .arg(self.frames_file());
        let mut number = 0;
        context.progress(0.0);
        run_with_frames(&plan.options.ffmpeg, args, context, || {
            if number == plan.frames {
                return Ok(None);
            }
            let pixels = renderer.pixels(number, plan.size, PixelFormat::Rgba)?;
            number += 1;
            context.progress(RENDERING * number as f32 / plan.frames as f32);
            Ok(Some(pixels))
        })?;
        Ok(())
    }

    /// The best `colours` colours for the whole GIF. Made once: dropping frames or shrinking the picture hardly
    /// changes the colours in it.
    fn palette(&self, colours: u32) -> Result<PathBuf, JobError> {
        let palette = self.work.file(&format!("palette-{colours}.png"));
        if palette.exists() {
            return Ok(palette);
        }
        // Collecting the colours is the slowest part of a GIF. Every fourth pixel says enough about them, and
        // every frame still counts.
        let (width, height) = self.plan.size;
        let sample = if width.min(height) >= 128 {
            "scale=iw/2:ih/2:flags=neighbor,"
        } else {
            ""
        };
        let args = Args::default()
            .arg("-i")
            .arg(self.frames_file())
            .arg("-vf")
            .arg(format!("{sample}palettegen=max_colors={colours}"))
            .words("-frames:v 1 -update 1 -f image2")
            .arg(&palette);
        run(&self.plan.options.ffmpeg, args, self.context, |_| (), None)?;
        Ok(palette)
    }

    /// Writes [`GifExport::attempt`]. False: it is larger than the limit, and may be incomplete.
    fn encode(&self, step: GifStep, limit: Option<SizeLimit>, from: f32) -> Result<bool, JobError> {
        let (plan, context) = (self.plan, self.context);
        let program = &plan.options.ffmpeg;
        context.progress(from);
        let mut filters = Vec::new();
        if step.rate != plan.rate {
            let fps = step.rate.as_rational();
            filters.push(format!("fps={}/{}", fps.numer(), fps.denom()));
        }
        if step.size != plan.size {
            filters.push(format!(
                "scale={}:{}:flags=lanczos",
                step.size.0, step.size.1
            ));
        }
        let shape: String = filters.iter().map(|filter| format!("{filter},")).collect();

        let palette = self.palette(step.colours)?;
        // Error diffusion looks best; the regular pattern compresses much better.
        let dither = if step.colours == 256 {
            "sierra2_4a"
        } else {
            "bayer:bayer_scale=3"
        };
        let file = self.attempt();
        // The size check starts before ffmpeg has emptied the file of the last attempt.
        match fs::remove_file(&file) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(write_error(&err)),
            _ => {}
        }
        let args = Args::default()
            .arg("-i")
            .arg(self.frames_file())
            .arg("-i")
            .arg(&palette)
            .arg("-lavfi")
            .arg(format!(
                "[0:v]{shape}null[x];[x][1:v]paletteuse=dither={dither}:diff_mode=rectangle"
            ))
            .words("-fps_mode passthrough -loop 0 -f gif")
            .arg(&file);
        let fps = step.rate.as_rational();
        let frames = plan.seconds() * *fps.numer() as f64 / *fps.denom() as f64;
        let progress = |done: u64| {
            let done = (done as f64 / frames.max(1.0)).min(0.99) as f32;
            context.progress(from + (1.0 - from) * done);
        };
        let max_size = limit.map(|limit| (file.as_path(), limit.bytes()));
        match run(program, args, context, progress, max_size) {
            Ok(()) => Ok(true),
            Err(RunError::TooBig) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }
}
