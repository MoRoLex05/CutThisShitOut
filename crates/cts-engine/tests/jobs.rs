//! The job runner: lanes, cancel, failures and import refusals. Uses generated media only.

#[path = "../../cts-media/tests/support/gen_fixtures.rs"]
mod gen_fixtures;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use cts_core::id::MediaId;
use cts_core::model::MediaKind;
use cts_core::time::Time;
use cts_engine::jobs::{
    HeavyOutput, Imported, Job, JobError, JobEvent, JobEventKind, JobId, JobResult, JobRunner,
    index_path,
};
use gen_fixtures::*;

macro_rules! require_tools {
    () => {
        if !tools_available() {
            eprintln!("SKIPPED: this test needs `ffmpeg` and `ffprobe` on PATH");
            return;
        }
    };
}

fn temp_dir() -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "jobs-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn next(events: &Receiver<JobEvent>) -> JobEvent {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(event) = events.try_recv() {
            return event;
        }
        assert!(Instant::now() < deadline, "no job event");
        thread::sleep(Duration::from_millis(1));
    }
}

/// All events until every one of `ids` has ended.
fn collect(events: &Receiver<JobEvent>, ids: &[JobId]) -> BTreeMap<JobId, Vec<JobEventKind>> {
    let mut seen: BTreeMap<JobId, Vec<JobEventKind>> = BTreeMap::new();
    let mut open = ids.len();
    while open > 0 {
        let event = next(events);
        if matches!(event.kind, JobEventKind::Done(_) | JobEventKind::Failed(_)) {
            open -= 1;
        }
        seen.entry(event.id).or_default().push(event.kind);
    }
    seen
}

fn end_of(events: &Receiver<JobEvent>, id: JobId) -> JobEventKind {
    collect(events, &[id]).remove(&id).unwrap().pop().unwrap()
}

fn import(runner: &JobRunner, path: &Path, cache: &Path) -> JobId {
    runner.submit(Job::Import {
        path: path.to_owned(),
        media: MediaId::from_u64(7),
        cache_dir: cache.to_owned(),
    })
}

fn imported(kind: JobEventKind) -> Imported {
    match kind {
        JobEventKind::Done(JobResult::Imported(imported)) => *imported,
        other => panic!("expected an import, got {other:?}"),
    }
}

fn reason(kind: JobEventKind) -> String {
    match kind {
        JobEventKind::Failed(reason) => reason,
        other => panic!("expected a failure, got {other:?}"),
    }
}

/// A heavy job that runs until cancelled and says when it has started.
fn endless() -> (Job, mpsc::Receiver<()>) {
    let (started, wait) = mpsc::channel();
    let job = Job::heavy(move |context| {
        started.send(()).unwrap();
        while !context.cancelled() {
            thread::sleep(Duration::from_millis(5));
        }
        Err(JobError::Cancelled)
    });
    (job, wait)
}

#[test]
fn three_imports_copies_and_a_heavy_job_all_report_progress() {
    require_tools!();
    let dir = temp_dir();
    let (runner, events) = JobRunner::new().unwrap();
    let heavy = runner.submit(Job::heavy(|context| {
        context.progress_text("attempt 1");
        for step in 0..=20 {
            context.progress(step as f32 / 20.0);
            thread::sleep(Duration::from_millis(10));
        }
        Ok(HeavyOutput::default())
    }));
    let mut ids = vec![heavy];
    let mut copies = Vec::new();
    for (number, clip) in [cfr(), gif(), tone_audio()].into_iter().enumerate() {
        ids.push(import(&runner, &clip, &dir.join("cache")));
        let dest = dir.join(format!("copy{number}"));
        ids.push(runner.submit(Job::Copy {
            source: clip,
            dest: dest.clone(),
        }));
        copies.push(dest);
    }
    let seen = collect(&events, &ids);
    for id in &ids {
        let kinds = &seen[id];
        assert!(
            kinds.iter().any(|k| matches!(k, JobEventKind::Progress(_))),
            "{id}: {kinds:?}"
        );
        assert!(
            matches!(kinds.last(), Some(JobEventKind::Done(_))),
            "{id}: {kinds:?}"
        );
    }
    assert!(seen[&heavy].contains(&JobEventKind::Status("attempt 1".into())));
    assert!(seen[&heavy].contains(&JobEventKind::Progress(1.0)));
    assert!(copies.iter().all(|path| path.is_file()));
}

#[test]
fn import_reads_facts_and_indexes_only_moving_pictures() {
    require_tools!();
    let dir = temp_dir();
    // Deleted caches are recreated.
    let cache = dir.join("cache");
    let (runner, events) = JobRunner::new().unwrap();

    let id = import(&runner, &cfr(), &cache);
    let video = imported(end_of(&events, id));
    assert_eq!(video.kind, MediaKind::Video);
    assert_eq!(video.fingerprint.size, fs::metadata(cfr()).unwrap().len());
    assert_eq!(video.probe.audio.len(), 1);
    let index = video.index.unwrap();
    assert_eq!(index, index_path(&cache, MediaId::from_u64(7)));
    assert_eq!(cts_media::FrameIndex::load(&index).unwrap().len(), 60);

    fs::remove_dir_all(&cache).unwrap();
    let still = fixture(
        "still16.png",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=32x32",
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgb48be",
        ],
    );
    for (file, kind) in [(tone_audio(), MediaKind::Audio), (still, MediaKind::Image)] {
        let id = import(&runner, &file, &cache);
        let found = imported(end_of(&events, id));
        assert_eq!((found.kind, found.index), (kind, None));
    }
    assert!(!cache.exists());
}

#[test]
fn missing_corrupt_and_unsupported_files_fail_with_a_reason() {
    require_tools!();
    let dir = temp_dir();
    let garbage = dir.join("broken.mp4");
    fs::write(&garbage, [0x5a; 4096]).unwrap();
    let text = dir.join("notes.txt");
    fs::write(&text, "just some notes\n".repeat(20)).unwrap();
    let ten_bit = fixture(
        "ten-bit.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=64x64:d=0.2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p10le",
        ],
    );
    let hdr = fixture(
        "hdr.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=64x64:d=0.2",
            "-vf",
            "setparams=color_trc=smpte2084:color_primaries=bt2020:colorspace=bt2020nc",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p10le",
        ],
    );
    let (runner, events) = JobRunner::new().unwrap();
    let cases = [
        (dir.join("nothing.mp4"), "cannot read"),
        (dir.clone(), "not a regular file"),
        (garbage, "broken.mp4"),
        (text, ""),
        (ten_bit, "10-bit video is not supported yet"),
        (hdr, "HDR video is not supported yet"),
    ];
    for (path, expected) in cases {
        let id = import(&runner, &path, &dir.join("cache"));
        let reason = reason(end_of(&events, id));
        assert!(reason.contains(expected), "{path:?}: {reason}");
        assert!(!reason.contains("crashed"), "{reason}");
    }
}

#[test]
fn cancel_stops_running_and_waiting_jobs_quickly() {
    let (runner, events) = JobRunner::new().unwrap();
    let (job, started) = endless();
    let running = runner.submit(job);
    let waiting = runner.submit(Job::heavy(|_| panic!("must never run")));
    started.recv().unwrap();

    let at = Instant::now();
    runner.cancel(waiting);
    assert_eq!(
        next(&events),
        JobEvent {
            id: waiting,
            kind: JobEventKind::Done(JobResult::Cancelled)
        }
    );
    runner.cancel(running);
    assert_eq!(
        end_of(&events, running),
        JobEventKind::Done(JobResult::Cancelled)
    );
    assert!(
        at.elapsed() < Duration::from_millis(200),
        "{:?}",
        at.elapsed()
    );
    runner.cancel(running);
}

#[test]
fn a_panic_fails_the_job_and_the_lane_carries_on_in_order() {
    let (runner, events) = JobRunner::new().unwrap();
    let broken = runner.submit(Job::heavy(|_| panic!("boom {}", 1)));
    let (order, seen) = mpsc::channel();
    let ids: Vec<JobId> = (0..5)
        .map(|number| {
            let order = order.clone();
            runner.submit(Job::heavy(move |_| {
                // Without FIFO and one-at-a-time, the short later jobs would overtake.
                thread::sleep(Duration::from_millis(20 - 4 * number));
                order.send(number).unwrap();
                Ok(HeavyOutput::default())
            }))
        })
        .collect();
    assert!(reason(end_of(&events, broken)).contains("boom 1"));
    collect(&events, &ids);
    assert_eq!(seen.try_iter().collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
}

#[test]
fn progress_is_throttled() {
    let (runner, events) = JobRunner::new().unwrap();
    let id = runner.submit(Job::heavy(|context| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            context.progress(0.5);
        }
        Ok(HeavyOutput::default())
    }));
    let count = collect(&events, &[id])[&id].len() - 1;
    assert!((2..=10).contains(&count), "{count} events in 0.5 s");
}

#[test]
fn dropping_the_runner_cancels_and_joins() {
    let (runner, events) = JobRunner::new().unwrap();
    let (job, started) = endless();
    let running = runner.submit(job);
    let waiting = runner.submit(Job::heavy(|_| panic!("must never run")));
    started.recv().unwrap();
    drop(runner);
    let seen = collect(&events, &[running, waiting]);
    for id in [running, waiting] {
        assert_eq!(seen[&id], [JobEventKind::Done(JobResult::Cancelled)]);
    }
    // Every sender is gone, so the threads have ended.
    assert!(events.recv_blocking().is_err());
}

#[test]
fn a_cancelled_copy_leaves_nothing_behind() {
    let dir = temp_dir();
    let source = dir.join("source");
    fs::File::create(&source)
        .unwrap()
        .set_len(512 << 20)
        .unwrap();
    let (runner, events) = JobRunner::new().unwrap();
    let id = runner.submit(Job::Copy {
        source: source.clone(),
        dest: dir.join("dest"),
    });
    while !matches!(next(&events).kind, JobEventKind::Progress(p) if p > 0.0) {}
    runner.cancel(id);
    assert_eq!(
        end_of(&events, id),
        JobEventKind::Done(JobResult::Cancelled)
    );
    let left: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(left, [source]);
    fs::remove_dir_all(&dir).unwrap();
}

/// Measures how long a cancel takes on this disk, with real data. Opt in:
/// `cargo test -p cts-engine --test jobs -- --ignored --nocapture cancel_latency`
#[test]
#[ignore = "writes several GiB to the disk"]
fn cancel_latency_of_a_large_copy() {
    use std::io::Write;
    let dir = temp_dir();
    let source = dir.join("source");
    {
        let mut file = fs::File::create(&source).unwrap();
        let block: Vec<u8> = (0..1 << 20)
            .map(|i: u32| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        for _ in 0..1024 {
            file.write_all(&block).unwrap();
        }
        file.sync_all().unwrap();
    }
    let (runner, events) = JobRunner::new().unwrap();
    let mut times = Vec::new();
    for round in 0..20u64 {
        let dest = dir.join("dest");
        let id = runner.submit(Job::Copy {
            source: source.clone(),
            dest: dest.clone(),
        });
        while !matches!(next(&events).kind, JobEventKind::Progress(p) if p > 0.0) {}
        // Spread the cancels over the copy, including its final flush.
        thread::sleep(Duration::from_millis(round * 173));
        let at = Instant::now();
        runner.cancel(id);
        let end = end_of(&events, id);
        let finished = !matches!(end, JobEventKind::Done(JobResult::Cancelled));
        println!(
            "after {:4} ms: {:?}{}",
            round * 173,
            at.elapsed(),
            if finished { " (had finished)" } else { "" }
        );
        if !finished {
            times.push(at.elapsed());
        }
        let _ = fs::remove_file(dest);
    }
    times.sort();
    println!(
        "{} cancels, median {:?}, worst {:?}",
        times.len(),
        times.get(times.len() / 2),
        times.last()
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_ffmpeg_check_finds_ffmpeg_or_says_it_is_missing() {
    let (runner, events) = JobRunner::new().unwrap();
    let id = runner.submit(Job::CheckFfmpeg);
    let end = end_of(&events, id);
    // The second run of this test, started below with an empty PATH.
    if std::env::var_os("CTS_EXPECT_NO_FFMPEG").is_some() {
        assert!(reason(end).contains("ffmpeg program was not found"));
        return;
    }
    require_tools!();
    assert!(
        matches!(&end, JobEventKind::Done(JobResult::Ffmpeg(v)) if v.starts_with("ffmpeg version")),
        "{end:?}"
    );
    // A separate process, because changing this one's PATH would disturb the other tests.
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "the_ffmpeg_check_finds_ffmpeg_or_says_it_is_missing",
        ])
        .env("PATH", "")
        .env("CTS_EXPECT_NO_FFMPEG", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
}

#[test]
fn a_video_without_a_length_in_its_header_gets_one_from_its_frames() {
    require_tools!();
    // `-live 1` writes no duration, like a browser recording.
    let clip = fixture_from(
        "no-duration.mkv",
        &[],
        &cfr_video_only(),
        &["-c", "copy", "-live", "1", "-f", "matroska"],
    );
    assert_eq!(cts_media::probe(&clip).unwrap().to_probe().duration, None);
    let (runner, events) = JobRunner::new().unwrap();
    let id = import(&runner, &clip, &temp_dir());
    let duration = imported(end_of(&events, id)).probe.duration.unwrap();
    // 60 frames at 30 fps; Matroska rounds timestamps to milliseconds.
    let off = (duration.ticks() - Time::from_seconds(2).unwrap().ticks()).abs();
    assert!(off <= Time::TICKS_PER_SECOND / 500, "{duration}");
}
