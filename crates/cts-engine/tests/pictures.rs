//! Thumbnails and waveforms on generated clips (`docs/design/step-09-thumbnails.md`, T1). Nothing is played.
//!
//! The numbers in the design file (run alone):
//! `cargo test --release -p cts-engine --test pictures -- --ignored --nocapture --test-threads 1`

#[path = "../../cts-media/tests/support/gen_fixtures.rs"]
mod gen_fixtures;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use async_channel::Receiver;
use cts_core::file::fingerprint;
use cts_core::id::MediaId;
use cts_core::time::Time;
use cts_engine::jobs::index_path;
use cts_engine::pictures::{
    CardKey, Made, PICTURE_SIZE, Peaks, Pictures, PicturesEvent, Source, Wanted,
};
use cts_engine::render::Frame;
use cts_media::FrameFormat;
use gen_fixtures::{fixture, fixture_from, flash_beep, gif, tone_audio, tools_available, words};

const PATIENCE: Duration = Duration::from_secs(20);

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
        "pictures-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The service with a project folder and a place for cards.
struct Setup {
    dir: PathBuf,
    pictures: Pictures,
    events: Receiver<PicturesEvent>,
}

impl Setup {
    fn new() -> Setup {
        Setup::in_dir(temp_dir())
    }

    fn in_dir(dir: PathBuf) -> Setup {
        let (pictures, events) = Pictures::new(dir.join("cards")).unwrap();
        Setup {
            dir,
            pictures,
            events,
        }
    }

    /// Stops the service, which finishes its cache files, and starts a new one.
    fn restart(self) -> Setup {
        let Setup { dir, pictures, .. } = self;
        drop(pictures);
        Setup::in_dir(dir)
    }

    fn source(&self, path: &Path) -> Arc<Source> {
        Arc::new(Source {
            media: MediaId::from_u64(7),
            path: path.to_owned(),
            fingerprint: fingerprint(path).unwrap(),
            cache_dir: self.dir.join("cache"),
        })
    }

    fn next(&self) -> PicturesEvent {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Ok(event) = self.events.try_recv() {
                return event;
            }
            assert!(Instant::now() < deadline, "no event");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn quiet(&self) -> bool {
        thread::sleep(Duration::from_millis(150));
        self.events.is_empty()
    }

    fn slot(&self, source: &Arc<Source>, second: u32) -> Frame {
        self.pictures.want(vec![slot(source, second)]);
        picture(self.next())
    }

    fn waveform(&self, source: &Arc<Source>) -> Arc<Peaks> {
        self.pictures
            .want(vec![Wanted::Waveform(Arc::clone(source))]);
        loop {
            match self.next().made {
                Made::Waveform {
                    peaks,
                    complete: true,
                } => return peaks,
                Made::Waveform { .. } => {}
                other => panic!("{other:?}"),
            }
        }
    }

    fn impossible(&self, wanted: Wanted) {
        self.pictures.want(vec![wanted.clone()]);
        let event = self.next();
        assert_eq!(event.wanted, wanted);
        assert!(matches!(event.made, Made::NotPossible), "{event:?}");
    }
}

/// The card of the file as it is now.
fn card(path: &Path) -> Wanted {
    let metadata = fs::metadata(path).ok();
    let modified = metadata.as_ref().and_then(|m| m.modified().ok());
    let since = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    let since = since.unwrap_or_default();
    Wanted::Card(CardKey {
        path: path.to_owned(),
        size: metadata.map_or(0, |m| m.len()),
        modified: (since.as_secs(), since.subsec_micros()),
    })
}

fn slot(source: &Arc<Source>, second: u32) -> Wanted {
    Wanted::Slot {
        source: Arc::clone(source),
        second,
    }
}

fn picture(event: PicturesEvent) -> Frame {
    let Made::Picture(frame) = event.made else {
        panic!("{event:?}");
    };
    assert_eq!(frame.format(), FrameFormat::Rgba);
    let (width, height) = (frame.width(), frame.height());
    assert!(width == PICTURE_SIZE.0 || height == PICTURE_SIZE.1);
    assert_eq!(frame.data().len(), (width * height * 4) as usize);
    assert!(frame.data().as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    frame
}

/// The outline of `from..to` in `count` equal parts.
fn columns(peaks: &Peaks, from: Time, to: Time, count: i64) -> Vec<[f32; 2]> {
    let length = to.ticks() - from.ticks();
    let border = |n| Time::from_ticks(from.ticks() + length * n / count);
    (0..count)
        .map(|n| peaks.range(border(n), border(n + 1)))
        .collect()
}

/// The colour at a place given in hundredths of the width and height.
fn colour(frame: &Frame, x: u32, y: u32) -> [u8; 3] {
    let (x, y) = (frame.width() * x / 100, frame.height() * y / 100);
    let at = ((y * frame.width() + x) * 4) as usize;
    [0, 1, 2].map(|i| frame.data()[at + i])
}

#[track_caller]
fn assert_close(got: [u8; 3], wanted: [u8; 3]) {
    let close = got.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) <= 8);
    assert!(close, "{got:?} instead of {wanted:?}");
}

/// The colour of second `n` in [`seconds_clip`].
fn second_colour(n: u32) -> [u8; 3] {
    [n * 20, 255 - n * 20, 128].map(|v| v as u8)
}

/// 12 s of 320x180 at 10 fps, each second in its own colour, with a keyframe every `gop` frames.
fn seconds_clip(name: &str, gop: u32, more: &[&str]) -> PathBuf {
    let source = "color=c=black:s=320x180:r=10:d=12,format=rgb24,\
                  geq=r='floor(T)*20':g='255-floor(T)*20':b=128,\
                  scale=out_color_matrix=bt601:out_range=limited,format=yuv420p";
    let gop = gop.to_string();
    let mut args = words("-f lavfi -i");
    args.push(source);
    args.extend(words("-c:v libx264 -crf 10 -bf 2 -sc_threshold 0 -g"));
    args.push(&gop);
    args.extend(more);
    fixture(name, &args)
}

#[test]
fn a_slot_shows_its_second() {
    require_tools!();
    // A keyframe in every second; one in few seconds; a file whose timestamps start at 101.4 s.
    let late = ["-output_ts_offset", "100"];
    for clip in [
        seconds_clip("seconds-short.mp4", 7, &[]),
        seconds_clip("seconds-long.mp4", 250, &[]),
        seconds_clip("seconds-late.ts", 25, &late),
    ] {
        let setup = Setup::new();
        let source = setup.source(&clip);
        // Backwards too, and past the end.
        for second in [0, 3, 4, 11, 1, 8] {
            let frame = setup.slot(&source, second);
            assert_close(colour(&frame, 50, 50), second_colour(second));
        }
        assert_close(colour(&setup.slot(&source, 99), 50, 50), second_colour(11));
        // The missing frame index was saved for the next time.
        assert!(index_path(&source.cache_dir, source.media).is_file());
    }
}

#[test]
fn pictures_are_upright_and_keep_their_shape() {
    require_tools!();
    // Red on the left, blue on the right, then marked as turned by 90 degrees clockwise: red is on top.
    let sides = fixture(
        "sides.mp4",
        &words(
            "-f lavfi -i color=c=red:s=160x180:r=10:d=1 -f lavfi -i color=c=blue:s=160x180:r=10:d=1 \
             -filter_complex hstack -c:v libx264 -pix_fmt yuv420p",
        ),
    );
    let turned = ["-display_rotation", "-90"];
    let turned = fixture_from("sides-turned.mp4", &turned, &sides, &["-c", "copy"]);
    let setup = Setup::new();
    let frame = setup.slot(&setup.source(&turned), 0);
    assert_eq!((frame.width(), frame.height()), (102, 180));
    let (top, bottom) = (colour(&frame, 50, 20), colour(&frame, 50, 80));
    assert!(top[0] > 200 && top[2] < 50, "{top:?}");
    assert!(bottom[2] > 200 && bottom[0] < 50, "{bottom:?}");
}

#[test]
fn stills_and_animations_have_one_opaque_picture() {
    require_tools!();
    let half = "color=c=red@0.5:s=640x360,format=rgba";
    let still = fixture(
        "half-red.png",
        &["-f", "lavfi", "-i", half, "-frames:v", "1"],
    );
    let setup = Setup::new();
    let frame = setup.slot(&setup.source(&still), 0);
    assert_eq!((frame.width(), frame.height()), PICTURE_SIZE);
    // Half red on grey.
    assert_close(colour(&frame, 50, 50), [191, 64, 64]);

    let setup = Setup::new();
    let frame = setup.slot(&setup.source(&gif()), 0);
    assert_eq!((frame.width(), frame.height()), (270, 180));
}

#[test]
fn cards_show_any_file_and_are_kept() {
    require_tools!();
    let mut setup = Setup::new();
    let clip = setup.dir.join("clip.mp4");
    fs::copy(seconds_clip("seconds-long.mp4", 250, &[]), &clip).unwrap();
    let first = card(&clip);
    let cards = |setup: &Setup| fs::read_dir(setup.dir.join("cards")).unwrap().count();
    for _ in 0..2 {
        setup.pictures.want(vec![first.clone()]);
        assert_close(colour(&picture(setup.next()), 50, 50), second_colour(1));
        setup = setup.restart();
        assert_eq!(cards(&setup), 1);
    }
    // Another file under the same name.
    fs::copy(gif(), &clip).unwrap();
    // Asked for the version that is gone: nothing, not even from the cache.
    setup.impossible(first);
    setup.pictures.want(vec![card(&clip)]);
    assert_eq!(picture(setup.next()).width(), 270);
    let setup = setup.restart();
    assert_eq!(cards(&setup), 2);

    for path in [tone_audio(), setup.dir.clone(), setup.dir.join("missing")] {
        setup.impossible(card(&path));
    }
}

#[test]
fn waveform_of_a_known_sound() {
    require_tools!();
    let setup = Setup::new();
    let second = |s: f64| Time::from_ticks((s * Time::TICKS_PER_SECOND as f64) as i64);

    // 2 s of a tone, 0.5 loud on the left and 0.25 on the right.
    let peaks = setup.waveform(&setup.source(&tone_audio()));
    let tone = columns(&peaks, Time::ZERO, second(4.0), 40);
    for (column, [low, high]) in tone.into_iter().enumerate() {
        let expected = if column < 20 { 0.5 } else { 0.0 };
        assert!((high - expected).abs() < 0.01, "{column}: {high}");
        assert!((low + expected).abs() < 0.01, "{column}: {low}");
    }

    // Beeps of 0.1 s, in a video, at 0.5 s, 2 s and 4 s.
    let setup = Setup::new();
    let peaks = setup.waveform(&setup.source(&flash_beep()));
    let loud: Vec<usize> = (columns(&peaks, Time::ZERO, second(5.0), 50).iter())
        .enumerate()
        .filter_map(|(column, [_, high])| (*high > 0.7).then_some(column))
        .collect();
    // The next column has the rest of an entry on the border.
    assert_eq!(loud, [5, 6, 20, 21, 40, 41]);

    // Sound that starts 1 s after the picture stays there.
    let late = fixture(
        "late-sound.mov",
        &words(
            "-f lavfi -i color=s=64x64:r=10:d=3 -itsoffset 1 -f lavfi -i aevalsrc=0.5*cos(6000*t):d=2 \
             -c:v libx264 -c:a pcm_s16le",
        ),
    );
    let setup = Setup::new();
    let peaks = setup.waveform(&setup.source(&late));
    let sound = columns(&peaks, Time::ZERO, second(3.0), 6);
    assert!(sound[..2].iter().all(|c| c[1] < 0.01), "{sound:?}");
    assert!(sound[2..].iter().all(|c| c[1] > 0.45), "{sound:?}");

    // No sound at all.
    let silent = seconds_clip("seconds-short.mp4", 7, &[]);
    setup.impossible(Wanted::Waveform(setup.source(&silent)));
}

#[test]
fn a_new_request_replaces_the_old_one() {
    require_tools!();
    let setup = Setup::new();
    let source = setup.source(&seconds_clip("seconds-short.mp4", 7, &[]));
    setup.pictures.pause(true);
    setup
        .pictures
        .want((0..12).map(|n| slot(&source, n)).collect());
    let wanted = vec![slot(&source, 9), slot(&source, 2)];
    setup.pictures.want(wanted.clone());
    assert!(setup.quiet(), "nothing is made while paused");
    setup.pictures.pause(false);
    assert_eq!([setup.next().wanted, setup.next().wanted], wanted[..]);
    assert!(setup.quiet());
}

/// An hour of sound (the same minute again and again): takes a moment to read.
fn long_sound() -> PathBuf {
    let minute = fixture(
        "minute.m4a",
        &words("-f lavfi -i anoisesrc=a=0.3:r=48000:d=60:seed=1 -ac 2 -c:a aac -b:a 128k"),
    );
    fixture_from(
        "hour.m4a",
        &["-stream_loop", "59"],
        &minute,
        &["-c", "copy"],
    )
}

#[test]
fn a_waveform_shows_early_pauses_and_can_be_cancelled() {
    require_tools!();
    let setup = Setup::new();
    let source = setup.source(&long_sound());
    let waveform = Wanted::Waveform(Arc::clone(&source));
    let partial = |event: PicturesEvent| {
        let Made::Waveform { peaks, complete } = event.made else {
            panic!("{event:?}");
        };
        assert!(!complete);
        let hour = Time::from_seconds(3600).unwrap();
        columns(&peaks, Time::ZERO, hour, 3600)
            .iter()
            .filter(|c| c[1] > 0.0)
            .count()
    };
    setup.pictures.want(vec![waveform.clone()]);
    let first = partial(setup.next());
    assert!(first > 0);

    setup.pictures.pause(true);
    thread::sleep(Duration::from_millis(100));
    while setup.events.try_recv().is_ok() {}
    thread::sleep(Duration::from_millis(700));
    assert!(setup.events.is_empty(), "still working while paused");
    // Wanting it again changes nothing, and it goes on where it was.
    setup.pictures.want(vec![waveform]);
    setup.pictures.pause(false);
    assert!(partial(setup.next()) > first);

    // Something else is wanted now.
    let clip = card(&gif());
    setup.pictures.want(vec![clip.clone()]);
    let start = Instant::now();
    while setup.next().wanted != clip {}
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(setup.quiet());
    assert!(!source.cache_dir.join("waveforms").exists());
}

#[test]
fn a_pause_does_not_lose_the_picture_in_progress() {
    require_tools!();
    let setup = Setup::new();
    let source = setup.source(&seconds_clip("seconds-long.mp4", 250, &[]));
    let wanted: Vec<Wanted> = (0..12).rev().map(|n| slot(&source, n)).collect();
    setup.pictures.want(wanted.clone());
    let mut seen = Vec::new();
    // Has to be enough for opening the file and one picture, however busy the machine is.
    let mut running = Duration::from_millis(15);
    while seen.len() < wanted.len() {
        setup.pictures.pause(true);
        thread::sleep(Duration::from_millis(2));
        setup.pictures.pause(false);
        thread::sleep(running);
        let before = seen.len();
        while let Ok(event) = setup.events.try_recv() {
            seen.push(event.wanted.clone());
            picture(event);
        }
        if seen.len() == before {
            running *= 2;
            assert!(running < PATIENCE, "no picture after {seen:?}");
        }
    }
    assert_eq!(seen, wanted);
}

#[test]
fn nothing_is_written_after_clear() {
    require_tools!();
    let setup = Setup::new();
    let source = setup.source(&seconds_clip("seconds-short.mp4", 7, &[]));
    setup
        .pictures
        .want((0..12).map(|n| slot(&source, n)).collect());
    setup.next();
    let wait = setup.pictures.clear();
    thread::spawn(wait).join().unwrap();
    let made = setup.events.len();
    // As if the folder was moved: nothing may bring it back.
    fs::remove_dir_all(&source.cache_dir).unwrap();
    setup.quiet();
    assert_eq!(setup.events.len(), made);
    assert!(!source.cache_dir.exists());
    // Clearing an idle service doesn't wait for later work either.
    let wait = setup.pictures.clear();
    setup
        .pictures
        .want(vec![Wanted::Waveform(setup.source(&long_sound()))]);
    let start = Instant::now();
    wait();
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn cache_files_are_reused_unless_damaged_or_outdated() {
    require_tools!();
    let mut setup = Setup::new();
    let clip = setup.dir.join("clip.mov");
    fs::copy(flash_beep(), &clip).unwrap();
    let source = setup.source(&clip);
    let wave = |p: &Peaks| columns(p, Time::ZERO, Time::from_seconds(5).unwrap(), 9);
    let first = setup.slot(&source, 2);
    let outline = wave(&setup.waveform(&source));
    setup = setup.restart();

    // Without the media file, everything must come from the cache.
    let away = setup.dir.join("away.mov");
    fs::rename(&clip, &away).unwrap();
    let again = setup.slot(&source, 2);
    assert_close(colour(&again, 50, 50), colour(&first, 50, 50));
    assert_eq!(wave(&setup.waveform(&source)), outline);

    // Damaged files are not used, and written again once the media is back.
    let jpg = source
        .cache_dir
        .join(format!("thumbs/{}/2.jpg", source.media));
    let peaks = source
        .cache_dir
        .join(format!("waveforms/{}.peaks", source.media));
    let good = [fs::read(&jpg).unwrap(), fs::read(&peaks).unwrap()];
    for file in [&jpg, &peaks] {
        let mut bytes = fs::read(file).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x55;
        fs::write(file, bytes).unwrap();
    }
    setup.impossible(slot(&source, 2));
    setup.impossible(Wanted::Waveform(Arc::clone(&source)));
    fs::rename(&away, &clip).unwrap();
    setup.slot(&source, 2);
    setup.waveform(&source);
    setup = setup.restart();
    assert_eq!([fs::read(&jpg).unwrap(), fs::read(&peaks).unwrap()], good);

    // Another file took its place: the old pictures don't belong to it.
    fs::copy(seconds_clip("seconds-short.mp4", 7, &[]), &clip).unwrap();
    let replaced = setup.source(&clip);
    assert_close(colour(&setup.slot(&replaced, 2), 50, 50), second_colour(2));
}

#[test]
fn damaged_media_does_not_end_the_thread() {
    require_tools!();
    let setup = Setup::new();
    let clip = seconds_clip("seconds-long.mp4", 250, &["-movflags", "+faststart"]);
    let good = fs::read(&clip).unwrap();
    let cut = setup.dir.join("cut.mp4");
    fs::write(&cut, &good[..good.len() / 3]).unwrap();
    let noise = setup.dir.join("noise.mp4");
    let mut bytes = good.clone();
    let (from, mut value) = (good.len() / 3, 1_u32);
    for byte in &mut bytes[from..] {
        value = value.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (value >> 24) as u8;
    }
    fs::write(&noise, bytes).unwrap();
    let garbage = setup.dir.join("garbage.mp4");
    fs::write(&garbage, [0x5a; 4096]).unwrap();
    let empty = setup.dir.join("empty.mp4");
    fs::write(&empty, b"").unwrap();

    for (id, path) in (20..).zip([&cut, &noise, &garbage, &empty]) {
        let source = Arc::new(Source {
            media: MediaId::from_u64(id),
            ..(*setup.source(path)).clone()
        });
        let mut wanted: Vec<Wanted> = (0..12).map(|n| slot(&source, n)).collect();
        wanted.push(Wanted::Waveform(source));
        wanted.push(card(path));
        setup.pictures.want(wanted.clone());
        // Each gets exactly one answer.
        for wanted in wanted {
            assert_eq!(setup.next().wanted, wanted, "{path:?}");
        }
    }
    // The project knows another file than the one on disk.
    let other = Source {
        fingerprint: fingerprint(&cut).unwrap(),
        ..(*setup.source(&clip)).clone()
    };
    setup.impossible(slot(&Arc::new(other), 0));
    // Still alive.
    setup.slot(&setup.source(&clip), 5);
}

/// Half an hour of 1080p: the same minute again and again.
fn half_hour(name: &str, gop: &str) -> PathBuf {
    let mut args = words(
        "-f lavfi -i testsrc2=s=1920x1080:r=30:d=60,noise=alls=12:allf=t \
         -f lavfi -i anoisesrc=a=0.3:r=48000:d=60:seed=1 -c:v libx264 -preset veryfast -b:v 6M \
         -pix_fmt yuv420p -c:a aac -g",
    );
    args.push(gop);
    let minute = fixture(&format!("minute-{name}"), &args);
    fixture_from(name, &["-stream_loop", "29"], &minute, &["-c", "copy"])
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

#[test]
#[ignore = "measures speed; run in release"]
fn measure_pictures() {
    for (name, gop) in [("keyframe-1s.mp4", "30"), ("keyframe-8s.mp4", "250")] {
        let clip = half_hour(name, gop);
        let mut setup = Setup::new();
        let source = setup.source(&clip);
        // Saves the frame index, like an import.
        let start = Instant::now();
        setup.slot(&source, 1799);
        println!(
            "{name}: first picture without a frame index {:.0} ms",
            ms(start.elapsed())
        );
        setup = setup.restart();

        // What is on screen: the whole file, and then 20 s of it.
        for (what, seconds) in [
            ("spread", (0..28).map(|n| n * 64).collect::<Vec<u32>>()),
            ("neighbours", (901..921).collect()),
        ] {
            for round in ["made", "from the cache"] {
                let start = Instant::now();
                setup
                    .pictures
                    .want(seconds.iter().map(|s| slot(&source, *s)).collect());
                picture(setup.next());
                let first = start.elapsed();
                for _ in 1..seconds.len() {
                    picture(setup.next());
                }
                println!(
                    "{name}: {} {what}, {round}: first after {:.0} ms, each {:.1} ms",
                    seconds.len(),
                    ms(first),
                    ms(start.elapsed()) / seconds.len() as f64
                );
                setup = setup.restart();
            }
        }
        let folder = source.cache_dir.join(format!("thumbs/{}", source.media));
        let sizes: Vec<u64> = (fs::read_dir(folder).unwrap())
            .map(|file| file.unwrap().metadata().unwrap().len())
            .collect();
        println!(
            "{name}: {} bytes per picture",
            sizes.iter().sum::<u64>() / sizes.len() as u64
        );
        let start = Instant::now();
        setup.pictures.want(vec![card(&clip)]);
        picture(setup.next());
        println!("{name}: card {:.0} ms", ms(start.elapsed()));
    }
}

#[test]
#[ignore = "measures speed; run in release"]
fn measure_waveforms() {
    for (what, path) in [
        ("an hour of AAC", long_sound()),
        (
            "half an hour of 1080p with sound",
            half_hour("keyframe-1s.mp4", "30"),
        ),
    ] {
        let setup = Setup::new();
        let source = setup.source(&path);
        let start = Instant::now();
        setup
            .pictures
            .want(vec![Wanted::Waveform(Arc::clone(&source))]);
        setup.next();
        let first = start.elapsed();
        let peaks = setup.waveform(&source);
        println!(
            "{what}: first part {:.0} ms, all {:.0} ms",
            ms(first),
            ms(start.elapsed())
        );
        let setup = setup.restart();
        let start = Instant::now();
        setup.waveform(&source);
        let file = source
            .cache_dir
            .join(format!("waveforms/{}.peaks", source.media));
        let size = fs::metadata(file).unwrap().len();
        println!(
            "{what}: {size} bytes, read in {:.1} ms",
            ms(start.elapsed())
        );
        let start = Instant::now();
        let end = Time::from_seconds(3600).unwrap();
        for _ in 0..100 {
            std::hint::black_box(columns(&peaks, Time::ZERO, end, 2000));
        }
        println!(
            "{what}: 2000 ranges in {:.3} ms",
            ms(start.elapsed()) / 100.0
        );
    }
}
