//! Running the `ffmpeg` program: raw frames in through a pipe, progress and errors out, and a quick, clean
//! end when the job is cancelled.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::colour::Pixels;
use crate::jobs::{JobContext, JobError};

/// How often a waiting job looks at the cancel flag.
const POLL: Duration = Duration::from_millis(10);
/// Frames waiting for the pipe. Enough to decode and encode at the same time; a 1080p frame has 3 MB.
const QUEUED_FRAMES: usize = 3;
/// Lines of error output kept.
const KEPT_LINES: usize = 50;
/// A hardware encoder that hangs in the probe counts as unusable.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a run gave no output file.
#[derive(Debug)]
pub(super) enum RunError {
    /// Not ffmpeg's fault: cancelled, or a frame could not be made.
    Job(JobError),
    /// The output file grew past the allowed size.
    TooBig,
    /// The run took longer than its time limit.
    TimedOut,
    /// ffmpeg failed. For the user.
    Ffmpeg(String),
}

impl From<JobError> for RunError {
    fn from(err: JobError) -> RunError {
        RunError::Job(err)
    }
}

impl From<RunError> for JobError {
    fn from(err: RunError) -> JobError {
        match err {
            RunError::Job(err) => err,
            RunError::TooBig => JobError::Failed("the file got too big".to_owned()),
            RunError::TimedOut => JobError::Failed("ffmpeg timed out".to_owned()),
            RunError::Ffmpeg(message) => JobError::Failed(message),
        }
    }
}

/// True if trying again with another encoder can't help.
pub(super) fn is_disk_full(message: &str) -> bool {
    message.contains("No space left") || message.contains("Disk quota exceeded")
}

/// Builds an argument list from strings and paths. No shell is involved, so nothing needs quoting.
#[derive(Default)]
pub(super) struct Args(Vec<std::ffi::OsString>);

impl Args {
    /// Adds words separated by spaces. Only for fixed text and numbers.
    pub(super) fn words(mut self, words: &str) -> Args {
        self.0.extend(words.split_whitespace().map(Into::into));
        self
    }

    pub(super) fn arg(mut self, arg: impl AsRef<OsStr>) -> Args {
        self.0.push(arg.as_ref().to_owned());
        self
    }
}

/// Runs `ffmpeg`, which reads its input from files. `progress` gets the number of frames written so far.
/// With `max_size`, the run stops with [`RunError::TooBig`] once that file has more bytes than allowed.
pub(super) fn run(
    program: &Path,
    args: Args,
    context: &JobContext,
    progress: impl Fn(u64),
    max_size: Option<(&Path, u64)>,
) -> Result<(), RunError> {
    let mut command = low_priority(program);
    command
        .args(["-progress", "pipe:1"])
        .args(args.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let mut running = Running::start(command)?;
    let frames = Arc::new(AtomicU64::new(0));
    if let Some(stdout) = running.child.stdout.take() {
        let frames = Arc::clone(&frames);
        spawn("cts-export-progress", move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if let Some(number) = line.strip_prefix("frame=")
                    && let Ok(number) = number.trim().parse()
                {
                    frames.store(number, Ordering::Relaxed);
                }
            }
        })?;
    }
    running.finish(context, || {
        progress(frames.load(Ordering::Relaxed));
        match max_size {
            Some((file, limit)) if fs::metadata(file).is_ok_and(|meta| meta.len() > limit) => {
                Err(RunError::TooBig)
            }
            _ => Ok(()),
        }
    })
}

/// Runs `ffmpeg` with the pictures from `next_frame` on its standard input (`-i pipe:0`), until that returns
/// `None`.
pub(super) fn run_with_frames(
    program: &Path,
    args: Args,
    context: &JobContext,
    mut next_frame: impl FnMut() -> Result<Option<Pixels>, JobError>,
) -> Result<(), RunError> {
    let mut command = low_priority(program);
    command
        .args(args.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    let mut running = Running::start(command)?;
    let Some(mut stdin) = running.child.stdin.take() else {
        return Err(RunError::Ffmpeg("ffmpeg has no input".to_owned()));
    };
    // A thread of its own, because writing to the pipe can block for as long as ffmpeg likes. Ending the
    // process ends the thread too: its write fails.
    let (frames, queue) = sync_channel::<Pixels>(QUEUED_FRAMES);
    spawn("cts-export-pipe", move || {
        for frame in queue {
            if stdin.write_all(frame.as_ref()).is_err() {
                return;
            }
        }
    })?;
    'frames: while let Some(mut frame) = next_frame()? {
        loop {
            check_cancel(context)?;
            match frames.try_send(frame) {
                Ok(()) => break,
                Err(TrySendError::Full(back)) => frame = back,
                // The pipe broke, so ffmpeg is gone or on its way out.
                Err(TrySendError::Disconnected(_)) => {
                    running.gave_up = true;
                    break 'frames;
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
    // Closes the pipe once the queue is written, which tells ffmpeg that the video is complete.
    drop(frames);
    running.finish(context, || Ok(()))
}

/// True if this machine can encode H.264 with VAAPI. Tried once per program and remembered.
pub(super) fn has_vaapi_encoder(program: &Path, context: &JobContext) -> Result<bool, JobError> {
    static KNOWN: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);
    let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&usable) = known().as_ref().and_then(|known| known.get(program)) {
        return Ok(usable);
    }
    // The real thing with a few black frames: a listed encoder says nothing about the GPU.
    let args = Args::default()
        .words(VAAPI_DEVICE)
        .words("-f lavfi -i color=black:size=640x360:rate=30 -frames:v 5")
        .words("-vf format=nv12,hwupload -c:v h264_vaapi -f null -");
    let started = Instant::now();
    let mut command = low_priority(program);
    command
        .args(args.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    let result = Running::start(command)?.finish(context, || {
        if started.elapsed() > PROBE_TIMEOUT {
            return Err(RunError::TimedOut);
        }
        Ok(())
    });
    let usable = match result {
        Ok(()) => true,
        Err(RunError::Job(err)) => return Err(err),
        Err(_) => false,
    };
    known()
        .get_or_insert_default()
        .insert(program.to_owned(), usable);
    Ok(usable)
}

/// The same choice as the decoder's: the default device.
pub(super) const VAAPI_DEVICE: &str = "-init_hw_device vaapi=va -filter_hw_device va";

pub(super) fn check_cancel(context: &JobContext) -> Result<(), JobError> {
    if context.cancelled() {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

/// `nice` replaces itself by ffmpeg, so the child process is ffmpeg.
fn low_priority(program: &Path) -> Command {
    let mut command = Command::new("nice");
    command.args(["-n", "10"]).arg(program).args([
        "-hide_banner",
        "-nostats",
        "-nostdin",
        "-loglevel",
        "error",
        "-y",
    ]);
    command
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> Result<(), RunError> {
    match thread::Builder::new().name(name.to_owned()).spawn(work) {
        Ok(_) => Ok(()),
        Err(err) => Err(RunError::Ffmpeg(format!("can't start a thread: {err}"))),
    }
}

/// A running child. Dropping it kills the process and waits for it, so none is ever left behind.
struct Running {
    child: Child,
    /// All kept lines, sent when the error output ends.
    errors: Receiver<VecDeque<String>>,
    /// Not all input was delivered, so even a good exit status is a failure.
    gave_up: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Running {
    fn start(mut command: Command) -> Result<Running, RunError> {
        let mut child = command
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| RunError::Ffmpeg(format!("ffmpeg can't be run: {err}")))?;
        let stderr = child.stderr.take();
        let (sender, errors) = channel();
        let running = Running {
            child,
            errors,
            gave_up: false,
        };
        // Read all the time: a full pipe would stop ffmpeg.
        spawn("cts-export-errors", move || {
            let mut lines = VecDeque::new();
            if let Some(stderr) = stderr {
                let mut reader = BufReader::new(stderr);
                let mut line = Vec::new();
                while matches!(reader.read_until(b'\n', &mut line), Ok(count) if count > 0) {
                    if lines.len() == KEPT_LINES {
                        lines.pop_front();
                    }
                    lines.push_back(String::from_utf8_lossy(&line).trim().to_owned());
                    line.clear();
                }
            }
            let _ = sender.send(lines);
        })?;
        Ok(running)
    }

    /// Waits for the end. `check` runs every few milliseconds and can stop the process.
    fn finish(
        mut self,
        context: &JobContext,
        check: impl Fn() -> Result<(), RunError>,
    ) -> Result<(), RunError> {
        let status = loop {
            check_cancel(context)?;
            check()?;
            match self.child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => thread::sleep(POLL),
                Err(err) => return Err(RunError::Ffmpeg(format!("lost ffmpeg: {err}"))),
            }
        };
        if status.success() && !self.gave_up {
            // Short runs can end between two checks.
            return check();
        }
        // The pipe normally closes with the process.
        let lines = self
            .errors
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_default();
        Err(RunError::Ffmpeg(failure_message(&lines, status)))
    }
}

/// ffmpeg ends its reports with general lines that don't help anyone; the last specific line is the reason.
fn failure_message(lines: &VecDeque<String>, status: ExitStatus) -> String {
    const GENERAL: [&str; 6] = [
        "Conversion failed",
        "Error opening output file",
        "Error opening input file",
        "Nothing was written into output file",
        "Task finished with error code",
        "Terminating thread with return code",
    ];
    let useful =
        |line: &&String| !line.is_empty() && !GENERAL.iter().any(|general| line.contains(general));
    let line = lines
        .iter()
        .rev()
        .find(|line| is_disk_full(line))
        .or_else(|| lines.iter().rev().find(useful))
        .or_else(|| lines.iter().rev().find(|line| !line.is_empty()));
    match line {
        Some(line) if is_disk_full(line) => {
            format!("the disk is full: {}", without_source(line))
        }
        Some(line) => format!("ffmpeg failed: {}", without_source(line)),
        None => format!("ffmpeg failed: {status}"),
    }
}

/// Removes ffmpeg's `[h264_vaapi @ 0x5581...]` marks.
fn without_source(mut line: &str) -> &str {
    while let Some(rest) = line.strip_prefix('[')
        && let Some((source, rest)) = rest.split_once("] ")
        && source.contains(" @ 0x")
    {
        line = rest;
    }
    line
}

/// For our own writes into the output folder.
pub(super) fn write_error(err: &io::Error) -> JobError {
    JobError::Failed(match err.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            format!("the disk is full: {err}")
        }
        _ => format!("can't write to the output folder: {err}"),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    fn message(lines: &[&str]) -> String {
        let lines = lines.iter().map(|line| (*line).to_owned()).collect();
        failure_message(&lines, ExitStatus::from_raw(1 << 8))
    }

    #[test]
    fn the_last_useful_line_is_reported() {
        assert_eq!(
            message(&[
                "[h264_vaapi @ 0x55d0] No usable encoding profile found.",
                "[vost#0:0/h264_vaapi @ 0x55d1] [enc:h264_vaapi @ 0x55d2] Error while opening encoder",
                "Conversion failed!",
                "",
            ]),
            "ffmpeg failed: Error while opening encoder"
        );
        assert_eq!(
            message(&[
                "[out#0/mp4 @ 0x1] Error writing trailer: No space left on device",
                "[aac @ 0x2] something later",
            ]),
            "the disk is full: Error writing trailer: No space left on device"
        );
        assert_eq!(
            message(&["Conversion failed!"]),
            "ffmpeg failed: Conversion failed!"
        );
        assert!(message(&[]).contains("exit status: 1"));
    }
}
