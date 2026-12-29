# ADR 0001: UI toolkit

**Status:** Accepted · **Date:** 2026-12-01 · **Deciders:** owner (merges), architect agent (proposes)
**Related:** [0002 media backend](0002-media-backend.md), [0003 preview and playback](0003-preview-and-playback.md)

## In one paragraph

We build the user interface with **GTK 4 through the gtk4-rs bindings**, styled entirely by our own CSS
stylesheet, **without libadwaita** and **without a framework layer such as Relm4**. GTK is the only candidate
that does everything on the list natively on Wayland today: dropping files from the file manager into the app,
showing GPU video textures (including a zero-copy path for hardware-decoded video), drawing a custom timeline
on the GPU, popovers, keyboard shortcuts, text input and accessibility. It is old, boring and well documented,
which is what we want. GTK's list widgets also make the owner's **in-app file browser** (instead of a system
file chooser) straightforward. The price is that GTK's object system (GObject) is verbose in Rust, and a fully custom
look means writing and maintaining a complete stylesheet. Slint was the strongest alternative and lost mainly
because it (like iced and egui) still cannot receive files dropped from the file manager on Wayland.

## Context

The requirements (see `docs/QUESTION_CATALOG.md`, sections 0, 1 and 3):

- **Look:** Clipchamp-style custom dark theme. Icon sidebar on the left, media panel, central preview,
  context panel on the right ("edit what's selected", with collapsible "More" sections), toolbar,
  multi-track timeline with V1/V2/A1/A2 tracks, waveforms and thumbnails.
- **Hard UI rules:** at most one level of popover, never a menu inside a menu, no floating windows,
  short flat right-click menus, a **Ctrl+K command palette**.
- **Input:** mouse first plus shortcuts; drag and drop (media panel to timeline, and importing by dropping files
  from the file manager).
- **No system file chooser** (owner, 2026-12-01): files are found in an **in-app file browser** in the left
  media panel and dragged to the timeline. Import asks "copy or hard link" in an inline bar, not a dialog.
- **Platform:** Linux only, Wayland on Hyprland. Weak laptop: Intel HD 520 GPU, 2 cores / 4 threads.
- **Owner:** a Rust learner who reads every diff. The code has to stay understandable.
- **The UI thread must never block.**

Words used below:

- **Toolkit:** the library that draws windows, buttons and lists, and turns mouse and keyboard events into
  calls into our code.
- **Wayland:** the modern Linux display protocol. **Hyprland** is the Wayland compositor (the program that puts
  all windows on the screen) the owner uses.
- **winit:** the Rust library that Slint, iced and egui use to open windows and receive input events.
- **Texture:** an image that lives in GPU memory and can be drawn quickly.
- **dmabuf:** a Linux way to share a GPU buffer between programs or libraries without copying it. It is the
  basis of "zero-copy" video display.
- **Custom-drawn widget:** a widget whose pixels we draw ourselves (rectangles, text, images), as opposed to
  composing ready-made buttons and lists. The timeline is the main one.

### Facts checked (December 2026)

- Installed: GTK 4.24.2, libadwaita 1.10. Latest crates: `gtk4` 0.11.5 (September 2026), `libadwaita` 0.9.2,
  `relm4` 0.11.0, `slint` 1.19.1 (November 2026), `iced` 0.14.0 (December 2025, last minor release),
  `egui`/`eframe` 0.37.0 (October 2026), `tauri` 2.13.0. Versions from the crates.io API.
- Slint 1.19.1, iced 0.14 and eframe 0.37 all depend on **winit 0.30**. winit 0.30 does not deliver dropped
  files on Wayland; the fix (a new drag-and-drop API) was merged in July 2026 for the **0.31 line, which is
  still in beta** (0.31.0-beta.4). egui's own issue says it is blocked on a new winit release.
  Sources: [winit PR #4729](https://github.com/rust-windowing/winit/pull/4729),
  [winit issue #4810](https://github.com/rust-windowing/winit/issues/4810),
  [egui issue #8805](https://github.com/emilk/egui/issues/8805).
- GTK 4.14 added `GdkDmabufTextureBuilder` (wrap a dmabuf as a texture) and `GtkGraphicsOffload` (hand a
  video texture to the compositor as a separate layer, "subsurface", so it is not copied). GTK 4.20 added
  YUV memory formats such as NV12, so decoded video frames can be uploaded without first converting them to
  RGB on the CPU. Sources: [GTK blog: Introducing graphics offload](https://blog.gtk.org/2023/11/15/introducing-graphics-offload/),
  [GTK MR 7914 (YUV memory formats)](https://gitlab.gnome.org/GNOME/gtk/-/merge_requests/7914),
  [GdkDmabufTextureBuilder docs](https://docs.gtk.org/gdk4/class.DmabufTextureBuilder.html).
- Tauri on Linux uses WebKitGTK, which has a history of graphics-driver problems and of not using hardware
  video decoding. Source: [Tauri: Linux graphics issues](https://v2.tauri.app/develop/debug/linux-graphics/).
- Slint is licensed `GPL-3.0-only OR Slint Royalty-free OR commercial`; usable from a GPL-3.0-or-later app.
- Slint's documented video examples use GStreamer or FFmpeg and hand frames over as images or through an
  OpenGL "underlay". Source: [Slint examples](https://github.com/slint-ui/slint/tree/master/examples).

## Options considered

### A. GTK 4 via gtk4-rs (with our own CSS)

GTK is the toolkit behind GNOME apps. gtk4-rs is the official Rust binding, maintained by the gtk-rs team.

Pros:
- **Everything we need is built in and works on Wayland today:** file drop from the file manager
  (`DropTarget` with a file list), drag and drop inside the app, popovers (a popover is a small panel attached
  to the main window, not a separate window), keyboard shortcut controllers, text entry with input methods,
  accessibility.
- **An in-app file browser is all stock parts:** `gtk::DirectoryList` lists one folder asynchronously (no UI
  freeze on a big Downloads folder) and can watch it for changes; `FilterListModel`/`SortListModel` show only
  media files in a sensible order; `ListView` (MVP: rows with file-type icons) and `GridView` (phase 2: cards
  with thumbnails) only create widgets for the visible rows, so thousands of files are fine. Source: [GtkDirectoryList](https://docs.gtk.org/gtk4/class.DirectoryList.html).
- **Video display:** textures from memory (including NV12 YUV since 4.20) and from dmabufs, plus graphics
  offload for zero-copy hardware video on Wayland. This is exactly the path for ADR 0003.
- **Custom drawing:** a widget can implement `snapshot()` and emit GPU drawing commands (rectangles, rounded
  rectangles, textures, text, paths). GTK's renderer (GSK) draws them with OpenGL or Vulkan, so a timeline with
  thumbnails and waveforms is cheap to redraw, and only when something changed.
- **Styling:** CSS covers colours, spacing, corner radius, borders, fonts, hover and selected states. A dark
  Clipchamp look is reachable.
- **Text:** Pango is a first-class text engine. The same Pango/Cairo stack can later render meme text and titles
  for preview and export (ADR 0003), so the UI and the output use one text engine.
- **Maturity:** 15+ years of production use, large documentation, the "GUI development with Rust and GTK 4"
  book, many real Rust apps to learn from. Already installed on the machine.
- **Light:** native code, no browser engine, idles at near zero CPU.

Cons:
- **GObject boilerplate.** Custom widgets need GObject "subclassing" (two structs per widget, an `imp`
  module, `#[glib::object_subclass]`). It is the least Rust-like part and the main learning hurdle.
- **Shared state** in callbacks needs `Rc<RefCell<…>>` and the `clone!` macro. Easy to get wrong without
  discipline; we counter that with one clear app-state pattern (see Decision).
- **CSS has limits:** some built-in widgets resist restyling, and the default theme leaks through unless we
  style everything we use. Our custom-drawn widgets (timeline) cannot be styled with CSS at all; their colours
  live in a Rust theme module.
- **GNOME-flavoured defaults** (for example `PopoverMenu` supports nested submenus); we must simply not use them.
- Linux-first; fine here because the app is Linux-only.

### B. Slint

A declarative toolkit with its own UI language (`.slint` files), built for custom-styled apps.

Pros:
- Designed for exactly this kind of fully custom look; styling is natural, not a fight with a default theme.
- Clean separation of UI description and Rust logic; good live-preview tooling; active company behind it.
- Light renderer; context menus and popups exist.

Cons:
- **No file drop from the file manager on Wayland** until it moves to winit 0.31 (still beta). A workaround
  (running under XWayland) costs scaling and smoothness on Hyprland.
- **Custom drawing is limited:** no immediate drawing canvas. A timeline must be built from many small
  elements and `Path`s, or rendered into an image by our own code every time it changes.
- **Video:** frames go in as CPU images (copied every frame) or through an OpenGL underlay that needs
  hand-written GL code. No documented dmabuf or graphics-offload path.
- A second language (`.slint`) for the owner to learn, and fewer real-world desktop apps of this kind to copy from.
- Licence is fine for us (GPL option), but it is a dual-licence product, so contributions and terms follow the company.

### C. iced

An Elm-style toolkit (state, messages, update, view) on top of wgpu (a Rust GPU API).

Pros:
- The Elm architecture is very easy to reason about: all state in one place, every change is a message.
- `canvas` widget is good for a custom timeline; `shader` widget allows custom GPU drawing for video.

Cons:
- **Pre-1.0 with breaking changes** between releases and long gaps (0.14 in December 2025; only patch releases since).
  Documentation is thin; much knowledge lives in examples and chat.
- **Same winit 0.30 file-drop gap on Wayland.**
- Video needs our own wgpu texture code; no zero-copy dmabuf path.
- Styling is possible but every widget style is Rust code; rich widgets (text input, lists) are less polished
  than GTK's.

### D. egui (eframe)

An "immediate mode" toolkit: the whole UI is described again in code on every frame it repaints.

Pros:
- By far the easiest to learn and to draw custom things with; updating a video texture every frame is a one-liner.
- Huge user base, active maintenance.

Cons:
- **The look is hard to make sleek.** Theming covers colours and spacing but apps tend to look like egui;
  Clipchamp-like polish (cards, animations, nice popovers) is a lot of work.
- Complex layouts (side panels with responsive contents) are awkward in immediate mode.
- Repaints re-run the whole UI code; fine in general, but during playback it costs CPU on a 2-core laptop.
- **Same winit 0.30 file-drop gap on Wayland.** Accessibility and text input are weaker than GTK.

### E. Tauri with a web frontend

A Rust backend plus an HTML/CSS/JavaScript UI shown in the system web view (WebKitGTK on Linux).

Pros:
- CSS and the web ecosystem make the Clipchamp look the easiest of all options.
- Drag and drop, menus and canvas drawing are well known web techniques.

Cons:
- **Two languages:** the UI would be TypeScript/JavaScript, not Rust. The owner wants to learn Rust.
- **Video preview is the weak spot:** our decoded frames must cross from Rust into the web view every frame
  (serialised over IPC, slow), or the web view's own `<video>` element is used, which cannot do our timeline
  logic and on Linux runs through GStreamer (which on this machine has no H.264/HEVC decoder, see ADR 0002).
- WebKitGTK on Linux has a track record of GPU driver problems and of ignoring VAAPI hardware decoding.
- Heaviest in memory and CPU, which matters on this laptop.

### Sub-options inside GTK

- **libadwaita** (GNOME's design library on top of GTK): gives polished GNOME widgets and dark-mode handling,
  but also loads its own opinionated stylesheet that we would mostly override, and pushes a GNOME look we do
  not want. Not needed for the layout in the catalog.
- **Relm4** (an Elm-style framework on top of gtk4-rs): nicer state handling, but adds a macro language
  (`view!`) and another layer to learn and debug. Custom widgets still need plain GObject code underneath.
- **UI in Rust code vs `.ui` XML / Blueprint files:** builder files separate layout from logic but add a
  second format (and for Blueprint, an extra compiler). Rust code is one language and greps easily.

## Decision

**GTK 4 through gtk4-rs (0.11.x, targeting the system GTK 4.24, minimum GTK 4.20), with our own complete CSS
theme. No libadwaita, no Relm4, widgets built in Rust code.**

How we keep GTK understandable:

1. **One app-state pattern.** The project/timeline data lives in plain Rust structs that know nothing about GTK
   (the data-model ADRs 0004–0006 define them). The UI sends **commands** (an enum: `Split`, `DeleteClip`,
   `Seek`, …) to one place that changes the state, records undo, and then tells the widgets to refresh.
   Widgets never mutate the project directly. This is the Elm idea without a framework.
2. **Workers talk to the UI through channels.** Background threads (decoding, proxies, export) send messages
   over an `async-channel`; the UI receives them in a task on the GTK main loop
   (`glib::MainContext::spawn_local`). Nothing slow runs on the UI thread.
3. **GObject subclassing only where needed:** the timeline widget (in the MVP already with drag-to-move and
   trim of clips, not only selection and split), the preview widget, and maybe a clip card.
   Everything else is composition of stock widgets (`Box`, `Paned`, `ListView`, `Popover`, `Button`, `Entry`).
4. **Theme:** one `style.css` (loaded at **user** priority, after the user's own `gtk.css`, so ours wins; see
   the amendment at the end) plus a small `theme.rs` with the colours that
   custom-drawn widgets use. Both are kept in sync by hand and documented next to each other.
5. **UI rules enforced by convention and review:** context menus are a `Popover` with a flat list of buttons
   (no `PopoverMenu` submenus); the command palette is an in-window overlay (a `gtk::Overlay` layer with a search
   entry and a list), not a separate window; export settings and other "dialogs" are panels in the right-hand
   context panel. **The app never opens a system file chooser or any other extra window.**

### In-app file browser and import (owner decision, 2026-12-01)

- **Where:** the left media panel has two parts: the project's media (what is already imported) and a browser
  with fixed **places**: Home, Videos, Pictures, Downloads. The places come from the XDG user folders, looked up
  **only in `cts-app`** with `glib::user_special_dir` (falling back to `~/Videos` etc. if they are not set up)
  and passed to `cts-core` and `cts-engine` as plain `PathBuf`s. Core and engine do not depend on glib.
- **How it is built:** a `gtk::DirectoryList` (async listing of one folder, `monitored` so new files appear)
  → `gtk::FilterListModel` (only folders and media by content type: video, image, GIF/WebP, audio)
  → `gtk::SortListModel` (folders first, then newest first) → a view. Navigation is one folder at a time with a
  breadcrumb row ("Home › Videos › Trip") and a back button; no tree, no nested menus.
- **MVP view: a `gtk::ListView`** with one row per file: a **file-type icon** (video, image, GIF/WebP, audio,
  folder), the name, and size/date. No thumbnails in the MVP.
- **Phase 2 view: a `gtk::GridView` of cards with thumbnails.** Thumbnails are made lazily, only for visible
  cards, by the background pictures thread (ADR 0003, amended 2026-12-29) using the same decoder as everything else, and kept in an
  app-level cache (`$XDG_CACHE_HOME/cutthisshitout/`, path resolved in `cts-app` and passed down as a
  `PathBuf`), because these files are outside any project folder. If GIO already reports a desktop thumbnail for
  a file (`thumbnail::path`), that is used first. The list model chain stays the same; only the view changes.
- **Drag sources:** rows/cards in the browser and in the project's media are `gtk::DragSource`s offering a
  `gdk::FileList` (browser) or our media ID (project media).
- **Drop targets:** the timeline and the project-media area are `gtk::DropTarget`s accepting both those and a
  `gdk::FileList` from an **external file manager**, so all three paths share one code path:
  "file(s) dropped at track X, time T".
- **Import of a file from outside the project** shows an **inline bar** at the top of the media panel (a
  `gtk::Revealer` with a short message and buttons, built by us because `GtkInfoBar` is deprecated since GTK
  4.10): "Copy into project / Link (no extra space)", with "remember for this project" (stored in
  `cache/session.json`, see ADR 0003). There is no Cancel button: the import has already happened and the bar
  only decides how the file gets into `media/` (an unwanted import is removed with Undo). A hard link only works
  on the same filesystem; otherwise the Link button is greyed out with the reason "on another drive". Storage
  rules are ADR 0004's.
- **Opening projects** works the same way: the browser recognises a project folder by its project file and
  opens it on double-click, and a start view lists projects in the default projects folder (ADR 0004).

## Consequences

Good:
- File drop from the file manager, popovers, shortcuts, text input and accessibility work on Hyprland from
  day one.
- The in-app browser needs no extra libraries: GTK's list models already do async listing, filtering, sorting
  and recycling of widgets.
- A direct route to the efficient video display described in ADR 0003 (memory textures now, dmabuf and
  graphics offload later), with no OpenGL code of our own.
- One text engine (Pango) for the UI and, later, for rendered titles and meme text.
- No new system packages are needed for the UI: GTK 4.24 is installed.

Bad, and what we do about it:
- **GObject is the steepest part for the owner.** Mitigation: keep custom widgets few, put a commented
  template widget in the repo early, and explain the pattern in the update note the first time it appears.
- **We own a full stylesheet.** Mitigation: style only the widgets we use, keep a screenshot checklist of the
  main views, and ignore the user's GTK theme by loading our CSS at a priority above it.
- **Timeline colours are not in CSS.** Accepted; `theme.rs` documents each colour next to its CSS twin.
- **We build and maintain our own file browser** (places, breadcrumb, filtering, thumbnails) instead of getting
  one free from the system. It is moderate UI work, mostly stock widgets; it is a good early `ui-builder` task.
- **No access to places the system chooser would offer** (other drives, network shares, bookmarks) unless we add
  them. For now: the four places plus the project; external drag and drop covers anything else.
- **If we ever want Windows/macOS**, GTK works there but is not great. The catalog says Linux only, so accepted.

Requirements this puts on the data model (ADRs 0004–0006):
- The project and timeline types must be **plain Rust data with no GTK or GObject types inside**, so they can be
  tested without a display and sent to worker threads.
- All changes go through **one command/edit entry point**, which is also where undo records are made.
- The timeline must answer UI queries cheaply: clips on a track in a time range, the clip at a point, the
  gaps on a track (for "Delete gap" / "Close all gaps on track").

Revisit if: winit 0.31 ships and Slint adopts it **and** GObject turns out to be a real blocker for the owner
after the MVP. Switching then would mean rewriting the UI layer only, because the data model and media engine
do not depend on GTK.

## Resolved (2026-12-01)

1. **File picker:** no system file chooser. An in-app browser in the media panel (places: Home, Videos,
   Pictures, Downloads, plus the project's media); drag from it to the timeline. See "In-app file browser and
   import" above.
2. **Drag and drop from the external file manager:** wanted. It stays one of the reasons for GTK.
3. **Import copy vs hard link:** asked in an inline bar in the media panel, not a dialog.
4. **Exports** always go to `~/Videos` (XDG Videos folder; see ADR 0002), so the export panel needs no folder picker.
5. **One timeline per project** for now, so the UI has one timeline panel and no timeline tabs.

## Amendments (2026-12-02, task A1)

1. **CSS priority is USER, not APPLICATION.** GTK loads the user's own `~/.config/gtk-4.0/gtk.css` at
   `STYLE_PROVIDER_PRIORITY_USER` (800). At APPLICATION priority (600) it overrode our accent colour. Our
   provider is added at the same USER priority after GTK has added theirs, and at equal priority the later
   provider wins, so our theme beats both the user's GTK theme and their `gtk.css`. The goal of the decision
   ("ignore the user's GTK theme") is unchanged.
2. **Dark variant** is requested with `GtkSettings:gtk-interface-color-scheme`, which replaces the deprecated
   `gtk-application-prefer-dark-theme` (it printed a warning).
