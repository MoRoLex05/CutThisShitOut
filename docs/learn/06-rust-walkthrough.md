# Rust walkthrough for step 06

This is a guided tour through the code of steps 05 and 06, written for someone who can program but whose Rust is
rusty. Each stop has four parts:

- **Code:** a short excerpt. Open the file next to it; the excerpt is shortened.
- **What happens:** what the code does in this project.
- **Rust concept:** the language feature behind it, and a link to the matching chapter of
  [The Rust Book](https://doc.rust-lang.org/book/).
- **Try it:** one command or small change to see it for yourself.

Read it in order; later stops build on earlier ones. At the end is **your exercise** (section 9).

All commands run from the repository root.

---

## 1. A number with a meaning: `Time` (newtype)

**File:** `crates/cts-core/src/time.rs`, `struct Time`

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(i64);

impl Time {
    pub const TICKS_PER_SECOND: i64 = 254_016_000_000;
    pub const ZERO: Time = Time(0);

    pub fn checked_add(self, other: Time) -> Result<Time, TimeError> {
        self.0
            .checked_add(other.0)
            .map(Time)
            .ok_or(TimeError::Overflow)
    }
}
```

**What happens:** every time in the editor is a whole number of "ticks", where one second is 254,016,000,000
ticks. That number divides evenly by every common frame rate and sample rate, so frame 1001 at 29.97 fps lands
exactly on a tick, with no float rounding.

**Rust concept: the newtype pattern.** `struct Time(i64)` is a *tuple struct* with one field, reached as
`self.0`. In memory it is exactly an `i64`, but the compiler treats it as a different type. You can't
accidentally add a `Time` to a frame number or a byte count. `#[derive(...)]` asks the compiler to write the
standard trait implementations for you: `Copy` means it gets copied like an integer instead of moved, and
`PartialOrd`/`Ord` make `<` and sorting work.

`checked_add` shows a chain you'll see everywhere:
- `i64::checked_add` returns `Option<i64>`: `Some(sum)`, or `None` on overflow.
- `.map(Time)` wraps the number inside the `Some` into a `Time`. A tuple struct's name works as a function!
- `.ok_or(TimeError::Overflow)` turns `Option` into `Result`: `None` becomes `Err(Overflow)`.

Plain `+` on `i64` would panic in debug builds and silently wrap around in release builds. This project switches
overflow checks on for `cts-core` even in release builds (see `Cargo.toml`), and uses `checked_*` wherever a
time can get large.

Book: [ch. 5.1 Structs](https://doc.rust-lang.org/book/ch05-01-defining-structs.html) (tuple structs),
[ch. 6.1 Enums and `Option`](https://doc.rust-lang.org/book/ch06-01-defining-an-enum.html).

**Try it:** `cargo test -p cts-core --test time` runs the time tests. Then open `crates/cts-core/tests/time.rs`,
read `ntsc_round_trip_for_a_million_frames` and `overflow_at_the_i64_limit_is_an_error_not_a_panic`, and run just
one of them: `cargo test -p cts-core --test time million`.

---

## 2. Errors are values: `Result`, `?` and `thiserror`

**Files:** `crates/cts-media/src/error.rs` (`MediaError`), `crates/cts-media/src/time.rs` (`pts_to_time`)

```rust
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("FFmpeg cannot open {path}: {message}")]
    Open { path: PathBuf, message: String },

    #[error(transparent)]
    Time(#[from] TimeError),
    // ...
}

pub fn pts_to_time(pts: i64, time_base: Rational) -> Result<Time, MediaError> {
    if pts == NO_TIMESTAMP {
        return Err(MediaError::MissingTimestamp);
    }
    check_time_base(time_base)?;
    Time::from_units(pts, time_base).map_err(|source| MediaError::Timestamp {
        pts,
        time_base: format_rational(time_base),
        source,
    })
}
```

**What happens:** FFmpeg stamps each video frame with a count in its own unit (e.g. 1/90000 s). `pts_to_time` is
the **only** place in the program that turns such a count into a `Time`. If two places converted differently,
the player could show the wrong frame.

**Rust concept: errors as return values.** Rust has no exceptions. A function that can fail returns
`Result<T, E>`, which is either `Ok(value)` or `Err(error)`. The caller must handle both, or the compiler
complains.

- `?` after a `Result` means: "if this is `Err`, return that error from my function right now, otherwise give
  me the value". `check_time_base(time_base)?;` is a one-line early return.
- `?` also converts the error type if a `From` implementation exists. `#[from] TimeError` makes `thiserror`
  write `impl From<TimeError> for MediaError`, so inside a function returning `MediaError`, a `TimeError` can
  be propagated with `?` too.
- `.map_err(|source| ...)` converts the error by hand when you want to add context (here: which pts and time
  base failed). `|source| ...` is a closure, an inline function (see section 7).
- `thiserror` is a crate that writes the boring parts. `#[error("...")]` becomes the `Display` text, and
  `{path}` refers to the variant's field.

An enum variant can carry named fields (`Open { path, message }`), like a small struct. This is the most
important Rust feature to get comfortable with: one type that is "one of these shapes".

Book: [ch. 9.2 `Result` and `?`](https://doc.rust-lang.org/book/ch09-02-recoverable-errors-with-result.html).

**Try it:** in `crates/cts-media/src/time.rs`, find the tests at the bottom (`mod tests`) and run them with
`cargo test -p cts-media --lib time::`. Look at how a test checks for a specific error with
`matches!(err, MediaError::Timestamp { .. })`: `..` means "ignore the other fields".

---

## 3. The project file: structs, enums with data, and serde

**File:** `crates/cts-core/src/model/clip.rs`

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub id: ClipId,
    pub track: TrackId,
    pub start: Time,
    pub duration: Time,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkId>,
    pub content: ClipContent,
    pub timing: Timing,
    // ...
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipContent {
    Visual { media: MediaId, #[serde(default, skip_serializing_if = "is_default")] look: Look },
    Audio  { media: MediaId, /* stream, mix */ },
    Text   { text: TextSpec, /* look */ },
}
```

…which is written to `project.ctso.json` as:

```json
{
  "id": "00000000000000c3",
  "track": "00000000000000a1",
  "start": "0",
  "duration": "3",
  "link": "00000000000000d4",
  "content": { "type": "visual", "media": "8c1f2a9e04b7d3a1" },
  "timing": { "type": "play", "source_in": "2.5", "speed": { "rate": "1/2" } }
}
```

**What happens:** these types *are* the project file. Saving turns a `Project` into JSON and loading turns JSON
back into it. A clip of a video and its audio clip share the same `link` id, so they move together.

**Rust concepts:**
- **`Option<T>`** instead of `null`. `link: Option<LinkId>` is either `Some(id)` or `None`, and the compiler makes
  you check before using the id.
- **Enums with data** again. A clip's content is *either* a picture, *or* audio, *or* text. Each variant has
  exactly the fields that make sense for it. In Java or TypeScript this would be a class hierarchy or a union
  with a `type` field. Here, a `match` on the enum must handle every variant.
- **Derive macros with attributes.** `Serialize`/`Deserialize` come from the `serde` crate, and the
  `#[serde(...)]` lines tune the JSON:
  - `tag = "type"` writes the variant name into a `"type"` field.
  - `skip_serializing_if` leaves default values out of the file.
  - `deny_unknown_fields` refuses a typo like `"durration"` instead of silently ignoring it.
- `Time` writes itself as a seconds string (`"2.5"`, `"1001/30000"`) because `time.rs` implements `Serialize`
  for it by hand (`impl Serialize for Time`).

Book: [ch. 6.2 `match`](https://doc.rust-lang.org/book/ch06-02-match.html). Serde: <https://serde.rs/attributes.html>.

**Try it:** run `cargo test -p cts-core --test model` (30 tests). Open
`crates/cts-core/tests/fixtures/adr0004-example.ctso.json`, change one field name in a clip to a typo, and run the
tests again. The error message names the line. Undo the change afterwards.

---

## 4. Generic code with traits: `HasId` and `deserialize_unique`

**File:** `crates/cts-core/src/model/mod.rs`

```rust
trait HasId {
    type Id: Ord + Copy + fmt::Display;
    const WHAT: &'static str;
    fn id(&self) -> Self::Id;
}

fn deserialize_unique<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: HasId + Deserialize<'de>,
{
    let items = Vec::<T>::deserialize(deserializer)?;
    let mut seen = BTreeSet::new();
    for item in &items {
        if !seen.insert(item.id()) {
            return Err(de::Error::custom(format!(
                "two items of kind {} have the same id {}", T::WHAT, item.id()
            )));
        }
    }
    Ok(items)
}
```

**What happens:** clips, media and sequences all have an id. When a file is loaded, two clips with the same id
must be refused. Instead of writing that check three times, it is written once for "anything that has an id".

**Rust concepts:**
- **A trait** is an interface: a list of functions (and here also a *type* `Id` and a *constant* `WHAT`) that a
  type promises to provide. `impl HasId for Clip { ... }` in `clip.rs` keeps that promise for clips.
- **Generics with bounds.** `T: HasId + Deserialize<'de>` means "any type `T`, as long as it implements both
  traits". The compiler makes one copy of the function per type used, so this costs no speed.
- **`'de` is a lifetime parameter.** You can mostly ignore it here: serde uses it to say "the input text lives
  at least this long". You rarely have to write lifetimes in your own code.
- `BTreeSet::insert` returns `false` if the value was already in the set, which is a neat way to find
  duplicates.
- `for item in &items` loops over *references* (`&T`), so `items` is not consumed and can still be returned.

Book: [ch. 10 Generics, traits and lifetimes](https://doc.rust-lang.org/book/ch10-00-generics.html).

**Try it:** find the three `impl HasId for ...` blocks with `grep -rn "impl HasId" crates/cts-core`.

---

## 5. Different shapes in memory and on disk: `From` conversions

**File:** `crates/cts-core/src/model/sequence.rs`

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(into = "SequenceFile", from = "SequenceFile")]
pub struct Sequence {
    // ...
    pub clips: BTreeMap<ClipId, Clip>,
}

impl From<Sequence> for SequenceFile {
    fn from(sequence: Sequence) -> SequenceFile {
        let mut clips: Vec<Clip> = sequence.clips.into_values().collect();
        clips.sort_by_key(|clip| {
            let slot = track_slot(&sequence.video_tracks, &sequence.audio_tracks, clip.track);
            (slot, clip.start, clip.id)
        });
        // ...
    }
}
```

**What happens:** in memory, clips live in a map (find a clip by id quickly). In the file they are a list sorted
by track, then start time, then id. A diff of two saves then looks the way a human expects: clips in timeline
order, and the same project always gives the same bytes.

**Rust concepts:**
- **Ownership and moves.** `from(sequence: Sequence)` takes the sequence *by value*: the function owns it and
  may take it apart. `sequence.clips.into_values()` moves the clips out of the map, without copying them.
  After that the old map is gone, and the compiler won't let you use it by mistake.
- **Iterators.** `into_values()` gives an iterator, and `.collect()` builds a `Vec` from it. The type
  annotation `Vec<Clip>` tells `collect` what to build.
- **Tuples compare element by element.** `(slot, clip.start, clip.id)` sorts by slot first, then start, then
  id, because tuples of `Ord` types are `Ord` themselves.
- **`From`/`Into`** are the standard conversion traits. Implementing `From<A> for B` gives you `a.into()` for
  free. `#[serde(into, from)]` tells serde to convert through `SequenceFile` when writing and reading.

Book: [ch. 4 Ownership](https://doc.rust-lang.org/book/ch04-00-understanding-ownership.html) (the single most
important chapter: re-read it if anything feels strange),
[ch. 13.2 Iterators](https://doc.rust-lang.org/book/ch13-02-iterators.html).

---

## 6. Finding the frame at a time: binary search and stable sort

**File:** `crates/cts-media/src/index.rs` (`FrameIndex`)

```rust
// `sort_by_key` is stable: frames with equal PTS keep their decode order.
raw_frames.sort_by_key(|raw| raw.pts);

pub fn frame_at(&self, t: Time) -> Option<usize> {
    // `partition_point` is a binary search: it returns how many frames have `time <= t`.
    let count = self.frames.partition_point(|frame| frame.time <= t);
    count.checked_sub(1)
}
```

**What happens:** the frame index is a sorted list of every frame's timestamp in a clip. To show time `t`, the
player needs "the last frame that starts at or before `t`". Some files have two frames with the same timestamp;
the project's rule (ADR 0002) is that the later one in decode order wins. A *stable* sort keeps equal items in
their original order, so "last in the list" is "last decoded".

**Rust concepts:**
- **Slices** (`&[T]`): a view into a list. `partition_point` works on any sorted slice and takes a closure that
  says "is this element still on the left side?".
- `count.checked_sub(1)` returns `None` if `count` is 0 (the time is before the first frame). `usize` can't go
  negative, so `0 - 1` would panic. `checked_sub` turns that into a clean `None`.
- `&self` methods borrow the index read-only; many parts of the program can ask it at the same time.

**Try it:** `cargo run -p cts-media --example probe -- <some video file>` prints the probe summary. Add
`--frames` to list every frame timestamp.

---

## 7. GTK callbacks: closures, `Rc`, `Weak` and `RefCell`

**Files:** `crates/cts-app/src/browser/places.rs`, `crates/cts-app/src/browser/listing.rs`

```rust
type GoHandler = Rc<RefCell<Option<Box<dyn Fn(PathBuf)>>>>;

let on_go: GoHandler = Rc::new(RefCell::new(None));
for (label, icon, path) in fixed {
    let button = place_button(label, icon);
    let handler = on_go.clone();
    button.connect_clicked(move |_| {
        if let Some(go) = handler.borrow().as_ref() {
            go(path.clone());
        }
    });
}
```

```rust
let weak = Rc::downgrade(&self.inner);
self.inner.list.connect_activate(move |_, position| {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    // ... use inner ...
});
```

**What happens:** clicking "Videos" must tell the browser to open that folder. But the button is created before
anyone has said what "open a folder" should do, so the handler is stored in a shared, initially empty slot.

**Rust concepts:** this is the hardest stop. Take it slowly.
- **Closures.** `move |_| { ... }` is an anonymous function. `move` means it takes ownership of the variables it
  uses (`handler`, `path`), because GTK keeps the closure around long after this function has returned.
- **`Rc<T>`** (reference counted) lets several owners share one value. `on_go.clone()` doesn't copy the handler;
  it makes another pointer to the same slot and increases the count. The value is freed when the last `Rc` is
  dropped.
- **`RefCell<T>`** allows changing a value through a shared reference. Normally Rust forbids that at compile
  time. `RefCell` checks it at run time instead: `.borrow()` to read, `.borrow_mut()` to write. Two
  `borrow_mut()` calls at the same moment would panic.
- **`Box<dyn Fn(PathBuf)>`** is "some function taking a `PathBuf`", stored on the heap. `dyn` means the exact
  type is only known at run time (every closure has its own unnamed type).
- **`Weak`**: if a widget's callback held a strong `Rc` to the browser, and the browser holds the widget, they
  would keep each other alive forever (a memory leak). `Rc::downgrade` makes a weak pointer that doesn't keep the
  value alive. `weak.upgrade()` returns `Some` while the browser still exists.
- **`let ... else`**: `let Some(inner) = weak.upgrade() else { return; };` means "unpack, or leave the function".
  It saves one level of nesting compared with `if let`.

GTK code in Rust always looks a bit like this. Single-threaded `Rc`/`RefCell` is fine because GTK runs on one
thread.

Book: [ch. 13.1 Closures](https://doc.rust-lang.org/book/ch13-01-closures.html),
[ch. 15.4 `Rc`](https://doc.rust-lang.org/book/ch15-04-rc.html),
[ch. 15.5 `RefCell`](https://doc.rust-lang.org/book/ch15-05-interior-mutability.html),
[ch. 15.6 `Weak`](https://doc.rust-lang.org/book/ch15-06-reference-cycles.html).

---

## 8. Decoding video and audio (M2, M3)

### 8a. Filling a buffer: `&mut [f32]` and a queue of enum values

**File:** `crates/cts-media/src/audio.rs`, `AudioDecoder::read`

```rust
enum Block {
    Silence { frames: usize },
    Samples { values: Vec<f32>, next: usize },
}

pub fn read(&mut self, out: &mut [f32]) -> Result<usize, MediaError> {
    // ... decode until enough is pending ...
    let mut written = 0;
    while written < wanted {
        let Some(block) = self.pending.front_mut() else {
            break;
        };
        let room = wanted - written;
        let block_done = match block {
            Block::Silence { frames } => {
                let count = room.min(*frames * OUTPUT_CHANNELS);
                out[written..written + count].fill(0.0);
                *frames -= count / OUTPUT_CHANNELS;
                written += count;
                *frames == 0
            }
            Block::Samples { values, next } => {
                let count = room.min(values.len() - *next);
                out[written..written + count].copy_from_slice(&values[*next..*next + count]);
                *next += count;
                written += count;
                *next == values.len()
            }
        };
        if block_done {
            self.pending.pop_front();
        }
    }
    // ...
}
```

**What happens:** the audio output (later, in E3) hands the decoder an empty buffer: "fill this with 48 kHz
stereo". The decoder keeps a queue of finished pieces. Some are real samples; others are just "N frames of
silence", for example before a clip's sound starts, so seeking far ahead doesn't fill memory with zeros. `read`
copies from the front of the queue until the buffer is full, and returns how many values it wrote.

**Rust concepts:**
- **The caller owns the buffer**, and the function only borrows it writable (`&mut [f32]`). It can reuse the
  same buffer for every call, and returning a count is the same idea as `read()` on a file. (`read` still decodes
  and reads the file inside, so it must not run on the UI thread or the real-time audio callback. E3 will put a
  worker thread and a ring buffer in between.)
- **Slicing**: `out[a..b]` is a sub-slice. `.fill(0.0)` and `.copy_from_slice(..)` write into it. If the
  lengths differ, `copy_from_slice` panics: Rust checks every slice bound.
- **`match` on a mutable reference**: `block` is `&mut Block`, so in `Block::Silence { frames }` the name
  `frames` is a `&mut usize`. `*frames -= ..` changes the value *inside the queue*. The `match` also produces a
  value (`block_done`): in Rust, `match` and `if` are expressions.
- **`VecDeque`**: a double-ended queue. `front_mut()` peeks at the first element, and `pop_front()` removes it.

### 8b. Talking to C code: `unsafe`, raw pointers and `Drop`

**File:** `crates/cts-media/src/vaapi.rs`, `VaapiDevice`

```rust
pub(crate) struct VaapiDevice {
    buffer: *mut ffi::AVBufferRef,
}

impl Drop for VaapiDevice {
    fn drop(&mut self) {
        // SAFETY: we own exactly one reference, created in `open`. `av_buffer_unref` releases it and sets
        // the pointer to null, so it can't be released twice.
        unsafe { ffi::av_buffer_unref(&mut self.buffer) };
    }
}
```

**What happens:** FFmpeg is a C library. Opening the GPU decoder gives back a C pointer that must be released
exactly once. `VaapiDevice` wraps that pointer so the rest of the code never sees it.

**Rust concepts:**
- **`unsafe`** doesn't switch off the borrow checker. It allows a few extra things, such as calling C
  functions and dereferencing raw pointers (`*mut T`), where the compiler can't prove safety. The project rule:
  every `unsafe` block gets a `// SAFETY:` comment that argues why it is fine, and all of it lives in a few
  files (`vaapi.rs`, `raw.rs`). `cts-core` forbids `unsafe` completely (`#![forbid(unsafe_code)]`).
- **`Drop`** is Rust's destructor. It runs automatically when the value goes out of scope, so you can't forget
  to release the device, and it never runs twice. This pattern is called RAII. Files, locks and GTK objects
  work the same way.
- **`unsafe impl Send`**: `Send` means "may be moved to another thread". Raw pointers aren't `Send` by default,
  because the compiler can't know. The comment above it explains why moving this one is fine.

### 8c. Saying *why*: enums as status values

**File:** `crates/cts-media/src/video.rs`

```rust
pub enum SoftwareReason {
    NotRequested,
    DisabledByEnvironment,
    NoDevice,
    CodecNotSupported,
    GpuRefusedStream,
    HardwareFailed(String),
}

pub enum DecodePath {
    Hardware,
    Software(SoftwareReason),
}
```

**What happens:** the decoder uses the GPU when it can and falls back to the CPU when it can't. Instead of a
`bool` it reports *why* it runs in software, so a log line or the UI can say "this codec has no GPU support" instead
of just "slow".

**Rust concept:** an enum can nest another enum (`Software(SoftwareReason)`) and carry text
(`HardwareFailed(String)`). Compared with `hw: bool` plus `reason: Option<String>`, impossible combinations
like "hardware, but with a failure reason" can't even be written down. "Make invalid states unrepresentable" is
a common Rust design goal.

**Try it:** `cargo run -p cts-media --example frame -- <video> 1.0 /tmp/out.png` decodes the frame at 1.0 s into a
PNG. Run it again with `CTS_DISABLE_VAAPI=1` in front, and compare the "decoded by" line in the output.

---

## 9. Your turn: `file_kind` and `is_hidden`

**File:** `crates/cts-app/src/browser/kind.rs`

The file browser has to decide which files to show and which icon to give them. That decision is yours to
write. The enum, the function signatures and 13 tests are ready; the two function bodies are `todo!()`.

```rust
pub enum FileKind { Video, Image, Audio }

pub fn file_kind(path: &Path) -> Option<FileKind>   // judge a file by its extension
pub fn is_hidden(name: &str) -> bool                 // bonus: names starting with '.'
```

**Rules**
- Extensions, compared without caring about case (`CLIP.MP4` is a video):
  - Video: `mp4 mov mkv webm m4v`
  - Image: `gif webp png jpg jpeg apng`
  - Audio: `mp3 wav m4a aac flac ogg opus`
- Anything else, and a path without an extension, gives `None`.
- `is_hidden(".config")` is `true`; `is_hidden("a.b")` and `is_hidden("")` are `false`.

**Run the tests:** `cargo test -p cts-app kind`. At first all 13 fail with "not yet implemented". You are done
when all 13 pass. While the exercise is open:
- `cargo run -p cts-app` crashes as soon as the browser lists a folder, because it calls your functions.
- `cargo clippy` complains that the `FileKind` variants are "never constructed".

Both go away with your solution.

**Hints** (read only as far as you need):
1. `Path` has a method that returns the extension. Look it up: <https://doc.rust-lang.org/std/path/struct.Path.html>.
   What does it return, and why is that not a `&str`?
2. Linux file names don't have to be valid text (UTF-8). That's why you get an `&OsStr`. It has a method that
   gives you `Option<&str>`.
3. You now have several `Option`s in a row. Two ways to unpack them: `let Some(x) = ... else { return None; };`,
   or the `?` operator, which works on `Option` just like on `Result` (section 2) inside a function that returns
   `Option`.
4. To ignore case, make a lowercase copy: `to_lowercase()` or `to_ascii_lowercase()`. Think about what type you
   get back (`String`), and how to `match` a `String` against string literals (hint: `.as_str()`).
5. `match` can list several values in one arm: `"mp4" | "mov" => ...`.
6. For `is_hidden`: `str` has a method for "does it begin with ...". Check how it behaves for `""`.

When the tests pass, tell me in chat. I'll review your solution and show you what could be written more
idiomatically, and why. There's no single right answer: several styles are fine.

---

## Cheat sheet

| You see | It means |
|---|---|
| `&x` / `&mut x` | borrow `x` read-only / writable, without taking ownership |
| `x.clone()` | an explicit copy (for `Rc`: another pointer to the same value) |
| `Option<T>` | `Some(value)` or `None`, instead of null |
| `Result<T, E>` | `Ok(value)` or `Err(error)`, instead of exceptions |
| `?` | on `Err`/`None`: return it from the function now; otherwise unwrap the value |
| `match x { A => .., B => .. }` | switch that must cover every case |
| `if let Some(v) = x { .. }` | run only if `x` is `Some` |
| `let Some(v) = x else { return; };` | unpack or leave |
| `impl Trait for Type` | `Type` fulfils the interface `Trait` |
| `#[derive(...)]` | let the compiler write standard trait impls |
| `|a, b| a + b` / `move |..| ..` | closure / closure that takes ownership of what it uses |
| `'a`, `'de` | lifetime: how long a borrowed value lives. Usually inferred |
| `todo!()` | placeholder that compiles but panics when reached |
