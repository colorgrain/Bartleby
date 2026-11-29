# Bartleby v0.1.0-12 — Release Notes

This release covers all changes since **v0.1.0-11**. It is about **reports**
(column groups, columns per job, portrait layout, dark theme), a **file
explorer** closer to the system one, and a **larger interface**.

---

## ⚠ Changes in behaviour to know before updating

- **Settings are applied only on Save.** Every tab of the settings window
  shares one Save / Cancel footer; Cancel drops every change, including the
  appearance previewed live. A click outside the settings or a job popup no
  longer closes it.
- **One running instance.** Opening Bartleby again brings the running window
  to the front: two instances used to overwrite each other's settings.
- **The checksum column setting is honoured.** It had no effect before.

---

## Reports

- **Picture / Sound column groups.** One column table shared by CSV, PDF and
  HTML. The sound of video files is now read (codec, bit depth, sample rate,
  channels): Sample Rate used to be empty for every clip.
- **Columns per job.** Settings → Report tweaks holds the defaults; a job's
  Report settings popup can override them.
- **Portrait layout** (PDF and HTML): one column per group (File / Picture /
  Sound), a line per value, the checksum as the last line of File.
- **Dark theme** for PDF and HTML reports, for reading on screen.
- Report tweaks shows a Light / Dark switch and the Landscape / Portrait
  choices with miniature previews.
- PDF: columns sized from their content, long values on two lines instead of
  cut; columns empty in the whole report are left out; every checksum laid
  out the same way on every row; long paths in the header no longer overflow.

## Explorer

Right-click menu and keys on the selected entry: Open (Enter), Show in file
manager, set as source / destination, New folder, Rename (F2, inline, never
overwrites), Copy path (Ctrl+C), Refresh (F5), Move to Trash (Del, with
confirmation). Rename and trash refuse volumes and wait until no copy or
verification is running.

## Interface

- Larger title bar, icons, buttons, switches, tree rows, menus and text.
- **Appearance → Interface size** (90 % to 135 %) zooms both windows.
- Report tweaks and Variables: Ctrl+Z / Ctrl+Shift+Z undo and redo.
- Job popups scroll between a fixed header and fixed buttons.
