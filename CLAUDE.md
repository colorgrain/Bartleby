# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What is Bartleby

Bartleby is a multiplatform desktop application (Tauri v2) for film/media production data management, targeted at DITs (Digital Imaging Technicians):

- Multi-destination file copy with integrity verification (MD5, SHA-1, XXH64, XXH3, XXH128, C4, or size-only).
- Checksum sidecar files, ASC MHL v2.0 hash lists, and optional metadata reports (CSV, PDF, HTML with thumbnails).
- A separate **Verifier** window that re-checks existing checksum files / MHL against the media.

## Commands

```bash
# Download sidecar binaries (bundled ffmpeg + mediainfo) — required before first build
bash scripts/download_sidecars.sh
# Windows: .\scripts\download_sidecars.ps1

# Install JS dependencies (provides the `tauri` CLI)
npm install

# Development with hot-reload
npm run dev

# Build distributable installer
npm run build

# Compile Rust backend only (faster iteration)
cd src-tauri && cargo build

# Run Rust tests
cd src-tauri && cargo test

# Check Rust code without linking
cd src-tauri && cargo check
```

**`target-cpu=native`**: `src-tauri/.cargo/cargo_config.toml` documents this flag, but it is currently **inactive** — Cargo only reads `.cargo/config.toml`, and the `rustflags` line is commented out anyway. To enable it for local benchmarking, rename the file to `config.toml` and uncomment `[build]` / `rustflags`. Never ship binaries built with it; distribution builds use `RUSTFLAGS=""` (see `packaging/arch/PKGBUILD`).

## Architecture

Bartleby is a Tauri v2 application. No framework (React/Vue/Svelte) — the frontend is plain HTML/CSS/JS.

### Layer separation

```
src/                    ← Frontend (HTML/CSS/JS) — pure UI, no business logic
  index.html            ← Main window layout + inlined SVG icon sprites
  main.js               ← Main window UI logic: event wiring, IPC calls, state
  appearance.js         ← Shared by both windows: drawn title bar/buttons/resize edges + colour themes
  verifier.html/.js     ← Verifier window (checksum / MHL verification)
  style.css             ← Base layout styles
  themes/               ← Palette per window style: adwaita.css, breeze.css, macos.css, windows.css

src-tauri/src/          ← Rust backend
  main.rs               ← Tauri commands, AppState, thread orchestration, window setup
  copy_engine.rs        ← File transfer engine (3-phase: copy → verify → reports)
  verify_engine.rs      ← Parses .md5/.sha1/.xxh*/.c4/.mhl files and re-hashes media
  mhl_report.rs         ← ASC MHL v2.0 writer: generations + ascmhl_chain.xml in {root}/ascmhl/
  metadata.rs           ← mediainfo CLI wrapper + CSV generation
  report_columns.rs     ← Single table of the report columns (File / Picture / Sound), used by CSV, PDF and HTML
  camera_meta.rs        ← Vendor camera metadata mediainfo misses: MXF gamut/log labels, Sony XML sidecar, R3D header
  pdf_report.rs         ← printpdf PDF visual report generator
  pdf_fonts.rs          ← PDF fonts: embedded Noto Sans (fonts/, OFL) + system TrueType fallbacks, '?' last
  html_report.rs        ← Self-contained HTML report (inlined CSS + base64 thumbnails)
  sidecar.rs            ← Resolves bundled bartleby-ffmpeg / bartleby-mediainfo, PATH fallback
  settings.rs           ← Settings struct: JSON persistence via serde
  project.rs            ← Projects (one per film): project-scoped settings, journal.jsonl, Excel export
  email.rs              ← End-of-job email: SMTP (lettre), password in the system keyring, outbox
  resolve.rs            ← DaVinci Resolve: runs resolve_bridge.py (embedded) with Resolve's Python
  resolve_bridge.py     ← Resolve scripting: projects, bins, import, timelines, proxy render jobs (queued)
  camera_files.rs       ← Camera files of a card: what a send imports, what it leaves out and why
  update_check.rs       ← Asks GitHub for a newer release (banner only, no download)

src-tauri/binaries/     ← Sidecar binaries (git-ignored, see download_sidecars.sh)
src-tauri/capabilities/ ← default.json (main window), verifier.json (verifier window)
packaging/arch/PKGBUILD ← Arch package, built in CI from the .deb bundle
.github/workflows/release.yml ← Tagged release: Linux/Windows/macOS matrix + Arch package
```

### IPC bridge (JS ↔ Rust)

JS calls Rust via `invoke()`, Rust pushes to JS via `listen()` events:

| Direction | Mechanism | Used for |
|-----------|-----------|----------|
| JS → Rust | `invoke("command", args)` | Start/pause/cancel copy or verification, settings, prompt replies |
| Rust → JS | `win.emit("event", payload)` | Progress updates, log lines, copy-done, prompts |

All Tauri commands are in `main.rs`. Any new command must be added to the `generate_handler![]` list. A new window also needs its own capability file in `src-tauri/capabilities/`.

### Copy engine — 3-phase pipeline (`copy_engine.rs`)

1. **Phase 1 — Copy**: for each file sequentially, copies to all destinations in parallel (rayon) using `copy_file_range` (zero-copy kernel path). Flushes with `syncfs()` once per filesystem after all files (Linux) or `sync_all()` (other platforms).
2. **Phase 2 — Verify** (when `hash_algo != "none"`): re-reads source and all destinations with `O_DIRECT` (Linux) / `F_NOCACHE` (macOS) / `FILE_FLAG_NO_BUFFERING` (Windows) to bypass the page cache. On FUSE filesystems (ntfs-3g, exfat-fuse, sshfs) O_DIRECT fails, so `posix_fadvise(DONTNEED)` + buffered read is used instead.
3. **Phase 3 — Reports**: checksum sidecar file, MHL, `.csv`, `.pdf`, `.html` as configured.

Hash algorithms (`HashAlgo` enum, one per job): `none`, `size`, `md5` (OpenSSL EVP / CommonCrypto / Windows CNG), `sha1`, `xxh64`, `xxh3` (64-bit), `xxh128`, `c4` (SHA-512 + base58).

The copy engine runs on a dedicated OS thread (`std::thread::spawn`), never on Tokio's pool. A second forwarding thread translates `mpsc::Sender<Msg>` messages into Tauri events. The verification engine follows the same pattern.

### Threading model

```
Tokio worker  → start_copy command handler (returns immediately)
  thread::spawn → copy_engine::run()    [I/O, blocks for full duration]
                      │  mpsc Sender<Msg>
  thread::spawn → forwarding loop  →  win.emit(…) to JavaScript
```

### Interactive prompts during copy

When the copy engine encounters a non-empty destination or file conflicts, it sends `Msg::NonEmptyDest` or `Msg::Conflicts` and blocks on `reply_rx.recv()`. The forwarding thread emits `"copy-prompt"` to JS, which shows a modal. The user's response calls `invoke("prompt_reply")`, which sends on `AppState.reply_tx` to unblock the engine.

### Verifier window

Created hidden at startup (label `verifier`, `verifier.html`) and shown on demand by `open_verifier_window`; closing hides it rather than destroying it. Commands: `parse_verification_file`, `start_verification`, `pause/resume/cancel_verification`, `save_verify_html`, `generate_post_verify_mhl` (writes a next-generation MHL with `<process>in-place</process>` and `verified`/`failed` actions).

### ASC MHL history (`mhl_report.rs`)

The MHL root is the copied card folder (`{dst}/{card}` with "copy as subfolder", otherwise `{dst}`). Its `ascmhl/` holds `NNNN_{rootname}_{date}_{time}Z.mhl` generations (strictly increasing per folder) and `ascmhl_chain.xml` (C4 of every generation). A card's own `ascmhl/` is copied in Phase 1 and continued: files already recorded get `verified` (or `failed`), new ones `original`. History is append-only — generations are never deleted. `ascmhl/` files are never listed in an MHL or a checksum file (`is_history_path`).

Output is validated with the reference tool (`pip install ascmhl`): `ascmhl-debug xsd-schema-check` (XSDs from github.com/ascmitc/mhl/xsd) and `ascmhl create` on a copy. The ignored test `copy_engine::tests::mhl_fixture` produces a copy to check: `BARTLEBY_MHL_SRC=… BARTLEBY_MHL_DST=… [BARTLEBY_MHL_ALGO=md5] cargo test mhl_fixture -- --ignored`.

### Sidecars (`sidecar.rs`)

ffmpeg (video thumbnails, audio waveforms) and mediainfo (metadata) are bundled as Tauri `externalBin` (`bartleby-ffmpeg`, `bartleby-mediainfo`). `sidecar.rs` looks next to the executable first, then falls back to `ffmpeg` / `mediainfo` on PATH (on macOS, Homebrew dirs are added to PATH). The binaries are downloaded from the `sidecars-ffmpeg-9.0.2-mediainfo-26.10` GitHub release: FFmpeg 9.0.2 (martin-riedl.de builds for Linux/macOS, gyan.dev full build for Windows) and MediaInfo CLI 26.10 (MediaArea; Linux = the `Lambda` build, glibc ≥ 2.25). The Linux ffmpeg needs glibc ≥ 2.35, i.e. the same Ubuntu 22.04 baseline as the CI build. Thumbnail extraction goes through `sidecar::extract_video_thumbnail`, which retries with BT.709 colour tags (FFmpeg 9 rejects the invalid tags of ARRI MXF) and without the 1 s seek (clips shorter than 1 s).

### Explorer (side panel)

Lazy tree of volumes (`list_volumes`, `list_dir`). A click selects an entry (and expands a folder); the context menu and keys act on it: Open (`open_path`, Enter), Show in file manager (`reveal_path`: FileManager1 D-Bus on Linux, `open -R`, `explorer /select`), set as source / destination, New folder, Rename (`rename_path`, F2, inline, never overwrites), Copy path (Ctrl+C), Refresh (F5), Move to Trash (`trash_paths`, Del, `trash` crate, with confirmation). Rename and trash refuse volumes and run only when no copy or verification is running (`ensure_idle`).

### Update check (`update_check.rs`)

Notification only, nothing is downloaded. At startup (3 s after load, if `settings.check_updates`) and on Settings → About → "Check now", `check_for_update` reads `api.github.com/repos/colorgrain/Bartleby/releases` (ureq, 6 s timeout, on a blocking thread; unauthenticated, so drafts are never listed and a draft is announced only once published). Versions follow semver: **a dash means pre-release** (`0.1.0-N` betas, then `1.0.1-1`, `1.0.1-2`… candidates before `1.0.1`), compared with the `semver` crate. Only tags `vX.Y.Z` and `vX.Y.Z-N` (numeric) count — `v0.1.0-beta.1`, `rc.N` and non-version tags are skipped. A stable version is offered stable releases only; a pre-release is offered pre-releases and stable ones. A newer release shows `#update-banner` (Download → release page via `open_path`, Skip this version → `settings.update_skipped`, Later), held back while a copy runs. Offline errors are silent at startup and only logged. Live test: `cargo test update_check_live -- --ignored`.

### Settings (`settings.rs`)

`Settings` struct is `Serialize + Deserialize + Clone`. Persisted at:
- Linux: `~/.config/bartleby/settings.json`
- macOS: `~/Library/Application Support/bartleby/settings.json`
- Windows: `%APPDATA%\bartleby\settings.json`

The log file `bartleby.log` lives next to it.

`#[serde(default)]` on the struct ensures forward compatibility: fields absent from older settings files are filled from `Default` without error.

The settings window closes only with Save or Cancel (one footer for every tab; a click on the backdrop does nothing, same for the job popups). Its tabs are drafts: nothing is written before Save, Cancel restores the appearance previewed live. Ctrl+Z / Ctrl+Shift+Z work in Report tweaks and Variables (`makeHistory` in `main.js`, snapshots of the whole tab). Release builds are single-instance (`tauri-plugin-single-instance`, first plugin registered), because each instance rewrites the whole `settings.json`; debug builds are not.

### Projects (`project.rs`)

A project is a film, stored in `{config dir}/projects/{id}/`: `project.json` (name, dates, `fields` = its value of every project-scoped setting) and `journal.jsonl` (one `JobRecord` per job, append-only, flushed per line; a torn last line is skipped and the next record starts on a new line). Project-scoped keys: `is_project_key` — report header, report look and defaults, `col_*`, hash / report toggles, `%day`, variables, presets, name templates, folder lists. Appearance, update check, `last_project` and `project_prompt` stay global.

While a project is open (`AppState.project`), `AppState.settings` holds the project's values; `save_settings` writes them to `project.json` and writes `settings.json` with the global values (`OpenProject.global_fields`). `close_project` restores the global values. Commands: `list_projects`, `create_project`, `open_project`, `close_project`, `get_project_state`, `export_project_journal` (all refuse during a copy / verification, `ensure_idle`).

Journal: `start_copy` starts a `JobRecord` (day = `%day`, job name, `%camera`, destinations…) and passes `collect_meta` so the engine reads metadata even without reports; the engine sends `Msg::Stats(JobStats)` (files, bytes, clips, footage, cameras, errors) just before `Done`, and the forwarding thread appends the record (`write_journal`) then emits `journal-updated`. A job cancelled before the end of the copy is not written. The shooting day is a project state, not the calendar date: at opening, `suggested_day` offers the next day only when the current one has copies from an earlier date (night shoots keep their day). Excel (`rust_xlsxwriter`): the workbook is the project-scoped list `excel_sheets` (Excel sheets window; `[]` = one "Journal" sheet). Each `ExcelSheet` (settings.rs) has a name, a kind and column ids in order (`[]` = the kind's defaults): `journal` (copies grouped by day — title row, collapsible outline group, subtotal — and the film's total), `copies` (flat list with filters), `days` (one row per day + total). Columns come from `COPY_COLS` / `DAY_COLS`, sent to JS by `excel_sheet_kinds`; a new column = one `col(…)` entry + one arm in `copy_cell` / `copy_total` or `day_cell` / `day_total`. Sample workbook: `BARTLEBY_XLSX_OUT=/tmp/x.xlsx cargo test excel_sample -- --ignored`. Real-media check: `BARTLEBY_JOURNAL_SRC=… BARTLEBY_JOURNAL_DST=… cargo test journal_fixture -- --ignored --nocapture`.

UI: `#project-btn` in the title bar (name · day), `#project-overlay` (list view / current project view), `#day-overlay` (shooting day question); at launch the list is shown when `project_prompt`, else `last_project` is reopened.

### Email (`email.rs`)

Which jobs send an email is chosen with paper planes, not stored: one at the end of each job's options row, after the report settings (`.job-email-btn`, `card.dataset.email`: an email when that job ends) and `#queue-email-btn` right of Copy (`queueEmail`: a single email when the whole queue is done; job planes are greyed and keep their state). Nothing checked = no email; a plane needs `email_to` and `smtp_host` (else it offers Settings → Email). JS sends `email` = `send` | `batch` | `""` to `start_copy` (`jobEmailMode`). At the end of a job (not a cancelled one) the forwarding thread takes the finished `JobRecord` and `JobStats.reports` (checksum file and reports of the first destination, returned by `generate_reports`): `send` → `send_email` at once; `batch` → `AppState.email_batch`, before `copy-done`; `launchCopy` calls `email_batch("clear")` before the run and `email_batch("send")` after it (one email: totals, then each job; a single job gets the one-job format). `email::send_jobs` runs on its own thread: plain-text summary + attachments chosen by `email_attach_*` (checksum, PDF, CSV, HTML — HTML off by default, its base64 thumbnails are heavy), in that order, within `email_max_mb` (base64 size); files over the limit are listed with their path. The `email_*` keys are project-scoped; the server (`smtp_host`, `smtp_port`, `smtp_security` = `starttls` | `tls` | `none`, `smtp_user`, `email_from`) is global. The password is in the system keyring (`keyring` 3: Secret Service through zbus, Keychain, Credential Manager; service `bartleby-smtp`, account `user@host`), written on Settings → Save; `send_test_email` uses the typed one unsaved. Network / server failures write the message to `{config dir}/outbox/` (`.eml` + envelope `.json`); `flush_outbox` sends them after the next email, at startup (JS, 6 s after load) and from Settings → Email. Email log lines use the `email-log` event (they arrive after the job's listeners are gone). Commands: `set_smtp_password`, `has_smtp_password`, `send_test_email`, `email_outbox`. Live checks: `XDG_CONFIG_HOME=/tmp/cfg BARTLEBY_SMTP_PORT=2525 cargo test email_live -- --ignored` against a local SMTP sink, `cargo test keyring_live -- --ignored`.

### DaVinci Resolve (`resolve.rs`, `resolve_bridge.py`)

Each job has a Resolve button (`.job-resolve-btn`, after the paper plane) opening `#resolve-overlay`: one folder the job copied (`card.dataset.copied`, recorded by `launchCopy`; else worked out from destinations + template; missing folders disabled via `paths_exist`) goes into a bin (template `%day/%job`, `/` = sub-bins, created if missing) of a Resolve project, optionally a new / existing timeline, optionally proxies. Choices are project-scoped `resolve_*` settings. The window can be filled in **before the copy**: until the job is done (`dataset.status`), its button plans the send (`card.dataset.send` = `{media: destination index, tl_name, settings}`, the job's button lit) and `launchCopy` runs it when the job ends cleanly (`queuePlannedSend`, with `card.dataset.copied`); once done, it sends at once. Sends run one at a time (`sendChain`), results in the log. JS calls one command, `resolve_call(cmd, args)`; `resolve.rs` writes the embedded `resolve_bridge.py` to the config dir and runs it with `ResolvePython` (Resolve ≥ 21.1: `/opt/resolve/bin/ResolvePython`, macOS `…/Contents/Applications/ResolvePython`, Windows `…\ResolvePython\ResolvePython.exe`), else a system Python 3 with `RESOLVE_SCRIPT_API` / `RESOLVE_SCRIPT_LIB` / `PYTHONPATH`. One process per request (JSON on stdin, last JSON line of stdout), with a timeout; errors carry a `code` (`not_installed`, `not_running`, `blocked`, `not_found`, `timeout`…). Bridge commands: `status`, `projects` (walks project folders: `Folder/Sub/Name`), `project_info` (opens the project — saving the current one — and returns bins, timelines, settings, render formats/codecs, burn-in presets), `send`. Needs Resolve **Studio**, running, with Preferences → System → General → External scripting using: Local; a modal dialog in Resolve (e.g. "Missing Packages Detected" at launch) blocks every call until dismissed.

Proxies are for editing (offline / online): Resolve has no API to generate its own proxy media, so `send` prepares render jobs. **Bartleby never starts a render**: the jobs are only queued, the DIT checks the timelines and starts the render in the software — Bartleby is free sooner. Targets: `edit` (QuickTime ProRes Proxy, for Premiere / Final Cut / Resolve) or `avid` (MXF OP-Atom DNxHR LB + an ALE per folder via `Timeline.Export(…, EXPORT_ALE)`), picked from Resolve's own format / codec lists (`RV_TARGETS`, by label), or any other. Only the card's camera files are **imported**: `resolve::call` adds `files` to `send` (`camera_files::import_items`: video files, a RED `_001/_002.R3D` clip once, one entry per image sequence — dpx/exr/ari/dng, tif only when numbered; hidden files, `ascmhl/`, the proxy folder and camera proxy / thumbnail folders skipped; then only the extension with the most bytes; sequences as `{FilePath: %0Nd pattern, StartIndex, EndIndex}`) and the bridge imports them with `MediaPool.ImportMedia` instead of the whole folder. The window shows what will be imported and what is left out, with why (`media_preview` command → `#send-preview`; before the copy it reads the job's source). On the timeline, the same (`camera_files`: the video kind — extension + codec — with the most bytes; no stills, no `SUB` / `Proxy` / `Thmbnl` folders), on one timeline per job (the chosen new / existing one; a new one when proxies are on and none is chosen). A new Resolve timeline keeps **“Use project settings”** (`useCustomSettings` untouched) unless the job chose **custom settings** (`#rv-tl-mode`): then Format and Color tabs (`rvTlFields`, built in JS from the project's values, `project_info.timeline_settings`) and `send` gets `timeline_settings`, applied by `apply_timeline_settings` (`useCustomSettings` 1, then `FORMAT_KEYS` + `COLOR_KEYS` in dependency order; refused keys come back as warnings). Resolve cannot list valid values: `timeline_options` tries `CANDIDATES` / `SPACES` / `GAMUTS` / `GAMMAS`… on a scratch timeline deleted at once (`checked: false` when it cannot create one). `resolve_tl_*` live in the job's plan only, never kept as defaults. Proxy size = the timeline's framing scaled down. One render job as **Individual clips** (render mode 0, no `CustomName`; the whole timeline when Bartleby made it, else `MarkIn` / `MarkOut` over the clips it added): files keep the source name and source timecode, all in the one chosen folder (root + subfolders template, the card's tree is not mirrored); one ALE for the card. A clip without a reel name gets its file name as `Reel Name` first (conform: "Assist using reel names"). Destination: a chosen root (e.g. the editing drive) + subfolders template (`%day/%job`, `%date`…); empty = `Proxy` inside the media folder. Optional data burn-in (`resolve.GetBurnInPresetList()`, render setting `DataBurnIn`). Resolve **refuses a render job silently** (`AddRenderJob` → `""`) when its output folder is outside its Media Storage locations (Preferences → System → Media Storage; no API to add one): `project_info` returns them as `volumes`, the form warns, `send` returns a warning instead of queuing. The proxies are not linked in the project (no render to wait for; Resolve's own Link Proxy Media does it later). Bins per day / card and their timelines stay in the Resolve project. Clips already imported from the same folder into the bin are reused, not imported twice. Tests: `python3 src/resolve_bridge_test.py` (fake Resolve; also run by `cargo test`), live: `cargo test resolve_live -- --ignored --nocapture`.

### Report columns

The `col_*` settings are the **defaults**. A job with its own set keeps it in `card.dataset.columns` and sends it as `report_columns` to `start_copy`, which applies it with `Settings::with_columns`; a job without one follows the defaults. To add a column: `FileMeta` field, `col_*` setting + default, one line in `report_columns::COLUMNS`, one entry in `REPORT_COLUMNS` (`main.js`). PDF and HTML leave out columns empty in the whole report; the CSV keeps all enabled ones. `col_md5` is the checksum column, whatever the algorithm.

`report_layout` (`landscape` | `portrait`) and `report_theme` (`light` | `dark`) apply to PDF and HTML, chosen in Report tweaks: a Light / Dark switch above the two layout cards, whose miniature previews follow the switch (`drawReportMocks` in `main.js`). In `pdf_report.rs`, `Look` holds the page size and palette (no global page constants); landscape is laid out by `Table`, portrait by `Stack` (one column per group, a line per value, the checksum as the last line of File, rows as tall as their longest cell).

### Window chrome & appearance (`src/appearance.js`)

Both windows are **undecorated and transparent** (`decorations: false`, `transparent: true` in `tauri.conf.json` and the verifier's `WebviewWindowBuilder`). The OS draws nothing: `appearance.js` turns `#titlebar` into a `data-tauri-drag-region`, adds minimise/maximise/close buttons and invisible resize edges (`startResizeDragging`), and `#app-shell` draws the rounded frame (square when maximised). macOS transparency needs `macOSPrivateApi: true` + the tauri `macos-private-api` feature. Window permissions (`allow-start-dragging`, `allow-minimize`, `allow-hide`…) are listed in both capability files.

- **Window style** (`settings.skin`): `adwaita` | `breeze` | `macos` | `windows` (default on Linux: Breeze under KDE, libadwaita otherwise). Sets `body[data-os]` (button layout, corner radius — CSS at the end of `style.css`) and loads `themes/{skin}.css` (palette). Old values (`linux`, `mint-y-aqua`, `windows11`) are migrated by `settings::migrate_skin` and `normalizeSkin()` in JS.
- **Colour theme** (`settings.theme`): `default` (follow OS) | `light` | `dark` | `custom:<name>`. Custom themes (`settings.custom_themes`) store background / foreground (panels, cards) / text / accent; `derivePalette()` computes every other CSS token and sets them inline on `<body>`. On Linux, `prefers-color-scheme` is unreliable inside WebKitGTK, so "follow OS" uses the `is_system_dark_mode` Rust command (gsettings / `GTK_THEME`).
- **Corners**: `--frame-radius` (per window style, end of `style.css`) is the window frame's radius and the model for every popup and menu (`.modal`, `.settings-modal`, `.ctx-menu`, popovers, `.tmpl-ac`). `--win-radius` is the frame itself (0 when maximised); cards and controls keep the theme's `--radius` / `--radius-sm`.
- **Control sizes**: title bar, icon buttons, tree rows, menus are sized in the "Control sizes" block at the end of `style.css` (56 px title bar, 24 px title-bar icons, 34 px icon buttons), tuned against FilmScope.
- **Interface size** (`settings.ui_scale`, 0.9–1.35): webview zoom (`setZoom`, permission `core:webview:allow-set-webview-zoom` in both capability files), applied by `appearance.js` in both windows.
- `set_window_theme` only calls `win.set_theme()` (native dialogs, WebView colour scheme) — there is no native title bar to style any more.
- The main window broadcasts `appearance-changed` after saving; the verifier re-reads settings on it and on `verifier-shown`.
- Main window close button → `window.close()` → Rust `CloseRequested` → `app-close-requested` JS guard (warns during a copy). Verifier close button → `hide()` (the window is created once at startup and reused).

## Versioning

The version must be kept in sync in `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`, `package.json` / `package-lock.json` (format `0.1.0-N`; the release workflow fails if the tag differs from Cargo.toml / tauri.conf.json) and `packaging/arch/PKGBUILD` (`pkgver=0.1.0.N`, also set by CI). Release notes go in `RELEASE_NOTES_v<version>.md`.

## Key constraints

- **Folder picker is JS-only**: calling `tauri_plugin_dialog`'s `pick_folder` from a Rust worker thread deadlocks on Linux (GTK main thread conflict). The dialog is always opened from JS via `window.__TAURI__.dialog.open()`.
- **PDF text goes through `pdf_fonts::put_text`**, never `layer.use_text` directly: it splits text into runs per font (Noto Sans, then a system TrueType fallback for CJK/Arabic…, else `?`). printpdf embeds only TrueType (`glyf`) fonts — CFF fonts like Noto Sans CJK cannot be fallbacks — and does no shaping or right-to-left layout (Arabic/Hebrew letters show unjoined, in logical order).
- **`printpdf` version is pinned at `0.7`**: the polygon/line API changed across minor versions. Upgrading requires careful review of all drawing calls in `pdf_report.rs`.
- **Missing sidecars degrade gracefully**: without mediainfo, metadata fields are empty strings; without ffmpeg, video/audio thumbnails fall back to icons. Copy and verification are unaffected.
- **Linux notifications**: `tauri_plugin_notification` can fail silently on Cinnamon. The `send_notification` command uses `notify-send` CLI directly on Linux.
- **`var` in `main.js`**: intentional — compatibility with older WebKit versions on Linux.
