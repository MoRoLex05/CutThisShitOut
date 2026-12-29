//! MP4 with H.264 and AAC: renders the timeline into `ffmpeg`, on the GPU if it can encode.

use std::fs;
use std::path::PathBuf;

use cts_media::probe::{CicpValue, ColourInfo, ColourRange};

use super::ffmpeg_cli::{
    Args, RunError, VAAPI_DEVICE, has_vaapi_encoder, is_disk_full, run_with_frames, write_error,
};
use super::naming::WorkDir;
use super::size_target::{Mp4Ladder, Mp4Step};
use super::source::{Plan, Renderer, SizeLimit};
use super::{audio, impossible, megabytes};
use crate::colour::PixelFormat;
use crate::jobs::{JobContext, JobError};

/// Sound without a size limit.
const AUDIO_KBIT: u32 = 192;

pub(super) struct Mp4Encoder<'a> {
    plan: &'a Plan,
    context: &'a JobContext,
    work: &'a WorkDir,
    renderer: Renderer<'a>,
    colour: ColourInfo,
    sound: Option<PathBuf>,
    /// False once the GPU failed.
    vaapi: bool,
    /// The picture size that x264's statistics in `work` belong to.
    first_pass: Option<(u32, u32)>,
}

/// How the bits are spent.
#[derive(Clone, Copy)]
enum Rate {
    /// The same good quality everywhere, whatever the size.
    Quality,
    /// Bits per second.
    Average(u64),
}

#[derive(Clone, Copy, PartialEq)]
enum Pass {
    Only,
    First,
    Second,
}

impl<'a> Mp4Encoder<'a> {
    /// Mixes the sound and finds out what the GPU can do.
    pub(super) fn new(
        plan: &'a Plan,
        context: &'a JobContext,
        work: &'a WorkDir,
        mut renderer: Renderer<'a>,
    ) -> Result<Self, JobError> {
        let hardware =
            !plan.options.software_encoder && !cts_media::video::vaapi_disabled_by_environment();
        let vaapi = hardware && has_vaapi_encoder(&plan.options.ffmpeg, context)?;
        let colour = renderer.colour()?;
        let sound = if plan.has_audio {
            let path = work.file("sound.wav");
            audio::write_mix(plan, context, &path)?;
            Some(path)
        } else {
            None
        };
        Ok(Mp4Encoder {
            plan,
            context,
            work,
            renderer,
            colour,
            sound,
            vaapi,
            first_pass: None,
        })
    }

    /// Without a size limit. Returns the finished file and a summary.
    pub(super) fn export(&mut self) -> Result<(PathBuf, String), JobError> {
        let size = self.plan.size;
        let audio_kbit = self.sound.is_some().then_some(AUDIO_KBIT);
        let (file, bytes) = self.encode(size, audio_kbit, Rate::Quality)?;
        let summary = format!("{} × {}, {}", size.0, size.1, megabytes(bytes));
        Ok((file, summary))
    }

    /// Encodes until the measured file is within the limit.
    pub(super) fn export_within(
        &mut self,
        limit: SizeLimit,
    ) -> Result<(PathBuf, String), JobError> {
        let plan = self.plan;
        let has_audio = self.sound.is_some();
        let mut ladder = Mp4Ladder::new(
            limit.bytes(),
            plan.seconds(),
            plan.size,
            plan.rate,
            has_audio,
        );
        let mut attempts = 0;
        let mut actual = None;
        while let Some(step) = ladder.next(actual) {
            attempts += 1;
            self.context.progress_text(&format!("attempt {attempts}"));
            let (file, bytes) =
                self.encode(step.size, step.audio_kbit, Rate::Average(step.video))?;
            if bytes <= limit.bytes() {
                return Ok((file, fit_summary(limit, step, attempts)));
            }
            actual = Some(bytes);
        }
        Err(impossible(plan, limit))
    }

    /// Returns the file and its measured size. The file is replaced by the next call.
    fn encode(
        &mut self,
        size: (u32, u32),
        audio_kbit: Option<u32>,
        rate: Rate,
    ) -> Result<(PathBuf, u64), JobError> {
        let file = self.work.file("video.mp4");
        if self.vaapi {
            match self.run(size, audio_kbit, rate, Pass::Only, (0.0, 1.0)) {
                Ok(()) => return measured(file),
                Err(RunError::Ffmpeg(message)) if !is_disk_full(&message) => {
                    // Whatever the GPU doesn't like (size, driver, memory), the processor can do it.
                    self.vaapi = false;
                }
                Err(err) => return Err(err.into()),
            }
        }
        if matches!(rate, Rate::Quality) {
            self.run(size, audio_kbit, rate, Pass::Only, (0.0, 1.0))?;
        } else if self.first_pass == Some(size) {
            self.run(size, audio_kbit, rate, Pass::Second, (0.0, 1.0))?;
        } else {
            self.run(size, audio_kbit, rate, Pass::First, (0.0, 0.5))?;
            self.first_pass = Some(size);
            self.run(size, audio_kbit, rate, Pass::Second, (0.5, 1.0))?;
        }
        measured(file)
    }

    fn run(
        &mut self,
        size: (u32, u32),
        audio_kbit: Option<u32>,
        rate: Rate,
        pass: Pass,
        (from, to): (f32, f32),
    ) -> Result<(), RunError> {
        let args = self.args(size, audio_kbit, rate, pass);
        let format = PixelFormat::Nv12(self.colour);
        let (plan, context, renderer) = (self.plan, self.context, &mut self.renderer);
        renderer.restart();
        let mut number = 0;
        context.progress(from);
        run_with_frames(&plan.options.ffmpeg, args, context, || {
            if number == plan.frames {
                return Ok(None);
            }
            let pixels = renderer.pixels(number, size, format)?;
            number += 1;
            // Never the full 1.0: the file is not in its place yet.
            let done = number as f32 / plan.frames as f32 * 0.99;
            context.progress(from + (to - from) * done);
            Ok(Some(pixels))
        })
    }

    fn args(&self, size: (u32, u32), audio_kbit: Option<u32>, rate: Rate, pass: Pass) -> Args {
        let fps = self.plan.rate.as_rational();
        let mut args = Args::default();
        if self.vaapi {
            args = args.words(VAAPI_DEVICE);
        }
        args = args
            .words("-f rawvideo -pixel_format nv12")
            .words(&format!("-video_size {}x{}", size.0, size.1))
            .words(&format!("-framerate {}/{}", fps.numer(), fps.denom()))
            .words("-i pipe:0");
        let sound = match (&self.sound, audio_kbit) {
            (Some(path), Some(kbit)) if pass != Pass::First => Some((path, kbit)),
            _ => None,
        };
        if let Some((path, _)) = sound {
            args = args.arg("-i").arg(path);
        }
        args = args.words("-map 0:v:0");
        if let Some((_, kbit)) = sound {
            args = args.words(&format!("-map 1:a:0 -c:a aac -b:a {kbit}k"));
        }

        // Raw video says nothing about its colours, so say it here; the encoder writes it into the file.
        let tags = colour_tags(&self.colour);
        let upload = if self.vaapi { ",hwupload" } else { "" };
        args = args.arg("-vf").arg(format!("{tags}{upload}"));
        // A keyframe every two seconds keeps seeking quick in every player.
        let gop = (fps.numer() * 2 / fps.denom()).clamp(1, 600);
        args = args.words(&format!("-fps_mode passthrough -g {gop}"));
        args = match self.vaapi {
            true => args.words("-c:v h264_vaapi -profile:v high"),
            false => args.words("-c:v libx264 -preset veryfast -profile:v high -pix_fmt yuv420p"),
        };
        args = match (rate, self.vaapi) {
            (Rate::Quality, true) => args.words("-rc_mode CQP -qp 21"),
            (Rate::Quality, false) => args.words("-crf 20"),
            (Rate::Average(bits), vaapi) => {
                if vaapi {
                    args = args.words("-rc_mode VBR");
                }
                let (peak, buffer) = (bits.saturating_mul(3) / 2, bits.saturating_mul(3));
                args.words(&format!("-b:v {bits} -maxrate {peak} -bufsize {buffer}"))
            }
        };
        if pass != Pass::Only {
            args = args
                .words(if pass == Pass::First {
                    "-pass 1"
                } else {
                    "-pass 2"
                })
                .arg("-passlogfile")
                .arg(self.work.file("x264"));
        }
        if pass == Pass::First {
            args.words("-f null -")
        } else {
            args.words("-movflags +faststart -f mp4")
                .arg(self.work.file("video.mp4"))
        }
    }
}

fn measured(file: PathBuf) -> Result<(PathBuf, u64), JobError> {
    let bytes = fs::metadata(&file).map_err(|err| write_error(&err))?.len();
    Ok((file, bytes))
}

/// FFmpeg takes the H.273 numbers.
fn colour_tags(colour: &ColourInfo) -> String {
    let code = |value: CicpValue| if value.code == 0 { 2 } else { value.code };
    let range = match colour.range {
        ColourRange::Full => "full",
        _ => "limited",
    };
    format!(
        "setparams=range={range}:color_primaries={}:color_trc={}:colorspace={}",
        code(colour.primaries),
        code(colour.transfer),
        code(colour.matrix),
    )
}

/// "fit 8 MB: 720p, 1.9 Mbit/s, 2 attempts"
fn fit_summary(limit: SizeLimit, step: Mp4Step, attempts: u32) -> String {
    let bits = step.video as f64;
    let rate = if bits >= 1e6 {
        format!("{:.1} Mbit/s", bits / 1e6)
    } else {
        format!("{:.0} kbit/s", bits / 1e3)
    };
    let side = step.size.0.min(step.size.1);
    let plural = if attempts == 1 { "" } else { "s" };
    format!(
        "fit {} MB: {side}p, {rate}, {attempts} attempt{plural}",
        limit.mb
    )
}
