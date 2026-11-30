# Bartleby v0.1.0-13 — Release Notes

This release covers all changes since **v0.1.0-12**: Bartleby now tells you
when a new version is published, and the window title is centred.

---

## Update notification

- At startup, Bartleby asks GitHub whether a newer version is published. If
  so, a banner under the title bar shows it, with **Download** (opens the
  release page), **Skip this version** and **Later**.
- Nothing is downloaded or installed: the banner only points to the release.
- Offline (on set, for instance), nothing is shown; the check never delays
  startup. A banner found during a copy waits for the end of the copy.
- Settings → About: **Check for updates at startup** (on by default) and
  **Check now**.
- Versions with a dash (`0.1.0-13`, later `1.0.1-1`…) are pre-releases.
  Once Bartleby reaches 1.0.0, a stable version is told about stable
  releases only; a pre-release is also told about newer pre-releases.

## Appearance

- The window title (main window and Verifier) is centred on the whole
  window, not on the space between the buttons. The Windows style keeps its
  title on the left.
