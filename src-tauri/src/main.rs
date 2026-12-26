//! # Bartleby — Tauri v2 Rust backend (`main.rs`)
//!
//! This file is the **entry point** of the Rust process. It is responsible for:
//!
//! 1. **Booting the Tauri application** — calling `tauri::Builder` to initialise
//!    the WebView window, register plugins, and start the event loop.
//!
//! 2. **Defining shared application state** — a `struct AppState` that holds
//!    the live user settings and a one-shot channel for interactive prompts.
//!    This state is injected into command handlers by Tauri's dependency-injection
//!    system via `State<AppState>`.
//!
//! 3. **Exposing Tauri commands** — Rust functions that JavaScript can call via
//!    `window.__TAURI__.core.invoke("command_name", { arg1: value1, … })`.
//!    Tauri serialises the arguments from JS to Rust (via JSON + serde) and the
//!    return value from Rust back to JS automatically.
//!
//! 4. **Orchestrating background threads** — when a copy operation starts,
//!    two threads are spawned: one runs the copy engine, the other forwards its
//!    progress messages as Tauri events to the frontend.
//!
//! ## Tauri v2 vs v1 — key differences
//!
//! | Feature              | Tauri v1                        | Tauri v2 (this file)            |
//! |----------------------|---------------------------------|---------------------------------|
//! | Dialog plugin        | Built into `tauri::api::dialog` | Separate `tauri-plugin-dialog`  |
//! | Window handle type   | `tauri::Window`                 | `tauri::WebviewWindow`          |
//! | Permissions system   | `allowlist` in tauri.conf.json  | `capabilities/*.json` files     |
//! | `window.__TAURI__`   | Always exposed                  | Requires `withGlobalTauri:true` |
//! | State management     | `tauri::State<T>` (same API)    | `tauri::State<T>` (same API)    |
//! | Event emission       | `window.emit(…)`                | `window.emit(…)` (same API)     |
//!
//! ## Threading model
//!
//! Tauri command handlers run on a **Tokio async thread pool** — they must not
//! block. Long-running I/O (like copying gigabytes of video files) is offloaded
//! to dedicated OS threads with `std::thread::spawn`.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │  Tokio worker thread (start_copy command handler)                       │
//! │                                                                         │
//! │   thread::spawn ──► copy_engine::run()   [I/O heavy, blocks on disk]   │
//! │                          │                                              │
//! │                          │  mpsc::Sender<Msg>  (progress, log, done)   │
//! │                          ▼                                              │
//! │   thread::spawn ──► forwarding loop ──► win.emit("copy-progress", …)   │
//! │                                    ──► win.emit("copy-log", …)         │
//! │                                    ──► win.emit("copy-done", …)        │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! ## Communication diagram (Rust ↔ JavaScript)
//!
//! ```text
//! JavaScript (src/main.js)                Rust (this file)
//! ──────────────────────────────────      ────────────────────────────────────
//! invoke("get_settings")          ──────► fn get_settings()  → Settings (JSON)
//! invoke("save_settings", {…})    ──────► fn save_settings() → ()
//! invoke("start_copy",    {…})    ──────► fn start_copy()    → ()
//! invoke("prompt_reply",  {…})    ──────► fn prompt_reply()  → ()
//! invoke("is_system_dark_mode")   ──────► fn is_system_dark_mode() → bool
//! invoke("open_destinations",[…]) ──────► fn open_destinations()  → ()
//!
//! listen("copy-progress", handler) ◄───── win.emit("copy-progress", payload)
//! listen("copy-log",      handler) ◄───── win.emit("copy-log",      payload)
//! listen("copy-done",     handler) ◄───── win.emit("copy-done",     payload)
//! listen("copy-prompt",   handler) ◄───── win.emit("copy-prompt",   payload)
//! ```

// ── Compiler attributes ───────────────────────────────────────────────────────
//
// `#![cfg_attr(condition, attribute)]` is a conditional attribute: it applies
// `attribute` only when `condition` is true at compile time.
//
// `not(debug_assertions)` is true in release builds (i.e. `cargo build --release`)
// and false in debug builds (`cargo build`). Debug assertions are enabled by
// default only in debug mode.
//
// `windows_subsystem = "windows"` tells the Windows linker to create a GUI
// application (WinMain) rather than a console application (main). Without it,
// a black cmd.exe console window would appear behind the Tauri window on Windows.
// We only apply this in release builds so that `println!` and `eprintln!` still
// work in the terminal during development.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// ── Standard library imports ──────────────────────────────────────────────────
//
// `use` brings items into scope so we can write `Mutex` instead of
// `std::sync::Mutex` every time. This is purely cosmetic — the compiler resolves
// the full path regardless.

use std::sync::{Arc, Mutex, mpsc};
use std::sync::atomic::{AtomicBool, Ordering};
//              ─────  ───
//              │      └─ "multiple producer / single consumer" channels (std::sync::mpsc)
//              └─ Mutual exclusion lock — only one thread can hold a Mutex at a time.
//                 `Mutex<T>` wraps a value T and protects it from concurrent access.

use std::thread;
// `std::thread` provides `thread::spawn(closure)` to start a new OS thread.
// The spawned thread receives ownership of the closure's captured variables
// (because of the `move` keyword we use later).

use std::path::PathBuf;
// `PathBuf` is the owned, heap-allocated counterpart of `Path` (which is borrowed).
// It behaves like a `String` but for filesystem paths, and handles OS-specific
// separators ('/' on Unix, '\\' on Windows) transparently.

use serde::{Serialize, Deserialize};
// `serde` is Rust's de-facto serialisation framework.
// - `Serialize`   → converts a Rust struct to JSON (sent to JavaScript)
// - `Deserialize` → constructs a Rust struct from JSON (received from JavaScript)
// Both traits are derived (auto-implemented) via `#[derive(…)]` macros.

use tauri::{State, Emitter, Manager, Theme};
//           │      └─ The `Emitter` trait adds the `.emit()` method to `WebviewWindow`.
//           │         Without this `use`, the method would not be in scope.
//           └─ `State<T>` is Tauri's dependency-injection wrapper.
//              Declaring `state: State<AppState>` in a command handler causes Tauri
//              to automatically inject the managed `AppState` — no manual wiring needed.

use tauri::WebviewWindow;

// The Tauri v2 window handle. Renamed from `tauri::Window` in v1.
// It is `Clone` (backed by an `Arc` internally), so it can be sent to other
// threads safely. Used here to call `.emit()` from the forwarding thread.

// ── Module declarations ───────────────────────────────────────────────────────
//
// `mod name;` tells the Rust compiler: "there is a file called `name.rs` (or
// `name/mod.rs`) next to this file; compile it as a submodule of this crate."
// Items in a submodule are accessed as `name::Item` unless brought into scope with `use`.
//
// The four modules of Bartleby's backend:
mod copy_engine;   // Phase 1 (streaming copy) + Phase 2 (hash verify) + Phase 3 (reports)
mod camera_meta;   // Vendor camera metadata: MXF colour labels, Sony XML sidecar, R3D header
mod metadata;      // mediainfo-based technical metadata extraction + CSV writing
mod pdf_report;    // A4 landscape PDF report generation (thumbnails, table, header)
mod pdf_fonts;     // PDF fonts: embedded Noto Sans + system fallbacks, per-character runs
mod html_report;   // Self-contained HTML report generation (thumbnails, table, header)
mod mhl_report;    // ASC MHL v2.0 hash-list generator (one file per destination)
mod report_columns; // Columns of the CSV / PDF / HTML reports
mod settings;      // User preferences: JSON persistence, defaults, typed fields
mod sidecar;       // Resolves bundled sidecar binaries (mediainfo, ffmpeg) with PATH fallback
mod verify_engine; // Checksum / MHL verification + post-verify MHL generation
mod update_check;  // Asks GitHub whether a newer release is published (notification only)
mod project;       // Projects (one per film): own settings + journal of every copy, Excel export
mod email;         // Email at the end of a job: SMTP, attachments, outbox
mod camera_files;  // The card's camera files: what a send takes, and what it leaves out
mod resolve;       // DaVinci Resolve (Studio): import, timeline, proxies through its scripting API

// Bring `Settings` into scope from the `settings` module.
// We use it often enough that the full path `settings::Settings` would be noisy.
use settings::Settings;

// ── Application version ───────────────────────────────────────────────────────

/// Application version string, derived at compile time from `Cargo.toml`.
///
/// `env!("CARGO_PKG_VERSION")` is expanded by the compiler to the `version`
/// field in Cargo.toml, so this constant never needs manual updating — keep
/// Cargo.toml and tauri.conf.json in sync and VERSION follows automatically.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ── Shared application state ──────────────────────────────────────────────────

/// State that is shared across all Tauri command handler invocations.
///
/// Tauri wraps this struct in an `Arc<AppState>` internally (via `.manage(…)`)
/// and injects a reference into any command handler that declares
/// `state: State<AppState>` as a parameter.
///
/// Because multiple command handlers may run **concurrently** on different Tokio
/// worker threads, every field that can be mutated must be protected by a
/// synchronisation primitive. Here we use `Mutex<T>`:
///
/// ```text
/// Thread A: get_settings()   → locks settings, reads, unlocks
/// Thread B: save_settings()  → waits for lock, then writes + saves
/// ```
///
/// ### Why `Mutex` and not `RwLock`?
/// `RwLock` allows concurrent reads but exclusive writes. In practice:
/// - `settings` is read at most once per copy start and written on every checkbox
///   toggle — reads and writes are rare enough that the `RwLock` optimisation
///   would not provide measurable benefit.
/// - `reply_tx` is always written (replaced), never read without immediately sending.
/// Using `Mutex` keeps the code simpler.
///
/// ### Why is this struct not `pub`?
/// Rust defaults to private visibility for items not marked `pub`. `AppState` is
/// only ever constructed in `main()` and referenced via `State<AppState>` in the
/// same file. No other crate or module needs to name its type directly.
/// Clears an "engine running" flag when dropped — including when the engine
/// thread panics — so a crash never blocks every later copy / verification.
struct ClearOnDrop(Arc<AtomicBool>);
impl Drop for ClearOnDrop {
    fn drop(&mut self) { self.0.store(false, Ordering::SeqCst); }
}

struct AppState {
    /// The live user preferences, protected by a mutex.
    ///
    /// `Mutex<T>` provides interior mutability: even through a shared `&AppState`
    /// reference, we can obtain a mutable `&mut Settings` by locking the mutex.
    /// This is safe because the mutex guarantees that only one thread can hold
    /// the mutable reference at a time — the Rust borrow checker cannot enforce
    /// this at compile time across threads, so the runtime lock does it instead.
    settings: Mutex<Settings>,

    /// Pause/cancel handle for the active copy operation.
    /// `None` when no copy is running.
    pause_cancel: Mutex<Option<Arc<copy_engine::PauseCancel>>>,

    /// Pause/cancel handle for an active verification.
    /// `None` when no verification is running.
    verify_pc: Mutex<Option<Arc<copy_engine::PauseCancel>>>,

    /// True while a copy engine thread runs. A second `start_copy` would
    /// replace `pause_cancel` / `reply_tx` and leave the first copy without
    /// any way to pause, cancel or answer its prompts.
    copy_running: Arc<AtomicBool>,
    /// Same for the verification engine.
    verify_running: Arc<AtomicBool>,

    /// One-shot reply channel for interactive copy-engine prompts.
    ///
    /// ### Lifecycle
    /// 1. `start_copy` creates an `mpsc::sync_channel(1)` and stores the **sender**
    ///    end (`SyncSender`) here, inside `Some(…)`.
    /// 2. When the copy engine encounters a non-empty destination or a file conflict,
    ///    it sends a `Msg::NonEmptyDest` or `Msg::Conflicts` and then **blocks**,
    ///    waiting for a `Reply` on the **receiver** end.
    /// 3. The forwarding thread relays the message to JavaScript as a `copy-prompt`
    ///    Tauri event. JavaScript displays a dialog to the user.
    /// 4. The user clicks a button; JavaScript calls `invoke("prompt_reply", …)`.
    /// 5. `prompt_reply` pops the `SyncSender` from this field and sends the `Reply`,
    ///    which unblocks the copy engine thread.
    ///
    /// ### Why `Option<SyncSender<…>>`?
    /// - `None` → no copy operation is in progress (startup state, or between copies).
    /// - `Some(tx)` → a copy is running and the engine may prompt the user.
    /// Using `Option` makes the "no copy in progress" state explicit and avoids
    /// a dummy channel being allocated when the app starts.
    ///
    /// ### `SyncSender` vs `Sender`
    /// `mpsc::channel()` creates an **unbounded** channel with an async `Sender`.
    /// `mpsc::sync_channel(n)` creates a **bounded** channel (capacity = n) with a
    /// `SyncSender` that blocks if the buffer is full. With capacity = 1, the send
    /// in `prompt_reply` is always non-blocking in practice (the engine consumes the
    /// reply immediately), but the bounded buffer avoids any dynamic allocation.
    reply_tx: Mutex<Option<mpsc::SyncSender<copy_engine::Reply>>>,

    /// The open project, if any (see project.rs). Lock order: `settings`
    /// first, then `project`.
    project: Mutex<Option<OpenProject>>,

    /// Jobs of the current run waiting for its single end-of-run email
    /// (the queue's paper plane), sent by `email_batch("send")`.
    email_batch: Mutex<Vec<email::Job>>,
}

/// A project while it is open. `settings` then holds the project's values of
/// the project-scoped keys; `global_fields` keeps the global values, written
/// back to settings.json and restored when the project closes.
struct OpenProject {
    id:   String,
    name: String,
    dir:  PathBuf,
    global_fields: serde_json::Map<String, serde_json::Value>,
}

// ── Application entry point ───────────────────────────────────────────────────

/// Tauri application bootstrap — the first Rust function the OS calls.
///
/// `fn main()` is the conventional name for the program entry point in Rust.
/// The OS calls it when the binary is executed.
///
/// ### Builder pattern
/// `tauri::Builder::default()` returns a `Builder` struct with safe defaults.
/// Each `.method()` call configures one aspect of the application and returns
/// the same `Builder` so calls can be chained (the "builder pattern"). The chain
/// terminates with `.run(…)` which takes ownership of the builder, creates the
/// WebView window, and enters the event loop. It never returns under normal
/// operation.
///
/// ### `.plugin(tauri_plugin_dialog::init())`
/// Registers the dialog plugin, which exposes
/// `window.__TAURI__.dialog.open({ directory: true })` in JavaScript.
/// Without this line, the dialog API is unavailable in JS and any call to it
/// will throw a runtime error. Plugins in Tauri v2 must be explicitly registered.
///
/// ### `.manage(AppState { … })`
/// Hands the `AppState` value to Tauri, which wraps it in an `Arc<AppState>`
/// and stores it in the application. From this point on, any command handler
/// that declares `state: State<AppState>` receives an `Arc`-backed reference
/// to the same instance — no cloning of the data, just cloning the `Arc` pointer.
///
/// ### `tauri::generate_handler![…]`
/// A macro that generates the internal dispatch table Tauri uses to route
/// `invoke("name", args)` calls from JavaScript to the correct Rust function.
/// Every function listed here must be annotated with `#[tauri::command]`.
/// Functions not listed here cannot be called from JS (they are invisible).
///
/// ### `tauri::generate_context!()`
/// A macro that reads `tauri.conf.json` **at compile time** and embeds the
/// application metadata (name, version, identifier, asset paths) into the binary.
/// It does not perform any I/O at runtime.
///
/// ### `.expect("…")`
/// `.run()` returns `Result<(), tauri::Error>`. `.expect(msg)` panics with `msg`
/// if the result is `Err(…)`. This is appropriate here because a failure to start
/// the event loop is a fatal, unrecoverable error — there is nothing sensible to
/// do except crash with a clear message.
/// Persistent log: `bartleby.log` next to settings.json (rotated to
/// `bartleby.log.old` above 5 MB). Before this, log::warn!/error! calls went
/// nowhere because no logger was installed.
fn init_logging() {
    let dir = Settings::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("bartleby.log");
    if std::fs::metadata(&path).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("bartleby.log.old"));
    }
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = simplelog::WriteLogger::init(
            simplelog::LevelFilter::Info, simplelog::Config::default(), file);
        log::info!("Bartleby {} started", VERSION);
    }
}

fn main() {
    init_logging();
    let mut builder = tauri::Builder::default();
    // One Bartleby at a time: each instance keeps the whole settings in memory
    // and rewrites settings.json, so a second one would undo the first one's
    // changes. Launching it again brings the running window to the front.
    // Must be the first plugin registered. Not in debug builds, so that
    // `npm run dev` works next to the installed application.
    if !cfg!(debug_assertions) {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }));
    }
    builder
        // Register the dialog plugin (enables window.__TAURI__.dialog in JavaScript).
        // Without this, folder picker dialogs cannot be opened from JS.
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())

        // Register our AppState as Tauri-managed shared state.
        // Tauri wraps it in Arc<AppState> and injects it into command handlers.
        .manage(AppState {
            // Load settings from disk at startup (falls back to defaults if absent).
            settings: Mutex::new(Settings::load()),
            // No copy is running yet.
            pause_cancel: Mutex::new(None),
            // No verification is running yet.
            verify_pc: Mutex::new(None),
            // No copy is running yet, so no reply channel exists.
            reply_tx: Mutex::new(None),
            copy_running: Arc::new(AtomicBool::new(false)),
            verify_running: Arc::new(AtomicBool::new(false)),
            project: Mutex::new(None),
            email_batch: Mutex::new(Vec::new()),
        })

        // Register all Tauri commands callable from JavaScript.
        // `generate_handler!` is a macro: it expands to the glue code that
        // deserialises JS arguments, calls the Rust function, and serialises the return value.
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            start_copy,
            prompt_reply,
            pause_copy,
            resume_copy,
            cancel_copy,
            quit_app,
            is_system_dark_mode,
            open_destinations,
            send_notification,
            save_log,
            get_home_dir,
            get_app_version,
            check_for_update,
            get_volume_info,
            get_source_size,
            list_volumes,
            list_dir,
            create_folder,
            rename_path,
            trash_paths,
            open_path,
            reveal_path,
            dest_path_status,
            set_window_theme,
            open_verifier_window,
            parse_verification_file,
            start_verification,
            pause_verification,
            resume_verification,
            cancel_verification,
            save_verify_html,
            generate_post_verify_mhl,
            list_projects,
            create_project,
            open_project,
            close_project,
            get_project_state,
            export_project_journal,
            excel_sheet_kinds,
            set_smtp_password,
            has_smtp_password,
            send_test_email,
            email_outbox,
            email_batch,
            resolve_call,
            paths_exist,
            media_preview,
        ])

        // ── Application setup — runs once during initialisation ───────────────
        // Creating a second WebView2 window from a command at runtime is
        // unreliable on Windows (the event loop deadlocks while WebView2's COM
        // callbacks wait for it). Creating it here, during init — the same phase
        // in which the main window is created — is reliable on every platform.
        .setup(|app| {
            let handle = app.handle().clone();

            // The verification window is created once, hidden. It is shown on
            // demand by `open_verifier_window` and hidden again (not destroyed)
            // when closed, so it is never re-created at runtime.
            match tauri::WebviewWindowBuilder::new(
                &handle,
                "verifier",
                tauri::WebviewUrl::App("verifier.html".into()),
            )
            .title("Bartleby — Verification")
            .inner_size(980.0, 700.0)
            .min_inner_size(700.0, 500.0)
            .resizable(true)
            // Same as the main window (tauri.conf.json): no OS decorations, the
            // title bar and rounded corners are drawn by appearance.js.
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .visible(false)
            .center()
            .build()
            {
                Ok(verifier) => {
                    let h = handle.clone();
                    verifier.on_window_event(move |event| {
                        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                            // Hide instead of destroy — keeps re-opening instant
                            // and avoids the fragile runtime re-creation path.
                            api.prevent_close();
                            if let Some(w) = h.get_webview_window("verifier") {
                                let _ = w.hide();
                            }
                        }
                    });
                }
                Err(e) => eprintln!("Bartleby: could not create verifier window: {e}"),
            }

            // Closing the main window quits the whole application (the still-existing
            // hidden verifier window would otherwise keep the process alive). We do
            // NOT exit directly: instead we veto the close and hand control to JS,
            // which warns the user if a copy is running, then calls `quit_app`.
            // When no copy is running, JS calls `quit_app` immediately.
            if let Some(main_win) = app.get_webview_window("main") {
                let h = handle.clone();
                main_win.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        if let Some(w) = h.get_webview_window("main") {
                            let _ = w.emit("app-close-requested", ());
                        }
                    }
                });
            }

            Ok(())
        })

        // Start the Tauri event loop. This call blocks until the window is closed.
        // `generate_context!()` reads tauri.conf.json at compile time.
        .run(tauri::generate_context!())

        // Panic with a clear message if the event loop fails to start.
        // `.expect()` is equivalent to: if Err(e) { panic!("error while running Bartleby: {}", e) }
        .expect("error while running Bartleby");
}

// ── Tauri commands ────────────────────────────────────────────────────────────
//
// A Tauri command is a Rust function that can be called from JavaScript.
// Annotate it with `#[tauri::command]` — this macro:
//   1. Generates a wrapper function that Tauri's dispatcher can call.
//   2. Handles JSON deserialisation of arguments from JS.
//   3. Handles JSON serialisation of the return value back to JS.
//
// On the JavaScript side:
//   const result = await window.__TAURI__.core.invoke("function_name", { arg: value });
//
// Key rules:
//   • Parameter names in JS must match Rust parameter names in snake_case.
//     Tauri also accepts camelCase JS keys and converts them automatically.
//   • Parameters injected by Tauri (State<T>, Window, AppHandle…) must NOT be
//     passed from JS — Tauri injects them automatically and JS is unaware of them.
//   • Return type `Result<T, String>` → resolves the JS Promise on Ok,
//     rejects it (throws in await) on Err.
//   • Return type `T` (no Result) → always resolves.

/// Returns a clone of the current user settings.
///
/// Called by `main.js` at startup to populate all UI controls:
/// checkboxes, text fields, and the active colour theme.
///
/// ### Why `.clone()` instead of returning a reference?
/// Tauri serialises the return value to JSON to send it across the Rust→JS
/// boundary. Serialisation requires the value (or a reference to it), but the
/// `MutexGuard` that gives us access to the `Settings` is only valid while the
/// mutex is locked. Returning a reference would keep the mutex locked until the
/// JavaScript side finishes — which is impossible across the IPC boundary.
/// Instead, we call `.clone()` to produce an independent copy of the settings,
/// then drop the guard (which releases the lock). The clone is cheap because
/// `Settings` only contains `String` and `bool` values.
///
/// ### `.lock().unwrap()`
/// `Mutex::lock()` returns `Result<MutexGuard<T>, PoisonError<…>>`.
/// A `PoisonError` occurs only if another thread panicked while holding the lock
/// (a "poisoned mutex"). In normal operation this never happens. `.unwrap()` is
/// therefore safe here — it would only panic in the presence of a prior bug.
#[tauri::command]
fn get_settings(state: State<AppState>) -> Settings {
    // 1. Acquire the mutex lock → get a MutexGuard<Settings>
    // 2. Call .clone() on the Settings inside the guard
    // 3. The guard is dropped here (end of expression) → mutex is unlocked
    state.settings.lock().unwrap().clone()
}

/// Replaces the current settings with `new_settings` and persists them to disk.
///
/// Called from `main.js` when the user changes a checkbox or saves the settings
/// dialog. The new settings take effect immediately for all subsequent operations.
///
/// ### `new_settings: Settings`
/// The argument is received by **value** (ownership transferred from Tauri's
/// deserialiser). Tauri deserialised it from the JSON payload sent by JavaScript.
///
/// ### `*s = new_settings` — dereference assignment
/// `state.settings.lock().unwrap()` returns a `MutexGuard<Settings>`.
/// `MutexGuard<T>` implements the `DerefMut` trait, which means it can be
/// treated as a `&mut T` (a mutable reference to the inner value).
/// The `*` dereferences the guard to get a `Settings`, and `= new_settings`
/// replaces that entire value in one assignment — equivalent to `*ptr = val` in C.
///
/// ### `Ok(())` — the unit return
/// `()` (pronounced "unit") is Rust's equivalent of `void`. `Result<(), String>`
/// signals success with no meaningful value. JavaScript receives a resolved Promise.
#[tauri::command]
fn save_settings(state: State<AppState>, new_settings: Settings) -> Result<(), String> {
    let mut s = state.settings.lock().unwrap();
    *s = new_settings;
    let open = state.project.lock().unwrap();
    match &*open {
        None => s.save(),
        // With a project open, its keys go to project.json and settings.json
        // keeps the global values.
        Some(p) => {
            let mut pr = project::load(&p.id)?;
            pr.fields = project::extract_fields(&s);
            project::save(&p.id, &pr)?;
            project::overlay(&s, &p.global_fields).save()
        }
    }
}

// ── Projects ──────────────────────────────────────────────────────────────────

/// What the main window shows of the open project.
#[derive(Serialize)]
struct ProjectState {
    id:   String,
    name: String,
    dir:  String,
    jobs: usize,
    days: Vec<project::DaySummary>,
    /// `%day` now, and the day to offer at opening (see `suggested_day`).
    current_day:   String,
    suggested_day: String,
    /// The effective settings (project values applied).
    settings: Settings,
}

fn project_state(s: &Settings, p: &OpenProject) -> ProjectState {
    let records = project::read_journal(&p.dir);
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    ProjectState {
        id: p.id.clone(),
        name: p.name.clone(),
        dir: p.dir.display().to_string(),
        jobs: records.len(),
        days: project::day_summaries(&records),
        current_day: s.folder_shoot_day.clone(),
        suggested_day: project::suggested_day(&s.folder_shoot_day, &records, &today),
        settings: s.clone(),
    }
}

/// The global settings: `s` without the open project's values.
fn global_settings(s: &Settings, open: &Option<OpenProject>) -> Settings {
    match open {
        Some(p) => project::overlay(s, &p.global_fields),
        None => s.clone(),
    }
}

#[tauri::command]
fn list_projects() -> Vec<project::ProjectSummary> {
    project::list()
}

fn open_project_inner(state: &AppState, id: &str) -> Result<ProjectState, String> {
    ensure_idle(state)?;
    let mut pr = project::load(id)?;
    pr.last_opened = project::now_local();
    project::save(id, &pr)?;
    let mut s = state.settings.lock().unwrap();
    let mut open = state.project.lock().unwrap();
    let mut global = global_settings(&s, &open);
    global.last_project = id.to_string();
    global.save()?;
    let mut eff = project::overlay(&global, &pr.fields);
    eff.last_project = id.to_string();
    let p = OpenProject {
        id: id.to_string(),
        name: pr.name.clone(),
        dir: project::project_dir(id)?,
        global_fields: project::extract_fields(&global),
    };
    log::info!("Project opened: {}", pr.name);
    let st = project_state(&eff, &p);
    *s = eff;
    *open = Some(p);
    Ok(st)
}

#[tauri::command]
fn open_project(state: State<AppState>, id: String) -> Result<ProjectState, String> {
    open_project_inner(&state, &id)
}

/// Creates a project from the global settings and opens it.
#[tauri::command]
fn create_project(state: State<AppState>, name: String) -> Result<ProjectState, String> {
    ensure_idle(&state)?;
    let global = {
        let s = state.settings.lock().unwrap();
        let open = state.project.lock().unwrap();
        global_settings(&s, &open)
    };
    let id = project::create(&name, &global)?;
    open_project_inner(&state, &id)
}

/// Back to the global settings, which are returned.
#[tauri::command]
fn close_project(state: State<AppState>) -> Result<Settings, String> {
    ensure_idle(&state)?;
    let mut s = state.settings.lock().unwrap();
    let mut open = state.project.lock().unwrap();
    let mut global = global_settings(&s, &open);
    global.last_project = String::new();
    global.save()?;
    *s = global.clone();
    *open = None;
    Ok(global)
}

#[tauri::command]
fn get_project_state(state: State<AppState>) -> Option<ProjectState> {
    let s = state.settings.lock().unwrap();
    let open = state.project.lock().unwrap();
    open.as_ref().map(|p| project_state(&s, p))
}

/// Writes the open project's journal as an Excel workbook at `path`.
#[tauri::command]
fn export_project_journal(state: State<AppState>, path: String) -> Result<(), String> {
    let (dir, name, sheets) = {
        let s = state.settings.lock().unwrap();
        let open = state.project.lock().unwrap();
        let p = open.as_ref().ok_or("No project is open.")?;
        (p.dir.clone(), p.name.clone(), s.excel_sheets.clone())
    };
    let records = project::read_journal(&dir);
    project::export_xlsx(std::path::Path::new(&path), &name, &records, &sheets)
}

/// The kinds of sheet and their columns, for the Excel window.
#[tauri::command]
fn excel_sheet_kinds() -> Vec<project::SheetKind> {
    project::sheet_kinds()
}

// ── Event payload structs ──────────────────────────────────────────────────────
//
// These structs are the data "envelopes" carried by Tauri events emitted from Rust
// to JavaScript via `win.emit("event-name", payload)`.
//
// ### How the JS side receives them
// In JavaScript:
//   window.__TAURI__.event.listen("copy-progress", event => {
//       const { fraction, label } = event.payload; // payload is the serialised struct
//   });
//
// ### `#[derive(Clone)]`
// `win.emit()` takes ownership of the payload. If we needed to emit the same
// payload to multiple windows, we would need to clone it. Tauri requires the
// payload type to be `Clone` even for single-window apps (it may clone internally
// for routing purposes). Deriving `Clone` auto-generates a method that copies all
// fields.
//
// ### `#[derive(Serialize)]`
// Tauri serialises the payload struct to JSON before sending it over the IPC
// bridge to JavaScript. `serde::Serialize` is auto-implemented by this derive
// macro. The JSON keys match the Rust field names (snake_case by default).
//
// ### Inline struct fields
// Fields are written on one line here (e.g. `struct LogPayload { line: String }`)
// because each struct is small and purpose-specific. Both styles are valid Rust.

/// Payload for `copy-progress` events: progress bar fraction and label text.
#[derive(Clone, Serialize)]
struct ProgressPayload {
    /// Progress fraction in [0.0, 1.0]. JavaScript multiplies by 100 for percentage.
    fraction: f64,
    /// Text shown below the progress bar: current filename + speed.
    label:    String,
    /// Estimated remaining time in seconds (copy + verify), or `None` during the
    /// warmup window / non-applicable phases. Computed by the phase-aware
    /// slowest-medium model in the copy engine ticker.
    eta_secs: Option<f64>,
}

/// Payload for `copy-log` events: one line of text to append to the log panel.
#[derive(Clone, Serialize)]
struct LogPayload {
    /// A single log line, always terminated with `\n`.
    line: String,
}

/// Payload for `copy-done` events: final operation result.
#[derive(Clone, Serialize)]
struct DonePayload {
    /// `true` = all files copied (and verified) successfully.
    /// `false` = at least one copy error or MD5 mismatch occurred.
    ok:      bool,
    /// One-line human-readable summary, shown in the UI status label.
    summary: String,
}

/// One entry in the conflict table shown to the user.
#[derive(Clone, Serialize)]
struct ConflictItemPayload {
    rel_path:   String,
    size_match: bool,
    date_match: bool,
}

/// Payload for `copy-prompt` events: requests the user to make a decision.
///
/// The copy engine is **blocked** waiting for a reply when this event is emitted.
/// JavaScript must call `invoke("prompt_reply", { reply: "continue"|"skip"|"cancel" })`
/// to unblock it.
#[derive(Clone, Serialize)]
struct PromptPayload {
    /// Discriminator for the dialog type:
    /// - `"non_empty"` → one or more destinations already contain files.
    /// - `"conflicts"` → one or more source files already exist in the destination.
    kind:  String,
    /// Destination paths for `non_empty` prompts. Empty for `conflicts`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    items: Vec<String>,
    /// Structured conflict data for `conflicts` prompts. Absent for `non_empty`.
    #[serde(skip_serializing_if = "Option::is_none")]
    conflict_items: Option<Vec<ConflictItemPayload>>,
}

// ── start_copy ────────────────────────────────────────────────────────────────

/// Arguments deserialised from the JavaScript `invoke("start_copy", args)` call.
///
/// `#[derive(Deserialize)]` auto-generates the code that converts the JSON object
/// sent by JavaScript into this Rust struct. Tauri calls that generated code before
/// invoking `start_copy`.
///
/// ### Field naming
/// Rust uses snake_case by default. JavaScript typically uses camelCase. Tauri
/// accepts both: `gen_md5` in Rust matches both `gen_md5` and `genMd5` in JS.
///
/// ### `#[allow(dead_code)]`
/// `open_dest` is sent by JavaScript but never read in Rust — the "open destinations"
/// logic lives entirely in the JavaScript `copy-done` event handler. Without this
/// attribute the Rust compiler would emit a `dead_code` warning for `open_dest`.
/// `allow(dead_code)` is the idiomatic way to suppress such warnings on fields that
/// are intentionally unused on one side of an API boundary.
#[derive(Deserialize)]
struct StartCopyArgs {
    /// Absolute path to the source directory (e.g. `/media/usb/SHOOT_2024`).
    src:          String,
    /// Absolute paths to one or more destination directories.
    destinations: Vec<String>,
    /// Hash algorithm to use for integrity verification and checksum file generation.
    /// One of: "none", "size", "md5", "sha1", "xxh64", "xxh3", "xxh128", "c4".
    hash_algo:    String,
    /// Generate a `{src_name}_report.csv` metadata table in each destination.
    gen_csv:      bool,
    /// Generate a `{src_name}_report.pdf` visual report in each destination.
    gen_pdf:      bool,
    /// Generate a self-contained `{src_name}_report.html` report in each destination.
    gen_html:     bool,
    /// Copy the source folder itself into the destination, not just its contents.
    /// When true:  destination/source_name/file.ext
    /// When false: destination/file.ext  (current default)
    copy_as_subfolder: bool,
    /// Generate an ASC MHL v2.0 hash list in each destination.
    /// Ignored when hash_algo is "none" or "size".
    #[serde(default)]
    gen_mhl:      bool,
    /// Per-job comment/note written into report headers (CSV, PDF, HTML).
    /// HTML string from the WYSIWYG editor (bold/italic/underline only).
    #[serde(default)]
    comment:      String,
    /// Plain-text note written only into the MHL `<comment>` field.
    /// Kept separate from `comment` so the MHL stays lightweight.
    #[serde(default)]
    mhl_comment:  String,
    /// Per-job shooting location written into report headers and MHL.
    #[serde(default)]
    location:     String,
    /// Whether to open each destination in the file manager after a successful copy.
    /// This flag is read by JavaScript in the `copy-done` handler, not by Rust.
    #[allow(dead_code)]
    open_dest:    bool,
    /// Optional filename override for checksum sidecar files (.md5, .xxh3, etc.).
    /// Empty string means use the default name (derived from source/destination name).
    #[serde(default)]
    checksum_name_override: String,
    /// Optional filename override for report files (.csv, .pdf, .html).
    /// Empty string means use the default name (derived from source/destination name).
    #[serde(default)]
    report_name_override: String,
    /// Optional subfolder inside each destination where reports are written.
    /// Empty string means reports land directly in the destination root.
    #[serde(default)]
    report_subfolder: String,
    /// Report columns of this job (`col_*` → shown), instead of the defaults
    /// of the settings. Absent: the defaults.
    #[serde(default)]
    report_columns: Option<std::collections::HashMap<String, bool>>,

    /// Project journal: the job's name and camera (`%camera` job variable),
    /// both optional — the source folder name and the camera models found in
    /// the metadata are used otherwise.
    #[serde(default)]
    journal_label: String,
    #[serde(default)]
    journal_camera: String,
    /// End-of-job email: `"send"` (the job's paper plane: its own email),
    /// `"batch"` (the queue's paper plane: kept for the end-of-run email) or
    /// `""` (none).
    #[serde(default)]
    email: String,
}

/// Launches the file transfer pipeline in two background threads and returns immediately.
///
/// This command is the **heart of the application**. Its job is:
/// 1. Validate the input (non-empty source and destinations).
/// 2. Create the communication channels between threads.
/// 3. Spawn the copy engine thread (does the actual work).
/// 4. Spawn the forwarding thread (relays progress to JavaScript).
/// 5. Return `Ok(())` — the operation continues asynchronously.
///
/// ### Why return immediately?
/// Tauri command handlers run on Tokio's async thread pool. If `start_copy` blocked
/// (e.g. by running the copy itself), it would consume a Tokio worker thread for
/// the entire duration of the transfer — potentially minutes or hours. Other commands
/// (`prompt_reply`, `get_settings`) could not be served in the meantime. By spawning
/// dedicated OS threads and returning immediately, the Tokio thread is freed for other
/// work instantly.
///
/// ### Thread ownership and `move` closures
/// In Rust, each value has exactly one owner at any given time. When a thread is
/// spawned with `thread::spawn(move || { … })`, the `move` keyword causes the closure
/// to **take ownership** of all variables it references from the enclosing scope.
/// After the `spawn`, those variables no longer exist in `start_copy` — they belong
/// to the new thread. This is how Rust prevents data races at compile time without
/// locks: if only one thread owns the data, no synchronisation is needed.
///
/// ### `mpsc` channels — Multiple Producer, Single Consumer
/// `mpsc::channel()` creates a pair `(Sender<T>, Receiver<T>)`:
/// - `Sender<T>` can be cloned and moved to multiple threads (the "multiple producers").
/// - `Receiver<T>` cannot be cloned — only one thread can read from it (the "single consumer").
/// - Sending is non-blocking (unless the channel is full — which unbounded channels never are).
/// - Receiving blocks until a message is available.
/// - If all `Sender` instances are dropped, `recv()` returns `Err(RecvError)` immediately.
///
/// ### `mpsc::sync_channel(1)` for the reply channel
/// Unlike the regular `channel()`, `sync_channel(n)` creates a **bounded** channel
/// that can buffer at most `n` messages. With `n = 1`:
/// - The `SyncSender` can send one message without blocking.
/// - A second send blocks until the receiver has consumed the first.
/// In our case, the engine always waits for a reply before prompting again,
/// so the buffer never fills — but `sync_channel(1)` avoids any heap allocation
/// for the buffer slot (it is pre-allocated on creation).
#[tauri::command]
fn start_copy(
    window: WebviewWindow,   // Tauri v2 window handle; used to emit events to JavaScript.
                             // Injected automatically by Tauri — not sent from JS.
    state:  State<AppState>, // Shared application state; injected by Tauri.
    args:   StartCopyArgs,   // Deserialised from the JSON payload sent by JavaScript.
) -> Result<(), String> {

    // ── Input validation ───────────────────────────────────────────────────────
    // Return early with a descriptive error string if the inputs are invalid.
    // Returning `Err(String)` causes Tauri to reject the JavaScript Promise,
    // which surfaces as a thrown exception in the `await` call.
    if args.src.is_empty() {
        return Err("Please choose a source directory.".into());
        // `.into()` converts `&str` to `String`. The `Err(…)` variant of `Result`
        // requires an owned `String` here (not a borrowed `&str`).
    }
    if args.destinations.is_empty() {
        return Err("Please add at least one destination.".into());
    }
    // An unrecognised value would fall back to "none" (no verification at
    // all) without anyone noticing: refuse it.
    if !["none", "size", "md5", "sha1", "xxh64", "xxh3", "xxh128", "c4"].contains(&args.hash_algo.as_str()) {
        return Err(format!("Unknown hash algorithm: {:?}", args.hash_algo));
    }
    // One copy at a time (see AppState::copy_running). Cleared by the copy
    // thread when copy_engine::run returns.
    if state.copy_running.swap(true, Ordering::SeqCst) {
        return Err("A copy is already running.".into());
    }
    let copy_running = ClearOnDrop(state.copy_running.clone());

    // ── Path conversion: String → PathBuf ─────────────────────────────────────
    // JavaScript sends paths as plain strings (e.g. "/media/usb/SHOOT_2024").
    // Rust prefers `PathBuf` for filesystem paths because it:
    //   • Handles OS-specific separators automatically.
    //   • Provides type-safe path manipulation (.join(), .parent(), .extension()…).
    //   • Prevents accidentally treating a path as arbitrary text.
    let src_path = PathBuf::from(&args.src);

    // `.iter()` : iterate over &String references.
    // `.map(PathBuf::from)` : convert each &String to a PathBuf (via `From<&String>`).
    //   `PathBuf::from` is a function pointer here — shorthand for `|s| PathBuf::from(s)`.
    // `.collect()` : gather results into a new Vec<PathBuf>.
    //   The type annotation `Vec<PathBuf>` on the left tells `collect` which collection to build.
    let dst_paths: Vec<PathBuf> = args.destinations.iter().map(PathBuf::from).collect();

    // ── Settings snapshot ──────────────────────────────────────────────────────
    // Take a clone of the current settings before spawning threads.
    // Rationale: the copy engine needs the settings throughout its entire run
    // (for report header, active columns, etc.). We cannot lend a reference to
    // `AppState.settings` to another thread because:
    //   a) The borrow would need to outlive `start_copy`, violating the borrow rules.
    //   b) The Mutex lock would be held for the entire duration — blocking UI changes.
    // A cheap clone avoids both issues: the engine gets its own copy, the Mutex is
    // unlocked immediately after `.clone()`.
    let mut settings_snapshot = state.settings.lock().unwrap().clone();
    if let Some(columns) = &args.report_columns {
        settings_snapshot = settings_snapshot.with_columns(columns);
    }

    // ── Create communication channels ─────────────────────────────────────────
    // Channel 1: copy engine → forwarding thread (unbounded, async).
    // The copy engine can send as many messages as it wants without blocking.
    // ── Project journal, email ────────────────────────────────────────────────
    // The job's record is started here and completed by the forwarding thread:
    // written to the project's journal (with a project open) and sent by email
    // (when enabled).
    let (journal_dir, project_name) = match state.project.lock().unwrap().as_ref() {
        Some(p) => (Some(p.dir.clone()), p.name.clone()),
        None => (None, settings_snapshot.project_title.clone()),
    };
    let email_mode = if !settings_snapshot.email_to.trim().is_empty()
                     && (args.email == "send" || args.email == "batch") { args.email.clone() } else { String::new() };
    let email_on = !email_mode.is_empty();
    if !args.email.is_empty() {
        if email_on { log::info!("email: {} at the end of this job (to {})", email_mode, settings_snapshot.email_to.trim()); }
        else { log::warn!("email: asked ({}) but no recipient is set", args.email); }
    }
    let mut record: Option<project::JobRecord> = (journal_dir.is_some() || email_on).then(|| {
        let src_name = src_path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let destinations = dst_paths.iter()
            .map(|d| if args.copy_as_subfolder { d.join(&src_name) } else { d.clone() })
            .map(|d| d.display().to_string())
            .collect();
        let label = if args.journal_label.trim().is_empty() { src_name.clone() }
                    else { args.journal_label.trim().to_string() };
        project::JobRecord {
            day: settings_snapshot.folder_shoot_day.clone(),
            started_at: project::now_local(),
            label,
            source: args.src.clone(),
            destinations,
            camera: args.journal_camera.trim().to_string(),
            hash_algo: args.hash_algo.clone(),
            location: args.location.clone(),
            note: args.comment.clone(),
            ..Default::default()
        }
    });
    let collect_meta = record.is_some();
    let mut email_settings = email_on.then(|| settings_snapshot.clone());

    let (tx, rx) = mpsc::channel::<copy_engine::Msg>();
    //  ──  ──
    //  │   └─ Receiver<Msg> — given to the forwarding thread
    //  └─ Sender<Msg> — given to the copy engine thread

    // Channel 2: forwarding thread ← JS → `prompt_reply` → copy engine (bounded, capacity 1).
    // The copy engine blocks on `reply_rx.recv()` after sending a prompt.
    // `prompt_reply` sends the user's answer on `reply_tx`, unblocking the engine.
    let (reply_tx, reply_rx) = mpsc::sync_channel::<copy_engine::Reply>(1);
    //             ────────
    //             Receiver<Reply> — given to the copy engine thread

    // Store the SyncSender in AppState so `prompt_reply` can retrieve it later.
    // `*state.reply_tx.lock().unwrap()` = dereference the MutexGuard to get
    // `Option<SyncSender<Reply>>`, then assign `Some(reply_tx)` to replace `None`.
    *state.reply_tx.lock().unwrap() = Some(reply_tx);

    // Create the pause/cancel handle and store it in AppState.
    let pc = copy_engine::PauseCancel::new();
    *state.pause_cancel.lock().unwrap() = Some(pc.clone());

    // ── Extract fields before moving into closures ─────────────────────────────
    let hash_algo = copy_engine::HashAlgo::from_str(&args.hash_algo);
    let gen_csv   = args.gen_csv;
    let gen_pdf   = args.gen_pdf;
    let gen_html  = args.gen_html;
    let gen_mhl   = args.gen_mhl;
    let comment              = args.comment;
    let mhl_comment          = args.mhl_comment;
    let location             = args.location;
    let checksum_name_override = args.checksum_name_override;
    let report_name_override   = args.report_name_override;
    let report_subfolder       = args.report_subfolder;

    // ── Thread 1: Copy engine ──────────────────────────────────────────────────
    // `thread::spawn(move || { … })` starts a new OS thread.
    //
    // `move` captures all referenced variables by MOVING them into the closure:
    //   - `src_path`, `dst_paths`, `settings_snapshot` → owned by this thread
    //   - `tx` (Sender<Msg>) → the engine sends its progress here
    //   - `reply_rx` (Receiver<Reply>) → the engine waits for prompt replies here
    //   - `hash_algo` (Copy enum), `gen_csv`/`gen_pdf`/`gen_html`/`gen_mhl` (bool is Copy) → copied
    //
    // After this `spawn`, `src_path`, `dst_paths`, `tx`, and `reply_rx` can no longer
    // be used in `start_copy` — ownership has been transferred to the new thread.
    // The compiler enforces this and will reject any attempt to use them afterwards.
    //
    // `copy_engine::run` is a long-running synchronous function (seconds to minutes).
    // It runs the three phases: copy → verify → reports.
    thread::spawn(move || {
        copy_engine::run(
            src_path,
            dst_paths,
            hash_algo,
            gen_csv,
            gen_pdf,
            gen_html,
            gen_mhl,
            args.copy_as_subfolder,
            comment,
            mhl_comment,
            location,
            checksum_name_override,
            report_name_override,
            report_subfolder,
            settings_snapshot,
            collect_meta,
            tx,
            reply_rx,
            pc,
        );
        drop(copy_running); // also cleared if run() panics (Drop runs on unwind)
        // When run() returns, `tx` is dropped. This signals the forwarding thread
        // that no more messages will arrive (Receiver::recv() will return Err).
    });

    // ── Thread 2: Event forwarding ─────────────────────────────────────────────
    // This thread's sole job is to translate `copy_engine::Msg` variants into
    // Tauri events that JavaScript can receive via `listen("event-name", …)`.
    //
    // ### Why not emit directly from the copy engine?
    // `copy_engine::run` is designed as pure I/O logic with no Tauri dependency.
    // It knows nothing about `WebviewWindow` or Tauri events. Keeping it pure:
    //   • Makes it testable without a Tauri runtime.
    //   • Allows the message format to evolve independently of the UI.
    //   • Separates the "what happened" (Msg) from "how to tell the UI" (emit).
    //
    // `window.clone()` clones the Arc-backed window handle — zero-cost pointer copy.
    // We must clone before the `move` closure below consumes `window`.
    let win = window.clone();

    thread::spawn(move || {
        // Figures of the job for the project journal (Msg::Stats, before Done).
        let mut stats: Option<copy_engine::JobStats> = None;
        // `loop` is an infinite loop in Rust (equivalent to `while true` in C/JS).
        // We exit via `break` when `Done` or `Err(_)` is received.
        loop {
            // `rx.recv()` blocks this thread until a message is available.
            // Returns:
            //   Ok(Msg)       → a message from the copy engine
            //   Err(RecvError) → all Sender instances have been dropped (copy thread ended)
            //
            // `match` performs exhaustive pattern matching — every possible variant
            // of the result must be handled, or the compiler rejects the code.
            match rx.recv() {

                // ── Progress update ───────────────────────────────────────────
                // Sent on every 1 MiB chunk read. JavaScript uses this to update
                // the progress bar. The event name "copy-progress" must match
                // exactly what JS listens for: listen("copy-progress", …).
                Ok(copy_engine::Msg::Progress(f, label, eta_secs)) => {
                    // `let _ = …` discards the Result from `.emit()`.
                    // A send failure means the window was closed — not actionable here.
                    let _ = win.emit("copy-progress", ProgressPayload { fraction: f, label, eta_secs });
                }

                // ── Log line ──────────────────────────────────────────────────
                // One line of text to append to the scrollable log panel in the UI.
                Ok(copy_engine::Msg::Log(line)) => {
                    let _ = win.emit("copy-log", LogPayload { line });
                }

                // ── Operation complete ────────────────────────────────────────
                // Emitted once at the very end of `copy_engine::run`.
                // `ok = false` if any file failed to copy or verify.
                // After emitting, we `break` out of the loop — this thread's job is done.
                Ok(copy_engine::Msg::Stats(st)) => {
                    stats = Some(st);
                }

                Ok(copy_engine::Msg::Done(ok, summary)) => {
                    let reports = stats.as_ref().map(|s| s.reports.clone()).unwrap_or_default();
                    let rec = record.take().and_then(|r| finish_record(r, ok, &summary, stats.take()));
                    if let (Some(dir), Some(rec)) = (&journal_dir, &rec) {
                        write_journal(&win, dir, rec);
                    }
                    if let (Some(es), Some(rec)) = (email_settings.take(), rec) {
                        if rec.status != "cancelled" {
                            if email_mode == "batch" {
                                // Before "copy-done": JS asks for the run's email after its last job.
                                win.state::<AppState>().email_batch.lock().unwrap().push((rec, reports));
                            } else {
                                send_email(win.clone(), es, project_name.clone(), vec![(rec, reports)]);
                            }
                        }
                    }
                    let _ = win.emit("copy-done", DonePayload { ok, summary });
                    break; // ← exits the loop; the thread function returns; thread ends
                }

                // ── Non-empty destination prompt ──────────────────────────────
                // The copy engine is BLOCKED on `reply_rx.recv()`, waiting for
                // the user's decision. We relay the prompt to JavaScript, which
                // will display a dialog. When the user clicks a button, JS calls
                // `invoke("prompt_reply", { reply: "continue" | "skip" | "cancel" })`.
                Ok(copy_engine::Msg::NonEmptyDest(paths)) => {
                    let _ = win.emit("copy-prompt", PromptPayload {
                        kind:           "non_empty".into(),
                        items:          paths,
                        conflict_items: None,
                    });
                }

                // ── File conflict prompt ──────────────────────────────────────
                // Same mechanism as NonEmptyDest. The engine is blocked; JS
                // shows a scrollable conflict table with size+date match indicators.
                Ok(copy_engine::Msg::Conflicts(infos)) => {
                    let conflict_items: Vec<ConflictItemPayload> = infos.into_iter()
                        .map(|ci| ConflictItemPayload {
                            rel_path:   ci.rel_path,
                            size_match: ci.size_match,
                            date_match: ci.date_match,
                        })
                        .collect();
                    let _ = win.emit("copy-prompt", PromptPayload {
                        kind:           "conflicts".into(),
                        items:          vec![],
                        conflict_items: Some(conflict_items),
                    });
                }

                // ── Channel closed unexpectedly ───────────────────────────────
                // All Sender<Msg> instances were dropped without sending Msg::Done.
                // This can happen if the copy thread panicked. We emit a Done(false)
                // so the UI resets to its idle state instead of spinning forever.
                Err(_) => {
                    let _ = win.emit("copy-log", LogPayload {
                        line: "\n✖  Operation ended unexpectedly.\n".into(),
                    });
                    let rec = record.take()
                        .and_then(|r| finish_record(r, false, "Operation ended unexpectedly.", stats.take()));
                    if let (Some(dir), Some(rec)) = (&journal_dir, &rec) {
                        write_journal(&win, dir, rec);
                    }
                    let _ = win.emit("copy-done", DonePayload {
                        ok:      false,
                        summary: "Operation ended unexpectedly.".into(),
                    });
                    break;
                }
            } // end match
        } // end loop
        // When this closure returns, `win` (the cloned WebviewWindow) is dropped.
        // The original `window` in `start_copy` was also dropped when start_copy returned.
        // Dropping all clones does NOT close the actual window — the real window
        // is owned by the Tauri runtime and lives until the user closes it.
    });

    // Return immediately. The copy is running in the background.
    // JavaScript receives a resolved Promise with no value (`undefined`),
    // then waits for "copy-progress" / "copy-done" events via `listen()`.
    Ok(())
}

/// Delivers the user's response to the copy engine's interactive prompt.
///
/// This command is called from JavaScript when the user clicks "Continue",
/// "Skip", or "Cancel" in a non-empty-destination or file-conflict dialog.
///
/// ### Flow
/// ```text
/// Completes a job's journal record and appends it. A job cancelled before
/// the end of the copy (at a prompt, or midway) is not written: its figures
/// are unknown and it is normally run again.
/// Completes the job's record when it ends; `None` for a job cancelled
/// before the end of the copy (it is neither journaled nor emailed).
fn finish_record(mut rec: project::JobRecord, ok: bool, summary: &str,
                 stats: Option<copy_engine::JobStats>) -> Option<project::JobRecord> {
    let cancelled = summary.contains("Cancelled.");
    if cancelled && stats.is_none() { return None; }
    rec.finished_at = project::now_local();
    rec.summary = summary.trim_start_matches(|c: char| !c.is_alphanumeric()).to_string();
    rec.status = if ok { "ok" } else if cancelled { "cancelled" }
                 else if stats.is_some() { "errors" } else { "failed" }.to_string();
    if let Some(st) = stats {
        rec.files = st.files;
        rec.bytes = st.bytes;
        rec.clips = st.clips;
        rec.footage_secs = st.footage_secs;
        rec.errors = st.errors;
        if rec.camera.is_empty() { rec.camera = st.cameras.join(", "); }
        rec.reel = st.reels.join(", ");
    }
    Some(rec)
}

fn write_journal(win: &WebviewWindow, dir: &std::path::Path, rec: &project::JobRecord) {
    match project::append_record(dir, rec) {
        Ok(()) => { let _ = win.emit("journal-updated", ()); }
        Err(e) => {
            log::error!("journal: {}", e);
            let _ = win.emit("copy-log", LogPayload {
                line: format!("△  Project journal not updated: {}\n", e),
            });
        }
    }
}

/// Email lines come after the job's end, when JS no longer listens to
/// "copy-log": they have their own event.
fn email_log(win: &WebviewWindow, line: String) {
    let _ = win.emit("email-log", LogPayload { line });
}

/// Sends an email (one job, or a whole run) on its own thread: SMTP can take
/// seconds, and the copy's threads must never wait for it.
fn send_email(win: WebviewWindow, s: settings::Settings, project: String, jobs: Vec<email::Job>) {
    thread::spawn(move || {
        match email::send_jobs(&s, &project, &jobs) {
            Ok(email::Outcome::Sent) => {
                log::info!("email sent to {} ({} job(s))", s.email_to.trim(), jobs.len());
                email_log(&win, format!("✉  Email sent to {}\n", s.email_to.trim()));
                // The way is open: send what was waiting.
                let (sent, _, _) = email::flush_outbox(&s);
                if sent > 0 { email_log(&win, format!("✉  {} earlier email(s) sent from the outbox\n", sent)); }
            }
            Ok(email::Outcome::Queued(e)) => {
                log::warn!("email queued: {}", e);
                email_log(&win, format!("△  Email not sent ({}) — kept in the outbox, sent again later\n", e));
            }
            Err(e) => {
                log::error!("email: {}", e);
                email_log(&win, format!("✖  Email not sent: {}\n", e));
            }
        }
        let _ = win.emit("email-outbox", email::outbox_len());
    });
}

/// The end-of-run email: `"clear"` at the start of a run, `"send"` after its
/// last job (one email for every job of the run that ended, with all their
/// reports; nothing when none did).
#[tauri::command]
fn email_batch(action: String, window: WebviewWindow, state: State<'_, AppState>) {
    let jobs = std::mem::take(&mut *state.email_batch.lock().unwrap());
    if action != "send" || jobs.is_empty() { return; }
    let s = state.settings.lock().unwrap().clone();
    let project = state.project.lock().unwrap().as_ref().map(|p| p.name.clone())
        .unwrap_or_else(|| s.project_title.clone());
    send_email(window, s, project, jobs);
}

/// One request to DaVinci Resolve (see resolve.rs / resolve_bridge.py),
/// on a blocking thread: Resolve may take minutes to import many clips.
#[tauri::command]
async fn resolve_call(cmd: String, args: serde_json::Value) -> Result<serde_json::Value, resolve::ResolveError> {
    tauri::async_runtime::spawn_blocking(move || resolve::call(&cmd, args))
        .await
        .map_err(|e| resolve::ResolveError { code: "error".into(), message: e.to_string() })?
}

/// What a send to Resolve takes from a folder, and what it leaves
/// out (the send window shows it; before the copy, on the job's source).
#[tauri::command]
async fn media_preview(media: String, proxy_folder: String) -> serde_json::Value {
    tauri::async_runtime::spawn_blocking(move || {
        let media = std::path::PathBuf::from(media);
        let skip = camera_files::proxy_folder(&media, &proxy_folder);
        camera_files::media_preview(&media, Some(&skip))
    }).await.unwrap_or(serde_json::Value::Null)
}

/// Which of these paths exist (the Resolve window offers only copied folders).
#[tauri::command]
fn paths_exist(paths: Vec<String>) -> Vec<bool> {
    paths.iter().map(|p| std::path::Path::new(p).is_dir()).collect()
}

/// Email settings as the Settings → Email tab sends them (not yet saved).
#[derive(Deserialize)]
struct EmailDraft {
    smtp_host: String,
    smtp_port: u16,
    smtp_security: String,
    smtp_user: String,
    email_from: String,
    email_to: String,
}

impl EmailDraft {
    fn apply(self, mut s: settings::Settings) -> settings::Settings {
        s.smtp_host = self.smtp_host;
        s.smtp_port = self.smtp_port;
        s.smtp_security = self.smtp_security;
        s.smtp_user = self.smtp_user;
        s.email_from = self.email_from;
        s.email_to = self.email_to;
        s
    }
}

/// Saves the SMTP password in the system keyring ("" removes it).
#[tauri::command]
async fn set_smtp_password(draft: EmailDraft, password: String, state: State<'_, AppState>) -> Result<(), String> {
    let s = draft.apply(state.settings.lock().unwrap().clone());
    tauri::async_runtime::spawn_blocking(move || email::set_password(&s, &password))
        .await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn has_smtp_password(draft: EmailDraft, state: State<'_, AppState>) -> Result<bool, String> {
    let s = draft.apply(state.settings.lock().unwrap().clone());
    tauri::async_runtime::spawn_blocking(move || email::has_password(&s))
        .await.map_err(|e| e.to_string())
}

/// Sends a test email with the settings being edited.
#[tauri::command]
async fn send_test_email(draft: EmailDraft, password: String, state: State<'_, AppState>) -> Result<(), String> {
    let s = draft.apply(state.settings.lock().unwrap().clone());
    tauri::async_runtime::spawn_blocking(move || email::send_test(&s, Some(&password)))
        .await.map_err(|e| e.to_string())?
}

#[derive(Serialize)]
struct OutboxState { sent: usize, waiting: usize, error: String }

/// Emails waiting in the outbox; with `send`, tries to send them first.
#[tauri::command]
async fn email_outbox(send: bool, state: State<'_, AppState>) -> Result<OutboxState, String> {
    let s = state.settings.lock().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if send && email::outbox_len() > 0 {
            let (sent, waiting, error) = email::flush_outbox(&s);
            OutboxState { sent, waiting, error }
        } else {
            OutboxState { sent: 0, waiting: email::outbox_len(), error: String::new() }
        }
    }).await.map_err(|e| e.to_string())
}

/// copy engine: sends Msg::NonEmptyDest(…) → blocks on reply_rx.recv()
/// forwarding:  receives Msg, emits "copy-prompt" event to JS
/// JavaScript:  shows dialog, user clicks "Continue"
/// JavaScript:  invoke("prompt_reply", { reply: "continue" })
/// prompt_reply: maps "continue" → Reply::Continue, sends on reply_tx
/// copy engine: reply_rx.recv() returns Ok(Reply::Continue) → continues
/// ```
///
/// ### `.as_ref()` on the `MutexGuard`
/// `state.reply_tx.lock().unwrap()` returns a `MutexGuard<Option<SyncSender<Reply>>>`.
/// We need to call `.send()` on the `SyncSender` without taking ownership of it
/// (so it stays in `AppState` for potential future prompts in the same copy).
/// `.as_ref()` converts `&Option<T>` to `Option<&T>` — a reference to the inner value,
/// not ownership of it. We can then call `.send()` through the shared reference.
///
/// ### `if let Some(tx) = …`
/// If no copy is in progress, `reply_tx` is `None` and this is a no-op.
/// `if let Some(x) = option_value` is the idiomatic way to unpack an `Option`
/// and execute a block only when the value is `Some(x)`.
#[tauri::command]
fn prompt_reply(state: State<AppState>, reply: String) -> Result<(), String> {
    // Map the JavaScript string to the Rust enum variant.
    // `match` is exhaustive: the `_` arm catches any unexpected values (e.g. typos
    // or future additions in JS) and treats them as "Cancel" for safety.
    let r = match reply.as_str() {
        "continue"  => copy_engine::Reply::Continue,
        "skip"      => copy_engine::Reply::Skip,
        "skip_keep" => copy_engine::Reply::SkipKeep,
        _           => copy_engine::Reply::Cancel,
    };
    // Acquire the lock, get an Option<&SyncSender<Reply>>, and send if Some.
    // `let _ = tx.send(r)` discards the Result — a send failure here means the
    // copy thread has already finished (Reply would be spurious anyway).
    // try_send, never send: this command runs on the main thread, and a reply
    // with no prompt waiting (double click, late answer) would block it on the
    // full channel and freeze the UI. Such a stale reply is dropped; the
    // engine also drains leftovers before each prompt.
    if let Some(tx) = state.reply_tx.lock().unwrap().as_ref() {
        let _ = tx.try_send(r);
    }
    Ok(())
}

// ── Transport controls ────────────────────────────────────────────────────────

/// Pauses the active copy between chunks and emits `copy-paused` to the frontend.
#[tauri::command]
fn pause_copy(window: WebviewWindow, state: State<AppState>) {
    if let Some(ref pc) = *state.pause_cancel.lock().unwrap() {
        pc.pause();
        let _ = window.emit("copy-paused", ());
    }
}

/// Resumes a paused copy and emits `copy-resumed` to the frontend.
#[tauri::command]
fn resume_copy(window: WebviewWindow, state: State<AppState>) {
    if let Some(ref pc) = *state.pause_cancel.lock().unwrap() {
        pc.resume();
        let _ = window.emit("copy-resumed", ());
    }
}

/// Cancels the active copy operation.
#[tauri::command]
fn cancel_copy(state: State<AppState>) {
    if let Some(ref pc) = *state.pause_cancel.lock().unwrap() {
        pc.cancel();
    }
    // If the engine is waiting on a prompt, it does not look at `pc`:
    // answer the prompt with Cancel so it stops right away.
    if let Some(tx) = state.reply_tx.lock().unwrap().as_ref() {
        let _ = tx.try_send(copy_engine::Reply::Cancel);
    }
}

/// Quits the whole application. Called from JS once the close-confirmation flow
/// (see the main-window `CloseRequested` handler) has been resolved by the user.
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

// ── Folder dialog ─────────────────────────────────────────────────────────────
//
// The folder picker is handled entirely in JavaScript:
//   const path = await window.__TAURI__.dialog.open({ directory: true });
//
// WHY? There is a known deadlock in Tauri v2 on Linux: the `tauri_plugin_dialog`
// `pick_folder` callback-based API requires the GTK main thread. But Tauri command
// handlers run on Tokio worker threads. Calling `pick_folder` from a worker thread
// deadlocks because the GTK main thread is busy running the Tauri event loop.
// Delegating the dialog call entirely to JavaScript (which runs on the WebView's
// main thread) sidesteps this issue completely with no loss of functionality.

/// Opens each path in a file manager window using the platform-native launcher.
///
/// Called by JavaScript in the `copy-done` event handler when the "Open destinations"
/// checkbox is checked and the copy completed successfully.
///
/// ### Platform-specific launchers
/// - **Linux**   — `xdg-open`: part of the XDG spec, supported by GNOME, KDE,
///   Cinnamon, XFCE, and virtually every Linux desktop environment.
/// - **macOS**   — `open`: built-in shell command, opens in Finder.
/// - **Windows** — `explorer`: opens a Windows Explorer window at the given path.
///
/// Each path is opened as a **separate child process** with `.spawn()`.
/// `.spawn()` is non-blocking: it starts the child process and returns immediately
/// without waiting for it to exit (unlike `.output()` which waits).
///
/// ### `#[cfg(target_os = "…")]` — conditional compilation
/// This attribute tells the Rust compiler to include the following expression only
/// when building for the specified operating system. The other branches are
/// **completely absent** from the compiled binary — there is no runtime branching.
/// This is determined at compile time, not at runtime.
///
/// ### `let _ = …spawn()`
/// `.spawn()` returns `io::Result<Child>`. We discard it with `let _ = …`
/// because a failure to open the file manager (e.g. `xdg-open` not installed)
/// is non-critical — the copy already succeeded.
/// Sends a native OS notification at the end of a copy operation.
///
/// ### Linux (including Linux Mint / Cinnamon)
/// Uses `notify-send` CLI directly via `std::process::Command`.
/// This always works on Linux Mint which ships libnotify by default.
/// `tauri_plugin_notification` can fail silently on Cinnamon because it
/// tries to contact a D-Bus notification daemon that may not respond
/// correctly in all session configurations.
///
/// ### macOS
/// Uses tauri_plugin_notification → Notification Center.
///
/// ### Windows
/// Uses tauri_plugin_notification → Toast notification (Action Center).
///
/// Errors are silently ignored — a missing notification is non-critical.
/// The result is already visible in the Bartleby UI.
#[tauri::command]
#[allow(unused_variables)]
fn send_notification(app: tauri::AppHandle, title: String, body: String) {
    #[cfg(target_os = "linux")]
    {
        // notify-send is the standard CLI for libnotify on Linux.
        // It is pre-installed on Linux Mint, Ubuntu, Fedora, and most distros.
        // -a "Bartleby" : sets the application name shown in the notification.
        // -i "dialog-information" : uses a standard system icon.
        // Timeout: default (system decides, typically 5 seconds).
        // CREATE_NO_WINDOW is not needed on Linux — no console window issue.
        let _ = std::process::Command::new("notify-send")
            .arg("-a").arg("Bartleby")
            .arg("-i").arg("dialog-information")
            .arg(&title)
            .arg(&body)
            .spawn(); // spawn() is non-blocking — we don't wait for completion
        return;
    }

    // macOS and Windows: use tauri_plugin_notification
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(not(target_os = "linux"))]
use tauri_plugin_notification::NotificationExt;
        let _ = app.notification()
            .builder()
            .title(title)
            .body(body)
            .show();
    }

}


#[tauri::command]
fn open_destinations(paths: Vec<String>) {
    // Iterate over each destination path string.
    // `for path in paths` moves each String out of the Vec (no cloning needed).
    for path in paths {
        // Linux: use the XDG file opener
        #[cfg(target_os = "linux")]
        let _ = std::process::Command::new("xdg-open").arg(&path).spawn();

        // macOS: use the Finder opener
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(&path).spawn();

        // Windows: use Windows Explorer
        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("explorer").arg(&path).spawn();
    }
}

/// Detects whether the operating system is currently using a dark colour scheme.
///
/// Returns `true` for dark mode, `false` for light mode (or if detection fails).
///
/// ### Why not use the CSS `prefers-color-scheme` media query?
/// Inside Tauri's WebKit WebView on Linux, the `@media (prefers-color-scheme: dark)`
/// CSS query is unreliable — the WebView does not always receive GTK theme change
/// signals, so it may report "light" even when the system uses a dark theme.
/// Querying the desktop environment directly from Rust, via `gsettings` or
/// environment variables, is the only reliable approach on Linux.
///
/// ### Linux detection strategy (three fallbacks in priority order)
///
/// 1. **`gsettings get org.gnome.desktop.interface color-scheme`** — the official
///    mechanism for GNOME 42+ (and GTK4 apps). Returns `'prefer-dark'` for dark mode.
///    This is the most authoritative source on modern GNOME and Ubuntu.
///
/// 2. **`GTK_THEME` environment variable** — some desktop environments and launcher
///    scripts set this variable when starting apps. If it contains "dark"
///    (e.g. `Adwaita:dark`), the user intends a dark theme.
///
/// 3. **`gsettings get org.cinnamon.desktop.interface gtk-theme`** — Linux Mint /
///    Cinnamon-specific. Returns the active GTK theme name (e.g. `'Mint-Y-Dark-Aqua'`).
///    If the theme name contains "dark", dark mode is active.
///
/// ### `#[cfg(target_os = "…")]`
/// Only one block is compiled per platform. The Linux block is absent from macOS and
/// Windows binaries, and vice versa. This prevents unused-import warnings and avoids
/// accidental calls to platform-specific APIs.
///
/// ### `String::from_utf8_lossy(&out.stdout)`
/// `Command::output()` returns stdout as `Vec<u8>` (raw bytes).
/// `from_utf8_lossy` converts `&[u8]` to a `Cow<str>` (Copy-on-Write string):
///   - If the bytes are valid UTF-8, it returns a borrowed `&str` (no allocation).
///   - If any byte is invalid UTF-8, it replaces it with the U+FFFD replacement
///     character and returns an owned `String`.
/// We call `.to_lowercase()` to make the comparison case-insensitive.
#[tauri::command]
fn is_system_dark_mode() -> bool {

    // ── Linux ─────────────────────────────────────────────────────────────────
    #[cfg(target_os = "linux")]
    {
        // Strategy 1: GNOME 42+ / GTK4 colour-scheme key
        // `std::process::Command::new("gsettings")` creates a command builder.
        // `.args([…])` appends multiple arguments at once (equivalent to three `.arg()` calls).
        // `.output()` runs the command, waits for it to finish, and captures stdout + stderr.
        // `.ok()?` would propagate None in a function returning Option — but here we use
        // `if let Ok(out)` instead, which silently continues if gsettings is not installed.
        if let Ok(out) = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout).to_lowercase();
            // Returns `'prefer-dark'` in dark mode, `'default'` in light mode.
            // `contains("dark")` is safe because neither "default" nor "prefer-dark"
            // is a substring of the other… and both contain or don't contain "dark".
            if s.contains("dark") { return true; }
        }

        // Strategy 2: GTK_THEME environment variable
        // `std::env::var("GTK_THEME")` returns `Ok(String)` if set, `Err` if absent.
        // Typical values: `"Adwaita:dark"`, `"Mint-Y-Dark-Aqua"`, `"Yaru-dark"`.
        if let Ok(theme) = std::env::var("GTK_THEME") {
            if theme.to_lowercase().contains("dark") { return true; }
        }

        // Strategy 3: Linux Mint / Cinnamon — gtk-theme key
        // On Cinnamon, the colour scheme is stored as a theme name, not a
        // "prefer-dark" flag. We match the pattern "dark" in the theme name.
        if let Ok(out) = std::process::Command::new("gsettings")
            .args(["get", "org.cinnamon.desktop.interface", "gtk-theme"])
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout).to_lowercase();
            if s.contains("dark") { return true; }
        }

        // None of the strategies indicated dark mode → assume light
        false
    }

    // ── macOS ─────────────────────────────────────────────────────────────────
    #[cfg(target_os = "macos")]
    {
        // `defaults read -g AppleInterfaceStyle` returns "Dark" in dark mode.
        // In light mode the key is absent and the command exits with a non-zero code,
        // returning empty stdout — so `.output()` succeeds but the content is empty.
        // We compare the trimmed, lowercased output to "dark" to handle both cases.
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
        {
            // `.trim()` strips leading/trailing whitespace and newlines.
            // `.to_lowercase()` normalises "Dark" → "dark" for comparison.
            return String::from_utf8_lossy(&out.stdout).trim().to_lowercase() == "dark";
        }
        false
    }

    // ── Windows ───────────────────────────────────────────────────────────────
    #[cfg(target_os = "windows")]
    {
        // Windows stores the dark mode preference in the registry at:
        //   HKEY_CURRENT_USER\SOFTWARE\Microsoft\Windows\CurrentVersion\Themes\Personalize
        //   Value: AppsUseLightTheme  REG_DWORD
        //     0 = dark mode active
        //     1 = light mode active (the default)
        //
        // We query this with the `reg` command-line tool, which is always present
        // on Windows — no extra dependency needed.
        //
        // ### Why `reg query` instead of the `winreg` crate?
        // Adding `winreg` to Cargo.toml works but increases compile time and binary
        // size for a single DWORD read. `reg query` is a built-in Windows tool
        // that has been available since Windows XP. The output is predictable and
        // easy to parse. The process creation overhead (~5 ms) is acceptable since
        // this is called only once at startup.
        //
        // ### `CREATE_NO_WINDOW` on Windows
        // We apply the same no-console-window flag used in metadata.rs / pdf_report.rs
        // to prevent a cmd.exe flash when `reg` is spawned at startup.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        if let Ok(out) = std::process::Command::new("reg")
            .args([
                "query",
                "HKCU\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                "/v", "AppsUseLightTheme",
            ])
            .creation_flags(CREATE_NO_WINDOW) // suppress cmd.exe flash
            .output()
        {
            // `reg query` output looks like:
            //   HKEY_CURRENT_USER\SOFTWARE\...\Personalize
            //       AppsUseLightTheme    REG_DWORD    0x0
            //
            // We search for "0x0" in the output:
            //   "0x0" → AppsUseLightTheme = 0 → dark mode ON  → return true
            //   "0x1" → AppsUseLightTheme = 1 → light mode    → return false
            // `.to_lowercase()` handles potential "0X0" variations.
            let s = String::from_utf8_lossy(&out.stdout).to_lowercase();
            // The line containing the value ends with either "0x0" (dark) or "0x1" (light).
            // We look for "applsuselighttheme" and then check if its value is 0x0.
            if s.contains("appsuselighttheme") {
                // Find the value: split on whitespace, look for "0x0" token
                return s.split_whitespace().any(|tok| tok == "0x0");
            }
        }

        // Fallback: try the CSS media query via a known Windows 10/11 approach.
        // If `reg` failed (shouldn't happen on Windows), default to light mode.
        false
    }

    // ── Any other platform (FreeBSD, OpenBSD, etc.) ───────────────────────────
    // `not(any(…))` is true when none of the listed conditions are true.
    // This block ensures the function compiles on platforms not listed above.
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

/// Applies a light/dark variant to one window.
///
/// Bartleby's windows are undecorated — the title bar is drawn in HTML by
/// `src/appearance.js` — so this no longer styles any native title bar. It still
/// matters for what the OS draws on our behalf: native file dialogs, the WebView
/// `prefers-color-scheme`, form controls and scrollbars.
///
/// `mode` is `"dark"` / `"light"` to force a variant, anything else (`"default"`)
/// to follow the OS.
fn apply_native_theme(win: &tauri::WebviewWindow, mode: &str) {
    let _ = win.set_theme(match mode {
        "dark"  => Some(Theme::Dark),
        "light" => Some(Theme::Light),
        _       => None, // follow the OS
    });
}

/// Sets the light/dark mode for every visible window.
///
/// `theme` is `"dark"` / `"light"` to override the OS, or `"default"` to
/// follow it. Hidden windows are skipped — calling `set_theme()` on a hidden
/// WebView2 window crashes the application on Windows.
///
/// Called by `src/appearance.js` whenever the colour theme is applied.
#[tauri::command]
fn set_window_theme(app: tauri::AppHandle, theme: String) {
    for label in &["main", "verifier"] {
        if let Some(win) = app.get_webview_window(label) {
            if win.is_visible().unwrap_or(false) {
                apply_native_theme(&win, &theme);
            }
        }
    }
}

/// Returns the application version string from Cargo.toml.
/// Used by the About modal to display the version without hardcoding it in HTML.
#[tauri::command]
fn get_app_version() -> &'static str {
    VERSION
}

/// Asks GitHub whether a newer release than this one is published.
/// `None` when up to date. The HTTP request blocks (up to 6 s when offline), so
/// it runs on a blocking thread, never on the main thread.
#[tauri::command]
async fn check_for_update() -> Result<Option<update_check::UpdateInfo>, String> {
    let res = tauri::async_runtime::spawn_blocking(|| update_check::check(VERSION))
        .await
        .map_err(|e| e.to_string())?;
    match &res {
        Ok(Some(u)) => log::info!("update check: {} available ({})", u.version, u.url),
        Ok(None)    => log::info!("update check: {} is up to date", VERSION),
        Err(e)      => log::info!("update check failed: {}", e),
    }
    res
}

/// Returns the user's home directory as a UTF-8 string, or an empty string if unavailable.
/// Used by JavaScript to shorten displayed paths: /home/user/FOO → ~/FOO.
#[tauri::command]
fn get_home_dir() -> String {
    dirs::home_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

// ── Volume info ───────────────────────────────────────────────────────────────

#[derive(Clone, Serialize)]
struct VolumeInfo {
    ok:          bool,
    label:       String,
    media_type:  String,
    total_bytes: u64,
    free_bytes:  u64,
}

/// Walks up `path` until an existing ancestor is found (for not-yet-created destinations).
fn nearest_existing(path: &str) -> Option<String> {
    let mut p = std::path::PathBuf::from(path);
    for _ in 0..32 {
        if p.exists() { return Some(p.to_string_lossy().into_owned()); }
        if !p.pop() { break; }
    }
    None
}

#[cfg(unix)]
fn vol_space(path: &str) -> Option<(u64, u64)> {
    use std::ffi::CString;
    let cpath = CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut st) } != 0 { return None; }
    Some((
        (st.f_blocks as u64).saturating_mul(st.f_frsize as u64),
        (st.f_bavail as u64).saturating_mul(st.f_frsize as u64),
    ))
}

#[cfg(target_os = "windows")]
fn vol_space(path: &str) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut _free: u64 = 0;
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut _free) } == 0 {
        return None;
    }
    Some((total, avail))
}

#[cfg(not(any(unix, target_os = "windows")))]
fn vol_space(_path: &str) -> Option<(u64, u64)> { None }

#[cfg(target_os = "linux")]
fn lsblk_val(line: &str, field: &str) -> String {
    let key = format!("{}=\"", field);
    if let Some(s) = line.find(&key) {
        let rest = &line[s + key.len()..];
        if let Some(e) = rest.find('"') { return rest[..e].to_string(); }
    }
    String::new()
}

#[cfg(target_os = "linux")]
fn vol_label_type(path: &str) -> (String, String) {
    let Ok(out) = std::process::Command::new("lsblk")
        .args(["-P", "-o", "NAME,MOUNTPOINT,LABEL,ROTA,RM,TRAN,MODEL,PKNAME"])
        .output()
    else { return (String::new(), "Unknown".to_string()); };

    let text  = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();

    // NAME → TRAN and NAME → MODEL maps so partition rows can inherit both
    // values from their parent device row (lsblk leaves them blank on partitions).
    let mut tran_map  = std::collections::HashMap::<String, String>::new();
    let mut model_map = std::collections::HashMap::<String, String>::new();
    for line in &lines {
        let name = lsblk_val(line, "NAME");
        if name.is_empty() { continue; }
        let tran  = lsblk_val(line, "TRAN");
        let model = lsblk_val(line, "MODEL");
        if !tran.is_empty()  { tran_map.insert(name.clone(), tran); }
        if !model.is_empty() { model_map.insert(name, model); }
    }

    let path_p = std::path::Path::new(path);
    let mut best: usize = 0;
    let mut label = String::new();
    let mut mtype = "Unknown".to_string();

    for line in &lines {
        let mp = lsblk_val(line, "MOUNTPOINT");
        if mp.is_empty() { continue; }
        if !path_p.starts_with(std::path::Path::new(&*mp)) { continue; }
        if mp.len() <= best { continue; }
        best  = mp.len();
        label = lsblk_val(line, "LABEL");

        let rota = lsblk_val(line, "ROTA");
        let rm   = lsblk_val(line, "RM");
        let name = lsblk_val(line, "NAME");
        let pk   = lsblk_val(line, "PKNAME");

        let mut tran = lsblk_val(line, "TRAN").to_lowercase();
        if tran.is_empty() && !pk.is_empty() {
            tran = tran_map.get(&pk).cloned().unwrap_or_default().to_lowercase();
        }
        let mut model = lsblk_val(line, "MODEL").to_lowercase();
        if model.is_empty() && !pk.is_empty() {
            model = model_map.get(&pk).cloned().unwrap_or_default().to_lowercase();
        }

        // The kernel ROTA (rotational) flag is unreliable over USB bridges and
        // card readers — they routinely report ROTA=1 even for SSDs and flash
        // media. Transport, device name and the device MODEL string are trusted
        // first; ROTA is only consulted last, for internal drives.
        mtype = if tran == "nvme" || name.starts_with("nvme") || model.contains("nvme") {
            "NVMe".to_string()
        } else if tran == "mmc" || name.starts_with("mmcblk") {
            "SD".to_string()
        } else if model.contains("ssd") {
            "SSD".to_string()
        } else if model.contains("card reader") || model.contains("cardreader")
               || model.contains("sd/mmc")     || model.contains("multi-card")
               || model.contains("multicard")  || model.contains("sd reader") {
            "SD".to_string()
        } else if model.contains("hdd") {
            "HDD".to_string()
        } else if tran == "usb" || rm == "1" {
            if rota == "1" { "HDD".to_string() } else { "Flash".to_string() }
        } else if rota == "1" {
            "HDD".to_string()
        } else {
            "SSD".to_string()
        };
    }
    (label, mtype)
}

#[cfg(target_os = "macos")]
fn vol_label_type(path: &str) -> (String, String) {
    let Ok(out) = std::process::Command::new("diskutil")
        .args(["info", path])
        .output()
    else { return (String::new(), "Unknown".to_string()); };
    let text = String::from_utf8_lossy(&out.stdout);
    let label = text.lines()
        .find(|l| l.contains("Volume Name:"))
        .and_then(|l| l.split(':').nth(1))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let ssd = text.lines().any(|l| l.contains("Solid State:") && l.to_lowercase().contains("yes"));
    let rem = text.lines().any(|l| l.contains("Removable Media:") && l.to_lowercase().contains("removable"));
    let mtype = if rem { "Flash" } else if ssd { "SSD" } else { "HDD" };
    (label, mtype.to_string())
}

/// Returns true if the volume whose root is `root` (null-terminated UTF-16,
/// e.g. `['C',':','\\',0]`) is a solid-state device (no seek penalty).
/// Opens `\\.\X:` and sends IOCTL_STORAGE_QUERY_PROPERTY with
/// StorageDeviceSeekPenaltyProperty (id=7). Falls back to false on any error
/// so the caller can safely default to "HDD".
#[cfg(target_os = "windows")]
fn is_fixed_ssd(root: &[u16]) -> bool {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};

    // Build "\\.\X:" (device path) from the volume root "X:\".
    // We only handle single-letter drive paths (root starts with "X:").
    let root_end = root.iter().position(|&c| c == 0).unwrap_or(root.len());
    if root_end < 2 { return false; }

    // \\.\  prefix in UTF-16
    let mut dev: Vec<u16> = vec![b'\\' as u16, b'\\' as u16, b'.' as u16, b'\\' as u16];
    dev.extend_from_slice(&root[..2]); // "X:"
    dev.push(0);

    // Open the volume device (no read/write access needed for IOCTL).
    let h = unsafe {
        CreateFileW(
            dev.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            0,
        )
    };
    if h == INVALID_HANDLE_VALUE { return false; }

    // Input: STORAGE_PROPERTY_QUERY { PropertyId=7 (SeekPenalty), QueryType=0 (Standard) }
    #[repr(C)] struct Query   { prop: u32, qtype: u32, extra: u8 }
    // Output: DEVICE_SEEK_PENALTY_DESCRIPTOR
    #[repr(C)] struct Penalty { _ver: u32, _sz: u32, incurs: u8 }

    let q     = Query   { prop: 7, qtype: 0, extra: 0 };
    let mut p = Penalty { _ver: 0, _sz: 0, incurs: 1 }; // default incurs=1 (HDD) as safe fallback
    let mut returned = 0u32;

    let ok = unsafe {
        DeviceIoControl(
            h,
            0x002D_1400u32, // IOCTL_STORAGE_QUERY_PROPERTY
            &q     as *const Query    as *const c_void,
            std::mem::size_of::<Query>() as u32,
            &mut p as *mut   Penalty  as *mut   c_void,
            std::mem::size_of::<Penalty>() as u32,
            &mut returned,
            std::ptr::null_mut::<OVERLAPPED>(),
        )
    };
    unsafe { CloseHandle(h) };
    ok != 0 && p.incurs == 0
}

#[cfg(target_os = "windows")]
fn vol_label_type(path: &str) -> (String, String) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
    };
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    let wide: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect();
    let mut root = vec![0u16; 260];
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return (String::new(), "Unknown".to_string());
    }
    let mtype = match unsafe { GetDriveTypeW(root.as_ptr()) } {
        DRIVE_REMOVABLE => "Flash",
        DRIVE_FIXED     => if is_fixed_ssd(&root) { "SSD" } else { "HDD" },
        DRIVE_REMOTE    => "Network",
        DRIVE_CDROM     => "CD-ROM",
        _               => "Unknown",
    };
    let mut lbuf = vec![0u16; 260];
    unsafe {
        GetVolumeInformationW(
            root.as_ptr(), lbuf.as_mut_ptr(), lbuf.len() as u32,
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
            std::ptr::null_mut(), 0,
        );
    }
    let lend  = lbuf.iter().position(|&c| c == 0).unwrap_or(lbuf.len());
    let label = String::from_utf16_lossy(&lbuf[..lend]);
    (label, mtype.to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn vol_label_type(_path: &str) -> (String, String) {
    (String::new(), "Unknown".to_string())
}

// async: runs off the main thread — walking a large card or calling
// lsblk / statvfs on a slow drive must not freeze the UI.
#[tauri::command(async)]
fn get_volume_info(path: String) -> VolumeInfo {
    let none = VolumeInfo { ok: false, label: String::new(), media_type: String::new(), total_bytes: 0, free_bytes: 0 };
    let probe = match nearest_existing(&path) { Some(p) => p, None => return none };
    let (total, free) = match vol_space(&probe) { Some(v) => v, None => return none };
    let (label, media_type) = vol_label_type(&probe);
    VolumeInfo { ok: true, label, media_type, total_bytes: total, free_bytes: free }
}

// async: runs off the main thread — walking a large card or calling
// lsblk / statvfs on a slow drive must not freeze the UI.
#[tauri::command(async)]
fn get_source_size(path: String) -> u64 {
    fn walk(p: &std::path::Path) -> u64 {
        let mut total = 0u64;
        if let Ok(entries) = std::fs::read_dir(p) {
            for entry in entries.flatten() {
                let child = entry.path();
                if child.is_symlink() { continue; }
                if child.is_file() {
                    total += entry.metadata().map(|m| m.len()).unwrap_or(0);
                } else if child.is_dir() {
                    total += walk(&child);
                }
            }
        }
        total
    }
    let p = std::path::Path::new(&path);
    if p.is_symlink() { return 0; }
    if p.is_file() { return p.metadata().map(|m| m.len()).unwrap_or(0); }
    if p.is_dir() { walk(p) } else { 0 }
}

// ── File explorer (left side panel) ───────────────────────────────────────────

/// One mounted volume / drive shown at the root of the explorer tree.
#[derive(Clone, Serialize)]
struct VolumeEntry {
    /// Human-readable name (volume label, falling back to the directory name).
    name:       String,
    /// Absolute path to the volume's mount point.
    path:       String,
    /// Media type from `vol_label_type` — "SSD" / "HDD" / "Flash" / "SD" / etc.
    media_type: String,
}

/// One entry (folder or file) returned by `list_dir`.
#[derive(Clone, Serialize)]
struct DirItem {
    /// Entry name (last path component).
    name: String,
    /// Absolute path to the entry.
    path: String,
    /// `true` for a directory, `false` for a regular file.
    is_dir: bool,
}

/// One destination-status query for `dest_path_status`.
#[derive(Deserialize)]
struct StatusQuery {
    /// The user-typed destination root (must already exist / be mounted).
    root: String,
    /// The fully resolved path (root + resolved template) to check.
    full: String,
}

/// Enumerates the mounted volumes / drives for the explorer tree.
///
/// - **Linux**: the filesystem root `/` plus directory entries under the usual
///   removable-media mount roots (`/media/$USER`, `/run/media/$USER`, `/mnt`).
/// - **macOS**: entries under `/Volumes`.
/// - **Windows**: every drive letter reported by `GetLogicalDrives`.
// async: runs off the main thread — walking a large card or calling
// lsblk / statvfs on a slow drive must not freeze the UI.
#[tauri::command(async)]
fn list_volumes() -> Vec<VolumeEntry> {
    let mut vols: Vec<VolumeEntry> = Vec::new();

    #[cfg(target_os = "linux")]
    {
        {
            let (label, mtype) = vol_label_type("/");
            vols.push(VolumeEntry {
                name: if label.is_empty() { "Filesystem root".to_string() } else { label },
                path: "/".to_string(),
                media_type: mtype,
            });
        }
        let user = std::env::var("USER").unwrap_or_default();
        let mut roots: Vec<String> = Vec::new();
        if !user.is_empty() {
            roots.push(format!("/media/{}", user));
            roots.push(format!("/run/media/{}", user));
        }
        roots.push("/mnt".to_string());
        for root in roots {
            if let Ok(entries) = std::fs::read_dir(&root) {
                for entry in entries.flatten() {
                    if !entry.path().is_dir() { continue; }
                    let p = entry.path().to_string_lossy().into_owned();
                    if vols.iter().any(|v| v.path == p) { continue; }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') { continue; }
                    let (label, mtype) = vol_label_type(&p);
                    vols.push(VolumeEntry {
                        name: if label.is_empty() { name } else { label },
                        path: p,
                        media_type: mtype,
                    });
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = std::fs::read_dir("/Volumes") {
            for entry in entries.flatten() {
                if !entry.path().is_dir() { continue; }
                let p = entry.path().to_string_lossy().into_owned();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') { continue; }
                let (label, mtype) = vol_label_type(&p);
                vols.push(VolumeEntry {
                    name: if label.is_empty() { name } else { label },
                    path: p,
                    media_type: mtype,
                });
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
        let mask = unsafe { GetLogicalDrives() };
        for i in 0..26u32 {
            if mask & (1 << i) == 0 { continue; }
            let letter = (b'A' + i as u8) as char;
            let p = format!("{}:\\", letter);
            let (label, mtype) = vol_label_type(&p);
            let name = if label.is_empty() {
                format!("{}:", letter)
            } else {
                format!("{} ({}:)", label, letter)
            };
            vols.push(VolumeEntry { name, path: p, media_type: mtype });
        }
    }

    vols
}

/// Lists the immediate entries (folders and files) of `path` for lazy tree
/// expansion.
///
/// Dot-entries are excluded. Folders are returned first, then files, each group
/// sorted case-insensitively by name. Symlinks are classified by their target.
#[tauri::command]
fn list_dir(path: String) -> Result<Vec<DirItem>, String> {
    let mut dirs:  Vec<DirItem> = Vec::new();
    let mut files: Vec<DirItem> = Vec::new();
    let entries = std::fs::read_dir(&path).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let ft = match entry.file_type() { Ok(t) => t, Err(_) => continue };
        let is_dir = if ft.is_symlink() { entry.path().is_dir() } else { ft.is_dir() };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') { continue; }
        let item = DirItem { name, path: entry.path().to_string_lossy().into_owned(), is_dir };
        if is_dir { dirs.push(item); } else { files.push(item); }
    }
    dirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    dirs.extend(files);
    Ok(dirs)
}

/// Creates a single new directory at `path`.
///
/// The parent must already exist (`create_dir`, not `create_dir_all`) so that an
/// accidental deep path does not silently create a chain of folders. Errors if
/// the folder already exists.
#[tauri::command]
fn create_folder(path: String) -> Result<(), String> {
    std::fs::create_dir(&path).map_err(|e| e.to_string())
}

/// Refuses changes to files while a copy or a verification runs: the explorer
/// could rename or delete a file the engine is reading or writing.
fn ensure_idle(state: &AppState) -> Result<(), String> {
    if state.copy_running.load(Ordering::SeqCst) || state.verify_running.load(Ordering::SeqCst) {
        return Err("Not while a copy or a verification is running.".into());
    }
    Ok(())
}

/// `path` must be a file or folder inside a volume, never a volume itself.
fn check_not_root(path: &std::path::Path) -> Result<(), String> {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => {}
        _ => return Err("A volume cannot be renamed or deleted.".into()),
    }
    if list_volumes().iter().any(|v| std::path::Path::new(&v.path) == path) {
        return Err("A volume cannot be renamed or deleted.".into());
    }
    Ok(())
}

/// Validates a new file name: not empty, no path separator, not `.` / `..`.
fn check_file_name(name: &str) -> Result<(), String> {
    let bad = name.trim().is_empty() || name == "." || name == ".."
        || name.contains('/') || (cfg!(windows) && name.contains(['\\', ':', '*', '?', '"', '<', '>', '|']))
        || name.contains('\0');
    if bad { Err(format!("\"{}\" is not a valid name.", name)) } else { Ok(()) }
}

/// Renames the file or folder `path` to `new_name`, in the same folder.
/// Returns the new path. Never replaces an existing entry.
#[tauri::command]
fn rename_path(state: State<AppState>, path: String, new_name: String) -> Result<String, String> {
    ensure_idle(&state)?;
    let from = std::path::PathBuf::from(&path);
    check_not_root(&from)?;
    check_file_name(&new_name)?;
    let to = from.parent().ok_or("No parent folder")?.join(&new_name);
    if to == from { return Ok(path); }
    // A different case only is the same file on case-insensitive volumes.
    let same_file = to.to_string_lossy().to_lowercase() == from.to_string_lossy().to_lowercase();
    if !same_file && std::fs::symlink_metadata(&to).is_ok() {
        return Err(format!("\"{}\" already exists.", new_name));
    }
    std::fs::rename(&from, &to).map_err(|e| e.to_string())?;
    log::info!("explorer: renamed {} → {}", from.display(), to.display());
    Ok(to.to_string_lossy().into_owned())
}

/// Moves files or folders to the system trash (restorable).
#[tauri::command]
fn trash_paths(state: State<AppState>, paths: Vec<String>) -> Result<(), String> {
    ensure_idle(&state)?;
    for p in &paths { check_not_root(std::path::Path::new(p))?; }
    trash::delete_all(&paths).map_err(|e| e.to_string())?;
    log::info!("explorer: moved to trash: {}", paths.join(", "));
    Ok(())
}

/// Opens a file with its default application, or a folder in the file manager.
#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let mut cmd = std::process::Command::new("xdg-open");
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = { let mut c = std::process::Command::new("cmd"); c.args(["/C", "start", ""]); c };
    cmd.arg(&path).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Shows `path` selected in the system file manager.
#[tauri::command]
fn reveal_path(path: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return std::process::Command::new("open").args(["-R", &path]).spawn().map(|_| ()).map_err(|e| e.to_string());
    #[cfg(target_os = "windows")]
    return std::process::Command::new("explorer").arg(format!("/select,{}", path))
        .spawn().map(|_| ()).map_err(|e| e.to_string());
    #[cfg(target_os = "linux")]
    {
        // freedesktop FileManager1 (Nautilus, Dolphin, Nemo, Thunar…), else
        // the parent folder.
        let uri = url_from_path(&path);
        let shown = std::process::Command::new("dbus-send")
            .args(["--session", "--print-reply", "--dest=org.freedesktop.FileManager1",
                   "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems",
                   &format!("array:string:{}", uri), "string:"])
            .output().map(|o| o.status.success()).unwrap_or(false);
        if shown { return Ok(()); }
        let parent = std::path::Path::new(&path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        std::process::Command::new("xdg-open").arg(parent).spawn().map(|_| ()).map_err(|e| e.to_string())
    }
}

/// `file://` URI of an absolute path, percent-encoding all but unreserved
/// characters and `/`.
#[cfg(target_os = "linux")]
fn url_from_path(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) { out.push(b as char); }
        else { out.push_str(&format!("%{:02X}", b)); }
    }
    out
}

/// Resolves the status of each resolved destination path for the preview tab.
///
/// For every `{ root, full }` pair returns one of:
/// - `"not_mounted"` — the destination root does not exist (drive unplugged).
/// - `"will_create"` — the root exists but the resolved folder does not yet.
/// - `"empty"`       — the resolved folder exists and contains no entries.
/// - `"non_empty"`   — the resolved folder exists and already contains files.
#[tauri::command]
fn dest_path_status(items: Vec<StatusQuery>) -> Vec<String> {
    items.into_iter().map(|q| {
        if q.root.trim().is_empty() || !std::path::Path::new(&q.root).exists() {
            return "not_mounted".to_string();
        }
        let full = std::path::Path::new(&q.full);
        if !full.exists() {
            return "will_create".to_string();
        }
        match std::fs::read_dir(full) {
            Ok(mut rd) => if rd.next().is_some() { "non_empty".to_string() }
                          else { "empty".to_string() },
            Err(_) => "non_empty".to_string(),
        }
    }).collect()
}

/// Saves the in-app copy log to a timestamped `.txt` file in the logs directory.
///
/// Files are written to `{config_dir}/bartleby/logs/YYYY-MM-DD_HH-MM-SS.txt`:
///   Linux:   `~/.config/bartleby/logs/`
///   macOS:   `~/Library/Application Support/bartleby/logs/`
///   Windows: `%APPDATA%\bartleby\logs\`
///
/// The directory is created automatically if it does not yet exist.
/// Returns the absolute path of the saved file so the JS side can display it.
#[tauri::command]
fn save_log(content: String) -> Result<String, String> {
    let config_dir = dirs::config_dir()
        .ok_or_else(|| "Cannot determine config directory".to_string())?;
    let logs_dir = config_dir.join("bartleby").join("logs");
    std::fs::create_dir_all(&logs_dir)
        .map_err(|e| format!("Cannot create logs directory: {}", e))?;
    let filename = chrono::Local::now()
        .format("%Y-%m-%d_%H-%M-%S.txt")
        .to_string();
    let path = logs_dir.join(&filename);
    std::fs::write(&path, &content)
        .map_err(|e| format!("Cannot write log file: {}", e))?;
    Ok(path.to_string_lossy().to_string())
}

// ── Verifier window commands ──────────────────────────────────────────────────

/// Show (or focus) the verification tool window.
///
/// The window itself is created once, hidden, during `setup()` — see the
/// builder chain in `main()`. Here we only reveal it, which is reliable on
/// every platform (runtime WebView2 window creation deadlocks on Windows).
///
/// The native window theme is applied *after* `show()`: calling `set_theme()`
/// on a hidden WebView2 window crashes the application on Windows.
#[tauri::command]
fn open_verifier_window(app: tauri::AppHandle, state: State<AppState>) -> Result<(), String> {
    let win = app
        .get_webview_window("verifier")
        .ok_or_else(|| "Verification window is not available".to_string())?;
    win.show().map_err(|e| e.to_string())?;
    let _ = win.unminimize();
    win.set_focus().map_err(|e| e.to_string())?;

    let mode = state.settings.lock().unwrap().theme.clone();
    apply_native_theme(&win, &mode);

    // Ask verifier.js to refresh its skin / colour scheme — the theme may have
    // changed in the main window while this window was hidden.
    let _ = win.emit("verifier-shown", ());
    Ok(())
}

/// Parse a checksum or MHL file and return the file list without hashing.
/// Called when a file is loaded so the table populates immediately.
#[tauri::command]
fn parse_verification_file(file_path: String) -> Result<verify_engine::FileListResult, String> {
    verify_engine::parse_file(std::path::PathBuf::from(file_path))
        .map_err(|e| e.to_string())
}

/// Start verifying a checksum or MHL file in a background thread.
/// Progress and results are emitted as `"verify-progress"` / `"verify-done"` /
/// `"verify-error"` events on the verifier window.
#[tauri::command]
fn start_verification(window: tauri::WebviewWindow, state: State<AppState>, file_path: String)
    -> Result<(), String>
{
    if state.verify_running.swap(true, Ordering::SeqCst) {
        return Err("A verification is already running.".into());
    }
    let pc = copy_engine::PauseCancel::new();
    *state.verify_pc.lock().unwrap() = Some(pc.clone());
    verify_engine::run(std::path::PathBuf::from(file_path), window, pc,
                       state.verify_running.clone());
    Ok(())
}

#[tauri::command]
fn pause_verification(window: tauri::WebviewWindow, state: State<AppState>) {
    if let Some(ref pc) = *state.verify_pc.lock().unwrap() {
        pc.pause();
        let _ = window.emit("verify-paused", ());
    }
}

#[tauri::command]
fn resume_verification(window: tauri::WebviewWindow, state: State<AppState>) {
    if let Some(ref pc) = *state.verify_pc.lock().unwrap() {
        pc.resume();
        let _ = window.emit("verify-resumed", ());
    }
}

#[tauri::command]
fn cancel_verification(state: State<AppState>) {
    if let Some(ref pc) = *state.verify_pc.lock().unwrap() {
        pc.cancel();
    }
}

/// Save a verification result as a self-contained HTML report.
#[tauri::command]
fn save_verify_html(
    result:      verify_engine::VerifyResult,
    output_path: String,
) -> Result<(), String> {
    verify_engine::write_html_report(&result, std::path::Path::new(&output_path))
        .map_err(|e| e.to_string())
}

/// Generate a post-verification MHL (`<process>in-place</process>`, generation N+1)
/// for the original MHL that was just verified. Per-file pass/fail is recorded via
/// the hash `action` attribute (`verified` / `failed`).
#[tauri::command]
fn generate_post_verify_mhl(
    verified_mhl: String,
    result:       verify_engine::VerifyResult,
    state:        tauri::State<AppState>,
) -> Result<String, String> {
    let settings = state.settings.lock().unwrap().clone();
    verify_engine::write_post_verify_mhl(
        std::path::Path::new(&verified_mhl),
        &result,
        &settings,
    )
    .map(|p| p.display().to_string())
    .map_err(|e| e.to_string())
}
