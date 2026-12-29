# MVP acceptance checklist

Things only you can judge: real mouse, sound and screen. Start with `cargo run --release -p cts-app`.
Have ready: a portrait phone video, a long video, a GIF, and Bluetooth headphones if you use them.

## New and open project
- [ ] "New project" (or Ctrl+N) opens an empty editor in the same window, in `~/Videos/CutThisShitOut/`.
- [ ] Ctrl+W goes back to the start view; the project is listed under "Recent" and opens again.
- [ ] After reopening, clips, playhead and zoom are where you left them.
- [ ] Opening the same project in a second window is refused with a clear message.

## Import and copy or link
- [ ] The file browser shows Home, Videos, Pictures, Downloads and Project media, and stays smooth in a big folder.
- [ ] Double-click, or Enter, imports a file.
- [ ] Dragging from the browser or the media list onto the timeline puts the clip where you drop it.
- [ ] Dropping a file from your file manager works, on the media list and on the timeline.
- [ ] The "Copy into project / Link" bar appears, is easy to understand and does not block editing.
- [ ] "Copy" of a big file shows progress and you can keep working; "Link" is instant and uses no extra space.
- [ ] For a file on another drive, Link is greyed out and says why.
- [ ] "Remember for this project" stops the question; the right panel can reset it.

## Play, pause, scrub, step
- [ ] Space plays and pauses; Left and Right step one frame; Home and End jump to the start and end.
- [ ] Playback of your phone clip and of the long video is smooth.
- [ ] Sound and picture stay in sync on speakers, also after several minutes and after seeking.
- [ ] Sound and picture stay in sync enough on Bluetooth headphones.
- [ ] Pause, play and seek make no clicks or bursts of old sound.
- [ ] Dragging on the time ruler follows the mouse without lagging, and is silent.
- [ ] The portrait video is upright and the colours look right.
- [ ] The view follows the playhead during playback, but not while you scroll or drag.

## Split, delete and gaps
- [ ] Clicking a clip selects it; Shift or Ctrl click selects more.
- [ ] S splits at the playhead; Delete removes the selection and leaves a gap.
- [ ] Right-click on a clip and on a gap shows the right menu; the Menu key or Shift+F10 does too.
- [ ] "Delete gap" and "Close all gaps on track" do what you expect.

## Move, trim and snapping
- [ ] Dragging a clip feels right; a plain click never moves it by accident.
- [ ] The ghost shows where the clip lands and what it overwrites, and the result matches.
- [ ] Trim edges are easy to grab, the preview shows the edge frame, and they stop at the source end and the neighbour.
- [ ] Snapping to clip edges and the playhead feels helpful; N or the toolbar button turns it off.
- [ ] Escape during a drag cancels it and changes nothing.
- [ ] Dragging to the side edge of the timeline scrolls it at a comfortable speed.
- [ ] Ctrl+wheel zooms around the mouse pointer; scrolling and Page Up / Page Down move the view.

## Detach and mute
- [ ] Ctrl+Shift+D or the button detaches the sound; it can then be moved, trimmed and deleted alone.
- [ ] M or the right panel mutes, and you hear that it is muted.

## Undo, redo and shortcuts
- [ ] Ctrl+Z and Ctrl+Shift+Z undo and redo; one drag is one step; the tooltips name the step.
- [ ] While typing in a text field (for example "Fit under"), S, M, N, Space, Delete and arrows only edit the text.

## Saving and outside edits
- [ ] There is nothing to save: kill the app a few seconds after an edit, reopen, and the edit is there.
- [ ] Change `project.ctso.json` in a text editor: a bar above the timeline offers Reload or Keep mine.
- [ ] Reload shows the outside change and Ctrl+Z takes it back.
- [ ] Keep mine keeps your version, and the other one is in the project's `backups/` folder.

## Export
- [ ] Ctrl+E opens the export panel; MP4 original, MP4 1080p and Meme GIF appear in `~/Videos`.
- [ ] You can keep editing during an export, queue a second one and cancel one.
- [ ] The MP4 plays in your normal player with sound in sync, and the right way up.
- [ ] The GIF plays in your normal viewer or chat app and looks good enough.
- [ ] A GIF placed on the timeline moves in the exported file.
- [ ] "Open folder" opens the file manager at the export.
- [ ] Closing the window during an export asks first; "Keep working" and "Quit and cancel it" both behave.

## Fit under X MB
- [ ] A file made with a limit is under it, is accepted by the service you made it for, and still looks usable.
- [ ] A limit that is far too small gives a clear message and leaves no file.

## Sequence settings
- [ ] With nothing selected, the right panel shows size and frame rate taken from the first video.
- [ ] Changing them updates the preview, and Ctrl+Z takes it back.

## Look and feel
- [ ] The window is readable and usable on your screen, also tiled narrow (about 1280 x 720).
- [ ] Without the `ffmpeg` program a bar says how to install it, and editing still works.
