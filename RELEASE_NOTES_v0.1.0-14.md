# Bartleby v0.1.0-14 — Release Notes

This release covers all changes since **v0.1.0-13**: projects with a journal
of every copy, end-of-job emails, sending media to DaVinci Resolve, and a
reworked main window.

These are large new features in beta: try them before relying on them on set.

---

## Projects and journal

- One **project per film** (button in the title bar): it keeps its own report
  header and look, hash and report choices, variables, folder presets,
  shooting day…
- Every copy is written to the project's **journal**: day, camera, card,
  destinations, files, size, footage, errors.
- **Shooting day**: when a project opens, Bartleby offers the next day only if
  the current one has copies from an earlier date.
- **Excel export**: copies grouped by day with subtotals, a flat list with
  filters, or one row per day. Sheets and columns are yours to choose.
- Projects are optional: without one, Bartleby works as before.

## Email at the end of a job

- Paper planes choose what sends an email: one on each job, or one next to
  **Copy** for a single email when the whole queue is done.
- A plain-text summary with the checksum file and the PDF / CSV / HTML
  reports attached, within a size limit.
- Settings → **Email**: recipients, SMTP server, test email. The password is
  stored in the system keyring, never in the settings file.
- Offline, emails wait in an outbox and are sent later.

## DaVinci Resolve

- Each job can send its media to **DaVinci Resolve Studio**: a bin per day and
  card, optionally a new or existing timeline.
- Fill in the window before the copy: the send runs by itself when the job
  ends without error.
- Only the card's camera files are imported (no thumbnails, no camera
  proxies). The window lists what is taken and what is left out.
- **Proxies for editing**: QuickTime ProRes, or MXF DNxHR + ALE for Avid. The
  render job is queued, never started: check the timeline, then render in
  Resolve.
- Needs Resolve Studio running on the same computer, with Preferences →
  System → General → **External scripting using: Local**. The proxy folder
  must be in Resolve's Media Storage locations.

## Interface

- Main window in layers: background, central frame, job cards.
- Drop-down lists follow the window style and colour theme.
- Explorer menu: "set as source / destination" come first.

## Fixes

- The end-of-job summary is written once in the log.
