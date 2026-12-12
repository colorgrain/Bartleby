//! # Module `settings`
//!
//! Centralises all user-configurable preferences for Bartleby into a single
//! JSON-serialisable struct. This module is the only place where settings are
//! defined, stored, loaded, and persisted.
//!
//! ## Setting lifecycle
//!
//! ```text
//! App startup   →  Settings::load()   reads settings.json (or returns defaults)
//! UI changed    →  settings.save()    rewrites settings.json on disk
//! Copy started  →  settings.clone()   cheap snapshot sent to the copy thread
//! ```
//!
//! ## JSON serialisation with `serde`
//!
//! The `#[derive(Serialize, Deserialize)]` macros from the `serde` crate
//! automatically generate the code to convert this struct to/from JSON.
//! No manual parsing is required.
//!
//! The `#[serde(default)]` attribute on the struct tells Serde: "if a field is
//! absent from the JSON (e.g. because it was added in a newer version of the app),
//! fill it with the value from `Default::default()` instead of returning an error."
//! This ensures **forward compatibility**: a settings file written by an older
//! version of Bartleby loads cleanly in a newer version.
//!
//! ## Configuration file location
//!
//! The `dirs` crate resolves the platform-appropriate config directory:
//!
//! | OS      | Resolved path                                               |
//! |---------|-------------------------------------------------------------|
//! | Linux   | `~/.config/bartleby/settings.json`                          |
//! | macOS   | `~/Library/Application Support/bartleby/settings.json`      |
//! | Windows | `%APPDATA%\bartleby\settings.json`                          |
//!
//! ## Why JSON and not a database?
//!
//! Bartleby has few preferences that change infrequently. A JSON file is
//! sufficient: it is human-readable, can be edited by hand, and requires no
//! additional dependencies. `serde_json::to_string_pretty` produces indented
//! JSON that is easy to inspect in any text editor.
//!
//! ## Thread safety
//!
//! `Settings` is `Clone + Send`, meaning a snapshot can be cheaply copied and
//! sent to any thread (e.g. the copy engine thread in `copy_engine.rs`). The
//! live instance stored in Tauri's app state is protected by a `Mutex<Settings>`
//! in `main.rs`, which ensures only one thread modifies it at a time.


// ── Folder-structure preset ───────────────────────────────────────────────────

/// A named, reusable folder-structure template.
///
/// Referenced from a per-job template by `#name`. The `template` body may itself
/// contain variable tokens (`%date`, `%camera`, …) and other `#preset` references;
/// they are all resolved on the JavaScript side before a copy starts.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FolderPreset {
    /// Identifier used in `#name` references (matched case-insensitively).
    pub name: String,
    /// The template body, e.g. `IMAGE/%date/%cam`.
    pub template: String,
}

/// A user-defined template variable: a name (used as `%name` in templates) and
/// a list of possible values the DIT chooses from per job.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct FolderVar {
    pub name:   String,
    pub values: Vec<String>,
}

/// One sheet of the journal's Excel export.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExcelSheet {
    /// Tab name (made valid and unique at export).
    pub name: String,
    /// `"journal"` (copies grouped by day), `"copies"` (flat list) or `"days"`.
    pub kind: String,
    /// Column ids in order; empty = the kind's defaults.
    pub columns: Vec<String>,
}

/// A user-saved colour theme (Settings → Appearance → "Save as…").
///
/// Only the four base colours are stored; every other CSS token (borders,
/// dimmed text, inputs, hover states…) is derived from them in
/// `src/appearance.js`. Colours are `#rrggbb` strings.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct CustomTheme {
    pub name:   String,
    /// Window background.
    pub bg:     String,
    /// Foreground surfaces: side panels, log panel, cards, dialogs.
    pub fg:     String,
    /// Text colour. Empty in themes saved by the first version, where `fg`
    /// held the text colour — appearance.js migrates those on load.
    pub text:   String,
    pub accent: String,
}

// ── Main struct ───────────────────────────────────────────────────────────────

/// All user-configurable preferences, serialisable to/from JSON.
///
/// ### Rust derive attributes used
///
/// - `#[derive(Debug)]`
///   Allows the struct to be printed in debug messages:
///   `println!("{:?}", settings)` → `Settings { project_title: "", … }`.
///
/// - `#[derive(Clone)]`
///   `settings.clone()` produces an independent copy.
///   Essential for sending a snapshot to the copy thread without transferring
///   ownership of the original. In Rust, moving a value to a thread prevents
///   using it in the original thread. `clone()` avoids this constraint.
///
/// - `#[derive(serde::Serialize)]`
///   Converts this struct to JSON via `serde_json::to_string()`.
///   Each field becomes a JSON key: `"project_title": "My Film"`.
///
/// - `#[derive(serde::Deserialize)]`
///   Constructs this struct from JSON via `serde_json::from_str()`.
///   Each JSON key is mapped to the corresponding field.
///
/// - `#[serde(default)]`
///   Fields absent from the JSON (written by an older version of the app) are
///   filled with `Default::default()` rather than causing a parse error.
///   This is what makes settings files forward-compatible across app versions.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {

    // ── Report header fields ──────────────────────────────────────────────────
    //
    // These strings are written into the header of the generated CSV and PDF reports.
    // All default to an empty string; if the user leaves them blank, they are
    // simply omitted from the report header without causing any error.

    /// Film or project title. Displayed prominently in the PDF report header.
    /// Example: `"Feature_2024"`, `"Nike_Spot30"`.
    pub project_title: String,

    /// Production company or studio name. Displayed top-right in the PDF.
    /// Example: `"Studio Nord"`, `"Freelance DIT"`.
    pub company: String,

    /// Full name of the person responsible for the data transfer.
    /// Typically the DIT (Digital Imaging Technician) or data manager.
    pub contact_name: String,

    /// Contact email address. Displayed in the PDF report header.
    pub email: String,

    /// Contact phone number. Displayed in the PDF report header.
    pub phone: String,

    /// Absolute path to the company logo image file (JPEG or PNG).
    ///
    /// When non-empty and pointing to a valid image file, the logo is rendered
    /// centred in the PDF report header, between the left column (project title)
    /// and the right column (company / contact info). This gives the report a
    /// professional branded appearance for DIT deliverables.
    ///
    /// Supported formats: JPEG (.jpg / .jpeg) and PNG (.png).
    /// Recommended dimensions: any landscape-ratio image up to ~400×150 px.
    /// The logo is scaled to fit a 40 mm × 15 mm bounding box while preserving
    /// the original aspect ratio ("contain" scaling — no cropping, no distortion).
    ///
    /// Empty string "" (the default) means no logo — the header uses the standard
    /// two-column text layout without a central image.
    pub logo_path: String,

    /// Accent colour for PDF/HTML reports, stored as a CSS hex string (e.g. "#1F9EDE").
    ///
    /// Used for the column header row background, footer rule, and decorative rules.
    /// Defaults to the Bartleby blue (#1F9EDE / RGB 0.122, 0.620, 0.871).
    /// Must be a valid 6-digit hex colour with leading "#".
    pub accent_color_1: String,

    /// Page layout of the PDF and HTML reports: `"landscape"` (one column per
    /// value) or `"portrait"` (one column per group, a line per value).
    pub report_layout: String,

    /// Colours of the PDF and HTML reports: `"light"` or `"dark"`.
    pub report_theme: String,

    // ── Active report columns ─────────────────────────────────────────────────
    //
    // Each `bool` controls whether the corresponding column is included in the
    // CSV and PDF report outputs.
    //   `true`  → the column is written to the report
    //   `false` → the column is silently omitted
    //
    // All columns are enabled by default. The user can disable columns that are
    // not relevant to their workflow via the Settings modal (gear button).
    // These are the defaults: a job can have its own set (see `with_columns`).

    /// File name with extension. Example: `"A001C001_240101.mov"`.
    pub col_name: bool,

    /// File extension in uppercase. Example: `"MP4"`, `"CR3"`, `"WAV"`.
    pub col_type: bool,

    /// Human-readable file size. Example: `"2.34 GB"`, `"450 MB"`, `"128 KB"`.
    pub col_size: bool,

    /// Pixel resolution for images and video. Example: `"1920x1080"`.
    /// Empty for audio files and non-media files.
    pub col_resolution: bool,

    /// Normalised codec name. Example: `"H.264"`, `"ProRes 422 HQ"`, `"FLAC"`.
    pub col_codec: bool,

    /// Playback duration as `HH:MM:SS` or `MM:SS`. Empty for still images.
    pub col_duration: bool,

    /// Bit depth per channel. Example: `"10 bit"`, `"16 bit"`.
    pub col_bit_depth: bool,

    /// Chroma subsampling ratio (video only).
    /// Example: `"4:2:0"`, `"4:2:2"`, `"4:4:4"`.
    pub col_chroma: bool,

    /// Gamut (colour primaries). Example: `"BT.709"`, `"S-Gamut3.Cine"`, `"AWG4"`.
    /// The field keeps its historical name so existing settings files still apply.
    pub col_color_space: bool,

    /// Transfer function / log curve. Example: `"BT.709"`, `"PQ"`, `"S-Log3"`, `"LogC4"`.
    pub col_transfer: bool,

    /// Camera model (and external recorder). Example: `"ARRI ALEXA 35"`.
    pub col_camera: bool,

    /// ISO / exposure index recorded by the camera. Example: `"800"`.
    pub col_iso: bool,

    /// White balance recorded by the camera. Example: `"5600K"`.
    pub col_white_balance: bool,

    /// Audio sample rate. Example: `"48 kHz"`, `"96 kHz"`.
    pub col_sample_rate: bool,

    /// Audio codec. Example: `"PCM"`, `"AAC"`.
    pub col_audio_codec: bool,

    /// Audio bit depth. Example: `"24 bit"`.
    pub col_audio_bit_depth: bool,

    /// Audio channels. Example: `"4 ch (4 × mono)"`.
    pub col_audio_channels: bool,

    /// Checksum column, whatever the job's hash algorithm.
    /// The field keeps its historical name so existing settings files still apply.
    pub col_md5: bool,

    // ── Report generation flags ───────────────────────────────────────────────
    //
    // These three booleans correspond to the three checkboxes (.MD5 / .CSV / .PDF)
    // in the options bar. Persisted so the user's preferred combination is restored
    // automatically on the next launch.

    /// Hash algorithm selected for integrity verification and checksum file generation.
    /// Possible values:
    /// - `"none"` — no hashing, copy-only mode (fastest).
    /// - `"md5"`  — MD5 via system crypto library; produces a `.md5` file compatible with `md5sum -c`.
    /// - `"xxh3"` — XXH3-128 via twox-hash; 3×–5× faster than MD5, produces a `.xxh3` file compatible with `xxhsum -c`.
    /// Stored as a string so new algorithms can be added without a breaking schema change.
    pub hash_algo: String,

    /// Generate a `.csv` metadata table report in each destination.
    pub gen_csv: bool,

    /// Generate a `.pdf` visual report with thumbnails and metadata table.
    pub gen_pdf: bool,

    /// Generate a self-contained `.html` report with thumbnails and metadata table.
    pub gen_html: bool,

    /// Generate an ASC MHL v2.0 hash list (`.mhl`) in each destination.
    pub gen_mhl:  bool,

    /// Open each destination directory in the system file manager after a successful
    /// copy. Handled entirely in JavaScript in the `copy-done` event handler.
    /// Uses `xdg-open` on Linux, `open` on macOS, `explorer` on Windows.
    pub open_dest: bool,

    // ── Appearance ────────────────────────────────────────────────────────────

    /// Colour mode. Possible values:
    /// - `"default"` — follow the operating system colour scheme (detected by
    ///   the `is_system_dark_mode` command, because `prefers-color-scheme` is
    ///   unreliable inside WebKitGTK).
    /// - `"light"` / `"dark"` — force the light / dark palette of the active skin.
    /// - `"custom:<name>"` — use the saved `CustomTheme` with that name
    ///   (see `custom_themes`).
    pub theme: String,

    /// Window style — which OS look the app draws for itself. Bartleby's windows
    /// are undecorated (`decorations: false`): the title bar, window buttons and
    /// rounded corners are drawn in HTML by `src/appearance.js`, and this field
    /// picks which style. Each value maps to `src/themes/{skin}.css`:
    /// - `"adwaita"` — GNOME / libadwaita: round grey buttons on the right, neutral greys.
    /// - `"breeze"`  — KDE Plasma / Breeze: chevron buttons, red close on hover.
    /// - `"macos"`   — traffic lights on the left.
    /// - `"windows"` — Windows 11 caption buttons on the right.
    ///
    /// Values from older versions (`linux`, `mint-y-aqua`, `windows11`) are
    /// migrated by `Settings::load()`.
    pub skin: String,

    /// Colour themes saved by the user. Selected by setting `theme` to
    /// `"custom:<name>"`.
    #[serde(default)]
    pub custom_themes: Vec<CustomTheme>,

    /// Size of the whole interface (both windows), as a zoom factor:
    /// 1.0 = 100 %. Settings → Appearance → Interface size.
    pub ui_scale: f64,

    /// Asks GitHub for a newer release at startup (Settings → About).
    pub check_updates: bool,

    /// Version the user chose to skip ("Skip this version"): no banner for it,
    /// one for any later version.
    pub update_skipped: String,

    // ── Folder-structure templates ────────────────────────────────────────────
    //
    // These fields drive the folder-template system: destinations can be built
    // from a template such as `%date/%camera` resolved at copy time. Variables
    // are resolved entirely in JavaScript before `start_copy` is called, so the
    // copy engine itself never sees a token.

    /// strftime format used to resolve the `%date` token. Default: `"%Y-%m-%d"`.
    pub folder_var_date_format: String,

    /// The current shooting (production) day, set manually by the DIT.
    /// Resolves the `%day` token. Empty until the DIT sets it.
    pub folder_shoot_day: String,

    /// User-defined template variables, each with a name and a list of values.
    /// Replaces the old fixed `folder_cameras/types/recorders` fields.
    #[serde(default)]
    pub folder_variables: Vec<FolderVar>,

    /// Named folder-structure presets, callable from a template via `#presetName`.
    pub folder_presets: Vec<FolderPreset>,

    // ── File naming templates ─────────────────────────────────────────────────
    //
    // Optional templates that override the default stem used when naming generated
    // files. Supports the same tokens as folder templates (%date, %day, %project,
    // plus %source for the source folder name and any custom %variable).
    // Resolved in JavaScript at copy time. Empty string = use default behaviour.

    /// Stem template for checksum sidecar files (.md5, .xxh128, .mhl, …).
    /// Example: `"%source_%date"` → `"A001_2026-05-29_20260529_120000Z.md5"`.
    #[serde(default)]
    pub checksum_name_template: String,

    /// Stem template for visual report files (.csv, .pdf, .html).
    /// Example: `"%project_%source"` → `"MyFilm_A001_20260529_120000Z.csv"`.
    #[serde(default)]
    pub report_name_template: String,

    // Legacy fields — kept for forward-compat deserialization of old settings files.
    // No longer written or used by the application.
    #[serde(default)] pub folder_cameras:   Vec<String>,
    #[serde(default)] pub folder_types:     Vec<String>,
    #[serde(default)] pub folder_recorders: Vec<String>,

    // ── Projects (see project.rs) ─────────────────────────────────────────────
    /// Id of the project open at the last exit, offered first at launch.
    /// Empty when Bartleby was used without a project.
    #[serde(default)] pub last_project: String,
    /// Show the project chooser at launch.
    pub project_prompt: bool,
    /// Sheets of the journal's Excel export (see project.rs). Empty = one
    /// "Journal" sheet with the default columns.
    #[serde(default)] pub excel_sheets: Vec<ExcelSheet>,

    // ── Email at the end of a job (email.rs) ──────────────────────────────────
    // Server (global). The password is in the system keyring.
    pub smtp_host:     String,
    pub smtp_port:     u16,
    /// `"starttls"` (port 587), `"tls"` (465) or `"none"`.
    pub smtp_security: String,
    pub smtp_user:     String,
    /// Sender address; empty = `smtp_user`.
    pub email_from:    String,
    // Per project: to whom, what to attach. Which jobs send an email is
    // chosen with the paper planes (job cards, queue), not stored.
    /// Addresses separated by commas.
    pub email_to:              String,
    pub email_attach_checksum: bool,
    pub email_attach_pdf:      bool,
    pub email_attach_csv:      bool,
    pub email_attach_html:     bool,
    /// Attachments above this total (MB) are left out and listed instead.
    pub email_max_mb:          u32,

    // ── DaVinci Resolve (resolve.rs) — per project, last choices ──────────────
    /// Resolve project, as "Folder/Sub/Name"; empty = Resolve's current one.
    pub resolve_project:      String,
    /// Bin path template: `%day`, `%job`, `%source`, `%date`, `%project`.
    pub resolve_bin:          String,
    /// `"new"`, `"none"` or `"existing"` (with `resolve_timeline_name`).
    pub resolve_timeline:     String,
    pub resolve_proxy:        bool,
    /// Render format extension and codec name, as Resolve lists them.
    pub resolve_proxy_ext:    String,
    pub resolve_proxy_codec:  String,
    /// `"hd"` (fits 1920 wide), `"half"`, `"quarter"` or `"source"`.
    pub resolve_proxy_size:   String,
    /// `"edit"` (QuickTime ProRes), `"avid"` (MXF DNxHR + ALE) or `"custom"`.
    pub resolve_proxy_target: String,
    /// Destination root (e.g. the editing drive); empty = `Proxy` inside the
    /// media folder.
    pub resolve_proxy_dest:   String,
    /// Subfolders under the destination: `%day`, `%job`…
    pub resolve_proxy_sub:    String,
    /// Data burn-in preset; empty = none.
    pub resolve_proxy_burn_in: String,
    pub resolve_proxy_ale:    bool,
    /// Also link the proxies to the clips of the Resolve project.
    pub resolve_proxy_link:   bool,
}

// ── Default values ────────────────────────────────────────────────────────────

/// Initial values used in three situations:
///
/// 1. **First launch** — no `settings.json` file exists yet on disk.
/// 2. **Missing fields** — `#[serde(default)]` fills any field absent from an
///    older settings file with the value provided here.
/// 3. **Corrupted file** — if the JSON cannot be parsed, `Settings::load()`
///    falls back to `Settings::default()` and the app starts cleanly.
///
/// ### Design choices
/// - All report columns are `true`: the user sees everything from the start and
///   can disable what they do not need.
/// - All report outputs (`.CSV`, `.PDF`, `.HTML`, `.MHL`) are enabled by default.
/// - `open_dest = false`: avoids opening unexpected file manager windows on copy completion.
/// - Default theme: `"default"` (follow the OS light/dark setting).
/// - Default skin: the style of the running OS (`default_skin()`).
impl Default for Settings {
    fn default() -> Self {
        Self {
            // `String::new()` creates an empty string with no heap allocation.
            // Equivalent to `"".to_string()` but slightly more efficient since
            // no buffer is allocated until the string is actually written to.
            project_title: String::new(),
            company:       String::new(),
            contact_name:  String::new(),
            email:         String::new(),
            phone:         String::new(),
            logo_path:     String::new(), // no logo by default — user must opt in via Settings
            accent_color_1: "#1F9EDE".to_string(), // Bartleby blue — column headers + rules
            report_layout:  "landscape".to_string(),
            report_theme:   "light".to_string(),

            // All metadata columns enabled — show everything by default.
            col_name:        true,
            col_type:        true,
            col_size:        true,
            col_resolution:  true,
            col_codec:       true,
            col_duration:    true,
            col_bit_depth:   true,
            col_chroma:      true,
            col_color_space: true,
            col_transfer:    true,
            col_camera:      true,
            col_iso:         true,
            col_white_balance: true,
            col_sample_rate: true,
            col_audio_codec: true,
            col_audio_bit_depth: true,
            col_audio_channels: true,
            col_md5:         true,

            hash_algo: "md5".to_string(), // MD5 by default — universal and fast enough
            gen_csv:   true,
            gen_pdf:   true,
            gen_html:  true,
            gen_mhl:   true,
            open_dest: false,  // opt-in — avoids unexpected file manager windows

            theme: "default".to_string(), // follow the OS light/dark setting

            // Default window style: the style of the OS the app runs on.
            skin: default_skin().to_string(),
            custom_themes: Vec::new(),
            ui_scale: 1.0,
            check_updates: true,
            update_skipped: String::new(),

            // Folder-structure templates — empty/neutral defaults; opt-in feature.
            folder_var_date_format: "%Y-%m-%d".to_string(),
            folder_shoot_day:       String::new(),
            last_project:           String::new(),
            project_prompt:         true,
            excel_sheets:           Vec::new(),
            smtp_host:              String::new(),
            smtp_port:              587,
            smtp_security:          "starttls".into(),
            smtp_user:              String::new(),
            email_from:             String::new(),
            email_to:               String::new(),
            email_attach_checksum:  true,
            email_attach_pdf:       true,
            email_attach_csv:       true,
            email_attach_html:      false,
            email_max_mb:           20,
            resolve_project:        String::new(),
            resolve_bin:            "%day/%job".into(),
            resolve_timeline:       "new".into(),
            resolve_proxy:          false,
            resolve_proxy_ext:      "mov".into(),
            resolve_proxy_codec:    "ProRes422Proxy".into(),
            resolve_proxy_size:     "hd".into(),
            resolve_proxy_target:   "edit".into(),
            resolve_proxy_dest:     String::new(),
            resolve_proxy_sub:      "%day/%job".into(),
            resolve_proxy_burn_in:  String::new(),
            resolve_proxy_ale:      false,
            resolve_proxy_link:     false,
            folder_variables:       Vec::new(),
            folder_presets:         Vec::new(),
            checksum_name_template: String::new(),
            report_name_template:   String::new(),

            folder_cameras:         Vec::new(),
            folder_types:           Vec::new(),
            folder_recorders:       Vec::new(),
        }
    }
}

// ── Configuration file path ───────────────────────────────────────────────────

/// Returns the absolute path to `settings.json` for the current platform.
///
/// Uses `dirs::config_dir()` from the `dirs` crate, which queries the native OS API:
/// - **Linux**   — `$XDG_CONFIG_HOME` if set, otherwise `~/.config`.
/// - **macOS**   — `NSSearchPathForDirectoriesInDomains` (Foundation framework).
/// - **Windows** — the `%APPDATA%` environment variable.
///
/// The `bartleby` subdirectory is appended to isolate Bartleby's files from
/// other applications sharing the same config directory.
///
/// ### Fallback
/// If `dirs::config_dir()` returns `None` (extremely rare — requires the OS to
/// report no config directory), the path falls back to `"./settings.json"` in
/// the current working directory.
///
/// ### Private visibility
/// This function is `fn` (not `pub fn`): it is only used by `save()` and `load()`
/// within this module. In Rust, the default visibility is private (module-local).
/// Marking it private prevents other modules from accidentally depending on the
/// file path implementation detail.
fn config_path() -> std::path::PathBuf {
    dirs::config_dir()
        // `unwrap_or_else` : if config_dir() returns None, call the closure to
        // produce a fallback value. Preferred over `unwrap_or(PathBuf::from("."))`
        // because the fallback PathBuf is only constructed if actually needed
        // (lazy evaluation), saving a small allocation in the common happy path.
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("bartleby")       // app-specific subdirectory
        .join("settings.json")  // filename
}

// ── Methods ───────────────────────────────────────────────────────────────────

impl Settings {
    /// Serialises the current settings to `settings.json` on disk.
    ///
    /// ### Silent error handling
    /// All I/O errors are silently discarded with `let _ = …`.
    /// A save failure is non-critical: at worst, the user's last changes are not
    /// persisted and will be lost on the next launch. `let _ = expr` is the
    /// idiomatic Rust way to intentionally discard a `Result` — without it the
    /// compiler emits an "unused Result that must be used" warning.
    ///
    /// ### Why `create_dir_all`?
    /// On first launch, `~/.config/bartleby/` does not yet exist.
    /// `create_dir_all` creates all missing path components in one call
    /// (equivalent to `mkdir -p` on the command line). It is idempotent:
    /// calling it on an already-existing directory is a no-op (returns Ok).
    pub fn save(&self) -> Result<(), String> {
        let path = config_path();

        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
        }

        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        // Atomic write: write to a sibling .tmp file first, then rename.
        // rename() is atomic on the same filesystem (POSIX guarantee), so a
        // crash or power loss mid-write can never leave settings.json truncated
        // or empty — the old file stays intact until the rename succeeds.
        let tmp = path.with_extension("tmp");
        if let Err(e) = std::fs::write(&tmp, &json) {
            log::warn!("Settings save failed (write temp): {}", e);
            return Err(format!("cannot write settings: {}", e));
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            log::warn!("Settings save failed (rename): {}", e);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("cannot write settings: {}", e));
        }
        Ok(())
    }

    /// Loads settings from `settings.json`, returning `Settings::default()` on
    /// any failure (file absent, unreadable, or containing invalid JSON).
    ///
    /// ### Functional chain explained step by step
    ///
    /// ```text
    /// read_to_string(&path)                 // attempt to read the entire file
    ///   → Ok(String) or Err(io::Error)
    ///
    ///   .ok()                               // discard the error type
    ///   → Some(String) or None (on any I/O error, including file-not-found)
    ///
    ///   .and_then(|s| from_str(&s).ok())    // attempt to parse the JSON string
    ///   → Some(Settings) or None (if JSON is malformed)
    ///
    ///   .unwrap_or_default()                // None → Settings::default()
    ///   → Settings (always a valid, usable value)
    /// ```
    ///
    /// ### Why `.ok()` instead of `?` or `.unwrap()`?
    ///
    /// - `?` would propagate the error to the caller. But `load()` is called at
    ///   app startup, where the only sensible response to a missing or unreadable
    ///   file is to use defaults — not to crash or surface an error to the user.
    /// - `.unwrap()` would panic on first launch (no settings file exists yet).
    ///   That is a bug: first launch must work without any pre-existing config.
    /// - `.ok()` converts `Result<T, E>` to `Option<T>`, silently dropping the
    ///   error variant. Combined with `.unwrap_or_default()`, this provides a
    ///   clean, always-succeeds loading path with no possibility of panic.
    ///
    /// ### Interaction with `#[serde(default)]`
    /// If the JSON is valid but incomplete (e.g. a file from an older Bartleby
    /// version that did not have the `skin` field), `serde_json::from_str` still
    /// succeeds: missing fields are filled with their `Default` values. All other
    /// settings the user had configured are preserved.
    pub fn load() -> Self {
        let path = config_path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Settings::default(); // first launch: no file yet
        };
        match serde_json::from_str::<Settings>(&text) {
            Ok(mut st) => { st.skin = migrate_skin(&st.skin).to_string(); st }
            Err(e) => {
                // The next save would overwrite the user's settings (contact,
                // company, custom themes…) with defaults: keep a copy first.
                let backup = path.with_extension(format!(
                    "json.corrupt-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
                let _ = std::fs::copy(&path, &backup);
                log::error!("settings.json unreadable ({}); defaults used, copy kept at {}",
                            e, backup.display());
                Settings::default()
            }
        }
    }

    /// These settings with the report columns of one job. `columns` maps
    /// `col_*` field names to their state; any other key is ignored, and
    /// columns it does not mention keep their default.
    pub fn with_columns(self, columns: &std::collections::HashMap<String, bool>) -> Self {
        let Ok(mut json) = serde_json::to_value(&self) else { return self; };
        for (key, on) in columns {
            if key.starts_with("col_") && json.get(key).is_some_and(|v| v.is_boolean()) {
                json[key] = (*on).into();
            }
        }
        serde_json::from_value(json).unwrap_or(self)
    }

    /// Portrait reports: one column per group, a line per value.
    pub fn report_portrait(&self) -> bool { self.report_layout == "portrait" }

    /// Dark reports.
    pub fn report_dark(&self) -> bool { self.report_theme == "dark" }

    /// Folder holding settings.json and bartleby.log.
    pub fn config_dir() -> std::path::PathBuf {
        config_path().parent().map(|p| p.to_path_buf()).unwrap_or_else(|| ".".into())
    }
}

/// Window style matching the running OS — on Linux, the desktop environment
/// (`XDG_CURRENT_DESKTOP` containing "KDE" → Breeze, anything else → libadwaita).
pub fn default_skin() -> &'static str {
    if cfg!(target_os = "macos") { return "macos"; }
    if cfg!(target_os = "windows") { return "windows"; }
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    linux_skin_for_desktop(&desktop)
}

fn linux_skin_for_desktop(desktop: &str) -> &'static str {
    if desktop.to_uppercase().contains("KDE") { "breeze" } else { "adwaita" }
}

/// Maps skin names from older versions to the current window styles.
/// The old generic Linux styles follow the desktop environment.
pub fn migrate_skin(skin: &str) -> &'static str {
    match skin {
        "adwaita"                  => "adwaita",
        "breeze"                   => "breeze",
        "macos"                    => "macos",
        "windows" | "windows11"    => "windows",
        _                          => default_skin(), // "linux", "mint-y-aqua", empty…
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_old_skin_names() {
        assert_eq!(migrate_skin("mint-y-aqua"), default_skin());
        assert_eq!(migrate_skin("linux"),       default_skin());
        assert_eq!(migrate_skin("adwaita"),     "adwaita");
        assert_eq!(migrate_skin("breeze"),      "breeze");
        assert_eq!(migrate_skin("windows11"),   "windows");
        assert_eq!(migrate_skin("macos"),       "macos");
        assert_eq!(migrate_skin(""),            default_skin());
    }

    #[test]
    fn old_settings_without_custom_themes_still_parse() {
        let st: Settings = serde_json::from_str(r#"{"theme":"dark","skin":"adwaita"}"#).unwrap();
        assert_eq!(st.theme, "dark");
        assert!(st.custom_themes.is_empty());
    }

    #[test]
    fn job_columns_override_the_defaults_only() {
        let base = Settings { company: "Studio".into(), col_iso: false, ..Settings::default() };
        let cols = std::collections::HashMap::from([
            ("col_codec".to_string(), false),
            ("col_iso".to_string(), true),
            ("col_unknown".to_string(), false),
            ("gen_pdf".to_string(), false),
        ]);
        let s = base.with_columns(&cols);
        assert!(!s.col_codec && s.col_iso && s.col_name && s.gen_pdf);
        assert_eq!(s.company, "Studio");
    }

    #[test]
    fn linux_desktop_picks_style() {
        assert_eq!(linux_skin_for_desktop("KDE"),           "breeze");
        assert_eq!(linux_skin_for_desktop("ubuntu:GNOME"),  "adwaita");
        assert_eq!(linux_skin_for_desktop("X-Cinnamon"),    "adwaita");
    }

    #[test]
    fn custom_theme_without_text_still_parses() {
        let t: CustomTheme = serde_json::from_str(r##"{"name":"a","bg":"#000000","fg":"#ffffff","accent":"#ff0000"}"##).unwrap();
        assert_eq!(t.text, "");
    }
}
