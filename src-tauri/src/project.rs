//! Projects: one per film, each with its own settings and a journal of every
//! copy made for it.
//!
//! ```text
//! {config dir}/projects/{id}/project.json    name, dates, project-scoped settings
//! {config dir}/projects/{id}/journal.jsonl   one line per job, append-only
//! ```
//!
//! A project holds its own value of the settings that belong to a film
//! (`is_project_key`: report header, shooting day, variables, presets, report
//! defaults…). While a project is open, those values replace the global ones in
//! `AppState::settings`, and `settings.json` keeps the global ones
//! (see `save_settings` in main.rs). Appearance and app behaviour stay global.
//!
//! The journal is JSON Lines rather than a database: a few thousand lines per
//! film, readable in any text editor, and a line is written and flushed in one
//! go, so a crash can at worst leave a torn last line, which is skipped.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::settings::Settings;

const PROJECT_FILE: &str = "project.json";
const JOURNAL_FILE: &str = "journal.jsonl";

/// Settings that belong to a film, besides every `col_*` report column.
const PROJECT_KEYS: &[&str] = &[
    "project_title", "company", "contact_name", "email", "phone", "logo_path",
    "accent_color_1", "report_layout", "report_theme",
    "hash_algo", "gen_csv", "gen_pdf", "gen_html", "gen_mhl",
    "folder_var_date_format", "folder_shoot_day", "folder_variables", "folder_presets",
    "checksum_name_template", "report_name_template",
    "folder_cameras", "folder_types", "folder_recorders",
    "excel_sheets",
    "email_to", "email_attach_checksum", "email_attach_pdf",
    "email_attach_csv", "email_attach_html", "email_max_mb",
    "resolve_project", "resolve_bin", "resolve_timeline", "resolve_proxy", "resolve_proxy_ext",
    "resolve_proxy_codec", "resolve_proxy_size", "resolve_proxy_target", "resolve_proxy_dest",
    "resolve_proxy_sub", "resolve_proxy_burn_in", "resolve_proxy_ale", "resolve_proxy_link",
];

pub fn is_project_key(key: &str) -> bool {
    key.starts_with("col_") || PROJECT_KEYS.contains(&key)
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Project {
    pub name: String,
    /// Local time, `YYYY-MM-DDTHH:MM:SS`.
    pub created: String,
    pub last_opened: String,
    /// The project's value of each project-scoped setting.
    pub fields: Map<String, Value>,
}

/// One job, as written in the journal.
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct JobRecord {
    /// Shooting day (`%day`) when the job started, e.g. `"J13"`.
    pub day: String,
    /// Local time, `YYYY-MM-DDTHH:MM:SS`.
    pub started_at: String,
    pub finished_at: String,
    /// Job name, or the source folder name.
    pub label: String,
    pub source: String,
    pub destinations: Vec<String>,
    /// Camera given on the job (`%camera`), else the models in the metadata.
    pub camera: String,
    /// Reel names found in the clips' metadata (ARRI), e.g. `"DW0001_1I7H"`.
    pub reel: String,
    pub files: u64,
    pub bytes: u64,
    pub clips: Option<u64>,
    pub footage_secs: Option<u64>,
    /// `"md5"`, `"xxh128"`… or `"none"`.
    pub hash_algo: String,
    /// `"ok"`, `"errors"`, `"cancelled"` or `"failed"`.
    pub status: String,
    pub errors: u64,
    pub summary: String,
    pub location: String,
    pub note: String,
}

/// One line of the project list shown at launch.
#[derive(Serialize, Clone, Debug)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub last_opened: String,
    pub day: String,
    pub jobs: usize,
}

/// Totals of one shooting day (Summary sheet, project window).
#[derive(Serialize, Clone, Default, Debug, PartialEq)]
pub struct DaySummary {
    pub day: String,
    /// Calendar dates of the day's jobs, first one first (`YYYY-MM-DD`).
    pub dates: Vec<String>,
    /// Jobs that ended without error.
    pub cards: u64,
    pub jobs: u64,
    pub files: u64,
    pub bytes: u64,
    pub clips: u64,
    pub footage_secs: u64,
    pub cameras: Vec<String>,
    /// Shooting locations given on the day's jobs, first one first.
    pub locations: Vec<String>,
    /// Jobs with errors, cancelled or failed.
    pub issues: u64,
}

pub fn now_local() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn projects_dir() -> PathBuf {
    Settings::config_dir().join("projects")
}

pub fn project_dir(id: &str) -> Result<PathBuf, String> {
    // An id is a folder name made by `make_id`: refuse anything that could
    // leave the projects folder.
    if id.is_empty() || id.contains(['/', '\\']) || id == "." || id == ".." {
        return Err(format!("invalid project id {:?}", id));
    }
    Ok(projects_dir().join(id))
}

/// Folder name for a new project: its name without the characters file
/// systems refuse, made unique with " (2)", " (3)"…
fn make_id(name: &str, root: &Path) -> String {
    let clean: String = name.chars()
        .map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    let clean = clean.trim().trim_matches('.').trim().to_string();
    let base = if clean.is_empty() { "Project".to_string() } else { clean };
    let mut id = base.clone();
    let mut n = 2;
    while root.join(&id).exists() {
        id = format!("{} ({})", base, n);
        n += 1;
    }
    id
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {}", tmp.display(), e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot write {}: {}", path.display(), e)
    })
}

pub fn load(id: &str) -> Result<Project, String> {
    let path = project_dir(id)?.join(PROJECT_FILE);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    serde_json::from_str(&text).map_err(|e| format!("{} is unreadable: {}", path.display(), e))
}

pub fn save(id: &str, project: &Project) -> Result<(), String> {
    let dir = project_dir(id)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    let json = serde_json::to_string_pretty(project).map_err(|e| e.to_string())?;
    write_atomic(&dir.join(PROJECT_FILE), &json)
}

/// Creates a project whose settings start from `base` (the global ones), with
/// the report title set to the project name and no shooting day yet.
pub fn create(name: &str, base: &Settings) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() { return Err("Please give the project a name.".into()); }
    let root = projects_dir();
    std::fs::create_dir_all(&root).map_err(|e| format!("cannot create {}: {}", root.display(), e))?;
    let id = make_id(name, &root);
    let mut fields = extract_fields(base);
    fields.insert("project_title".into(), Value::String(name.to_string()));
    fields.insert("folder_shoot_day".into(), Value::String(String::new()));
    let now = now_local();
    save(&id, &Project { name: name.to_string(), created: now.clone(), last_opened: now, fields })?;
    Ok(id)
}

/// Every project, most recently opened first.
pub fn list() -> Vec<ProjectSummary> {
    let Ok(entries) = std::fs::read_dir(projects_dir()) else { return Vec::new(); };
    let mut out: Vec<ProjectSummary> = entries.flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().to_string();
            let p = load(&id).ok()?;
            let day = p.fields.get("folder_shoot_day").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let jobs = read_journal(&e.path()).len();
            Some(ProjectSummary { id, name: p.name, last_opened: p.last_opened, day, jobs })
        })
        .collect();
    out.sort_by(|a, b| b.last_opened.cmp(&a.last_opened));
    out
}

/// The project-scoped settings of `s`.
pub fn extract_fields(s: &Settings) -> Map<String, Value> {
    match serde_json::to_value(s) {
        Ok(Value::Object(m)) => m.into_iter().filter(|(k, _)| is_project_key(k)).collect(),
        _ => Map::new(),
    }
}

/// `s` with the project-scoped settings taken from `fields`. A value of the
/// wrong type (hand-edited file, older version) is ignored, not fatal.
pub fn overlay(s: &Settings, fields: &Map<String, Value>) -> Settings {
    let Ok(mut json) = serde_json::to_value(s) else { return s.clone(); };
    for (k, v) in fields {
        if !is_project_key(k) || json.get(k).is_none() { continue; }
        let old = json[k].clone();
        json[k] = v.clone();
        if serde_json::from_value::<Settings>(json.clone()).is_err() {
            log::warn!("project setting {} ignored: wrong type", k);
            json[k] = old;
        }
    }
    serde_json::from_value(json).unwrap_or_else(|_| s.clone())
}

// ── Journal ───────────────────────────────────────────────────────────────────

pub fn append_record(dir: &Path, rec: &JobRecord) -> Result<(), String> {
    let path = dir.join(JOURNAL_FILE);
    let mut line = serde_json::to_string(rec).map_err(|e| e.to_string())?;
    line.push('\n');
    // A line torn by a crash has no newline: start on a fresh line, or this
    // record would be glued to it and lost too.
    if !ends_with_newline(&path) { line.insert(0, '\n'); }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)
        .map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
    f.write_all(line.as_bytes()).and_then(|_| f.sync_all())
        .map_err(|e| format!("cannot write {}: {}", path.display(), e))
}

/// True for a missing or empty file, or one whose last byte is a newline.
fn ends_with_newline(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return true; };
    if f.metadata().map(|m| m.len() == 0).unwrap_or(true) { return true; }
    let mut b = [0u8; 1];
    f.seek(SeekFrom::End(-1)).and_then(|_| f.read_exact(&mut b)).map(|_| b[0] == b'\n').unwrap_or(true)
}

/// Every record, in the order written. Unreadable lines are skipped.
pub fn read_journal(dir: &Path) -> Vec<JobRecord> {
    let Ok(text) = std::fs::read_to_string(dir.join(JOURNAL_FILE)) else { return Vec::new(); };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn date_of(ts: &str) -> String { ts.get(..10).unwrap_or("").to_string() }

/// Totals per shooting day, in the order the days were first used.
pub fn day_summaries(records: &[JobRecord]) -> Vec<DaySummary> {
    let mut days: Vec<DaySummary> = Vec::new();
    for r in records {
        let i = match days.iter().position(|d| d.day == r.day) {
            Some(i) => i,
            None => { days.push(DaySummary { day: r.day.clone(), ..Default::default() }); days.len() - 1 }
        };
        let d = &mut days[i];
        let date = date_of(&r.started_at);
        if !date.is_empty() && !d.dates.contains(&date) { d.dates.push(date); }
        d.jobs += 1;
        if r.status == "ok" { d.cards += 1; } else { d.issues += 1; }
        d.files += r.files;
        d.bytes += r.bytes;
        d.clips += r.clips.unwrap_or(0);
        d.footage_secs += r.footage_secs.unwrap_or(0);
        for cam in r.camera.split(", ").filter(|c| !c.is_empty()) {
            if !d.cameras.iter().any(|c| c == cam) { d.cameras.push(cam.to_string()); }
        }
        let loc = r.location.trim();
        if !loc.is_empty() && !d.locations.iter().any(|l| l == loc) { d.locations.push(loc.to_string()); }
    }
    days
}

/// The day after `day`: its trailing number plus one, same padding
/// (`"J09"` → `"J10"`, `"Day 9"` → `"Day 10"`). `None` without a number.
pub fn next_day(day: &str) -> Option<String> {
    let digits = day.chars().rev().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 { return None; }
    let (head, num) = day.split_at(day.len() - digits);
    let n: u64 = num.parse().ok()?;
    Some(format!("{}{:0width$}", head, n + 1, width = digits))
}

/// Shooting day to offer when the project opens: the next one when the
/// current day already has copies from an earlier date (a night shoot that
/// passes midnight stays on its day until the DIT says otherwise).
pub fn suggested_day(current: &str, records: &[JobRecord], today: &str) -> String {
    let last_date = records.iter().rev()
        .find(|r| r.day == current)
        .map(|r| date_of(&r.started_at));
    match last_date {
        Some(d) if !d.is_empty() && d.as_str() < today => next_day(current).unwrap_or_else(|| current.to_string()),
        _ => current.to_string(),
    }
}

// ── Excel export ──────────────────────────────────────────────────────────────
//
// The workbook is a list of sheets (`Settings::excel_sheets`, project-scoped);
// an empty list means one sheet, "Journal" (copies grouped by day). Each sheet
// has a kind and its columns, in order:
//   journal — one row per copy, grouped by shooting day: a title row per day,
//             the day's copies (an outline group, collapsible), a subtotal
//             row; the film's total at the end.
//   copies  — one row per copy, no grouping, with filters.
//   days    — one row per shooting day, then the film's total.
// The columns come from two catalogues, `COPY_COLS` (journal, copies) and
// `DAY_COLS` (days); an empty column list means the kind's defaults. The
// Excel window (main.js) is built from `sheet_kinds()`, so a new column is
// one `col(…)` entry plus one arm in `copy_cell` (and `copy_total`) or
// `day_cell` (and `day_total`).

pub use crate::settings::ExcelSheet;

/// One column a sheet can have.
#[derive(Serialize, Clone, Copy, Debug)]
pub struct ColDef {
    pub id: &'static str,
    pub title: &'static str,
    #[serde(skip)]
    pub width: f64,
    /// Part of the default layout.
    pub default: bool,
}

const fn col(id: &'static str, title: &'static str, width: f64, default: bool) -> ColDef {
    ColDef { id, title, width, default }
}

/// Columns of a row per shooting day.
pub const DAY_COLS: &[ColDef] = &[
    col("shoot_day",  "Shooting day",  12.0, true),
    col("date",       "Date",          12.0, true),
    col("copy_dates", "Copy dates",    24.0, false),
    col("cards",      "Cards",          8.0, true),
    col("jobs",       "Jobs",           8.0, false),
    col("files",      "Files",         10.0, true),
    col("size",       "Size (GB)",     11.0, true),
    col("clips",      "Clips",          8.0, true),
    col("footage",    "Footage",       11.0, true),
    col("cameras",    "Cameras",       30.0, true),
    col("location",   "Location",      24.0, true),
    col("issues",     "Issues",         8.0, true),
];

/// Columns of a row per copy (job).
pub const COPY_COLS: &[ColDef] = &[
    col("shoot_day",    "Shooting day", 12.0, true),
    col("copy_date",    "Copy date",    11.0, true),
    col("weekday",      "Weekday",      11.0, false),
    col("start",        "Start",         9.0, true),
    col("end",          "End",           9.0, true),
    col("copy_time",    "Copy time",    10.0, true),
    col("job",          "Job",          18.0, true),
    col("reel",         "Reel",         16.0, true),
    col("camera",       "Camera",       18.0, true),
    col("source",       "Source",       36.0, true),
    col("destinations", "Destinations", 48.0, true),
    col("files",        "Files",         8.0, true),
    col("clips",        "Clips",         7.0, true),
    col("footage",      "Footage",      10.0, true),
    col("size",         "Size (GB)",    10.0, true),
    col("check",        "Check",         9.0, true),
    col("status",       "Status",       10.0, true),
    col("errors",       "Errors",        8.0, false),
    col("location",     "Location",     16.0, true),
    col("note",         "Note",         30.0, true),
    col("result",       "Result",       44.0, true),
];

/// The kinds of sheet, for the Excel window.
#[derive(Serialize, Clone, Debug)]
pub struct SheetKind {
    pub kind: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub columns: &'static [ColDef],
    pub defaults: Vec<&'static str>,
}

pub const KINDS: &[&str] = &["journal", "copies", "days"];

fn kind_columns(kind: &str) -> &'static [ColDef] {
    if kind == "days" { DAY_COLS } else { COPY_COLS }
}

/// Default columns of a kind. In "journal" the day is the group title, so it
/// is not repeated on each row.
pub fn default_ids(kind: &str) -> Vec<&'static str> {
    kind_columns(kind).iter()
        .filter(|c| c.default && !(kind == "journal" && c.id == "shoot_day"))
        .map(|c| c.id)
        .collect()
}

pub fn sheet_kinds() -> Vec<SheetKind> {
    let info = |kind: &'static str, title, description| SheetKind {
        kind, title, description, columns: kind_columns(kind), defaults: default_ids(kind),
    };
    vec![
        info("journal", "Copies by day", "One row per copy, grouped by shooting day, with a subtotal per day and the film's total."),
        info("copies",  "List of copies", "One row per copy, no grouping, with filters: to sort or filter the whole film."),
        info("days",    "Days", "One row per shooting day, with the film's total."),
    ]
}

/// The sheets to write: those set for the project (unknown kinds dropped),
/// or the default "Journal" sheet.
pub fn resolve_sheets(sheets: &[ExcelSheet]) -> Vec<ExcelSheet> {
    let out: Vec<ExcelSheet> = sheets.iter().filter(|s| KINDS.contains(&s.kind.as_str())).cloned().collect();
    if out.is_empty() {
        return vec![ExcelSheet { name: "Journal".into(), kind: "journal".into(), columns: Vec::new() }];
    }
    out
}

/// The columns to write: `chosen` in its order (unknown ids and repeats
/// dropped), or the kind's defaults when nothing valid is chosen.
pub fn resolve_cols(kind: &str, chosen: &[String]) -> Vec<&'static ColDef> {
    let defs = kind_columns(kind);
    let mut out: Vec<&ColDef> = Vec::new();
    for id in chosen {
        if let Some(c) = defs.iter().find(|c| c.id == id) {
            if !out.iter().any(|o| o.id == c.id) { out.push(c); }
        }
    }
    if out.is_empty() {
        out = default_ids(kind).iter().filter_map(|id| defs.iter().find(|c| c.id == *id)).collect();
    }
    out
}

/// A sheet name Excel accepts (≤ 31 characters, none of `[]:*?/\`), unique in
/// `taken`.
fn sheet_name(name: &str, kind: &str, taken: &[String]) -> String {
    let clean: String = name.chars().filter(|c| !"[]:*?/\\".contains(*c) && !c.is_control()).collect();
    let clean = clean.trim().trim_matches('\'').trim();
    let base = if clean.is_empty() {
        sheet_kinds().into_iter().find(|k| k.kind == kind).map(|k| k.title).unwrap_or("Sheet").to_string()
    } else { clean.to_string() };
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let mut out = cut(&base, 31);
    let mut n = 2;
    while taken.iter().any(|t| t.eq_ignore_ascii_case(&out)) {
        let suffix = format!(" ({})", n);
        out = format!("{}{}", cut(&base, 31 - suffix.chars().count()), suffix);
        n += 1;
    }
    out
}

/// A cell, before formatting.
enum Cell {
    Text(String),
    /// Wrapped text (long or multi-line).
    Wrap(String),
    Int(u64),
    Gb(u64),
    Date(String),
    Time(String),
    /// A duration in seconds, shown `[h]:mm:ss`.
    Span(Option<u64>),
    Blank,
}

fn day_cell(id: &str, d: &DaySummary) -> Cell {
    match id {
        "shoot_day"  => Cell::Text(d.day.clone()),
        "date"       => Cell::Date(d.dates.first().cloned().unwrap_or_default()),
        "copy_dates" => Cell::Wrap(d.dates.join(", ")),
        "cards"      => Cell::Int(d.cards),
        "jobs"       => Cell::Int(d.jobs),
        "files"      => Cell::Int(d.files),
        "size"       => Cell::Gb(d.bytes),
        "clips"      => Cell::Int(d.clips),
        "footage"    => Cell::Span(Some(d.footage_secs)),
        "cameras"    => Cell::Wrap(d.cameras.join(", ")),
        "location"   => Cell::Wrap(d.locations.join(", ")),
        "issues"     => Cell::Int(d.issues),
        _            => Cell::Blank,
    }
}

/// Total row of a "days" sheet (its label is placed by `write_total`).
fn day_total(id: &str, days: &[DaySummary]) -> Cell {
    let sum = |f: fn(&DaySummary) -> u64| days.iter().map(f).sum::<u64>();
    match id {
        "shoot_day" => Cell::Text(format!("{} day(s)", days.len())),
        "cards"   => Cell::Int(sum(|d| d.cards)),
        "jobs"    => Cell::Int(sum(|d| d.jobs)),
        "files"   => Cell::Int(sum(|d| d.files)),
        "size"    => Cell::Gb(sum(|d| d.bytes)),
        "clips"   => Cell::Int(sum(|d| d.clips)),
        "footage" => Cell::Span(Some(sum(|d| d.footage_secs))),
        "issues"  => Cell::Int(sum(|d| d.issues)),
        _         => Cell::Blank,
    }
}

fn weekday(date: &str) -> String {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|d| d.format("%A").to_string())
        .unwrap_or_default()
}

fn copy_cell(id: &str, r: &JobRecord) -> Cell {
    match id {
        "shoot_day"    => Cell::Text(r.day.clone()),
        "copy_date"    => Cell::Date(date_of(&r.started_at)),
        "weekday"      => Cell::Text(weekday(&date_of(&r.started_at))),
        "start"        => Cell::Time(r.started_at.clone()),
        "end"          => Cell::Time(r.finished_at.clone()),
        "copy_time"    => Cell::Span(secs_between(&r.started_at, &r.finished_at).map(|s| s as u64)),
        "job"          => Cell::Text(r.label.clone()),
        "reel"         => Cell::Wrap(r.reel.clone()),
        "camera"       => Cell::Wrap(r.camera.clone()),
        "source"       => Cell::Wrap(r.source.clone()),
        "destinations" => Cell::Wrap(r.destinations.join("\n")),
        "files"        => Cell::Int(r.files),
        "clips"        => r.clips.map_or(Cell::Blank, Cell::Int),
        "footage"      => Cell::Span(r.footage_secs),
        "size"         => Cell::Gb(r.bytes),
        "check"        => Cell::Text(if r.hash_algo.is_empty() || r.hash_algo == "none" { "—".into() }
                                     else { r.hash_algo.to_uppercase() }),
        "status"       => Cell::Text(status_label(&r.status).to_string()),
        "errors"       => Cell::Int(r.errors),
        "location"     => Cell::Wrap(r.location.clone()),
        "note"         => Cell::Wrap(r.note.clone()),
        "result"       => Cell::Wrap(r.summary.clone()),
        _              => Cell::Blank,
    }
}

/// Subtotal of some copies (a day, or the whole film) for one column.
fn copy_total(id: &str, recs: &[&JobRecord]) -> Cell {
    let sum = |f: fn(&JobRecord) -> u64| recs.iter().map(|r| f(r)).sum::<u64>();
    let distinct = |f: fn(&JobRecord) -> &str| {
        let mut v: Vec<&str> = Vec::new();
        for r in recs {
            for x in f(r).split(", ").map(str::trim).filter(|x| !x.is_empty()) {
                if !v.contains(&x) { v.push(x); }
            }
        }
        v.join(", ")
    };
    match id {
        "job"       => Cell::Text(format!("{} card(s)", recs.len())),
        "files"     => Cell::Int(sum(|r| r.files)),
        "clips"     => Cell::Int(sum(|r| r.clips.unwrap_or(0))),
        "footage"   => Cell::Span(Some(sum(|r| r.footage_secs.unwrap_or(0)))),
        "size"      => Cell::Gb(sum(|r| r.bytes)),
        "errors"    => Cell::Int(sum(|r| r.errors)),
        "copy_time" => Cell::Span(Some(recs.iter()
                           .filter_map(|r| secs_between(&r.started_at, &r.finished_at))
                           .map(|s| s as u64).sum())),
        "camera"    => Cell::Wrap(distinct(|r| r.camera.as_str())),
        "location"  => Cell::Wrap(distinct(|r| r.location.as_str())),
        "status"    => {
            let issues = recs.iter().filter(|r| r.status != "ok").count();
            Cell::Text(if issues == 0 { "OK".into() } else { format!("{} issue(s)", issues) })
        }
        _ => Cell::Blank,
    }
}

fn status_label(s: &str) -> &str {
    match s {
        "ok" => "OK",
        "errors" => "Errors",
        "cancelled" => "Cancelled",
        "failed" => "Failed",
        other => other,
    }
}

fn excel_date(date: &str) -> Option<rust_xlsxwriter::ExcelDateTime> {
    let y = date.get(0..4)?.parse().ok()?;
    let m = date.get(5..7)?.parse().ok()?;
    let d = date.get(8..10)?.parse().ok()?;
    rust_xlsxwriter::ExcelDateTime::from_ymd(y, m, d).ok()
}

fn excel_time(ts: &str) -> Option<rust_xlsxwriter::ExcelDateTime> {
    let h = ts.get(11..13)?.parse().ok()?;
    let m = ts.get(14..16)?.parse().ok()?;
    let s: u8 = ts.get(17..19)?.parse().ok()?;
    rust_xlsxwriter::ExcelDateTime::from_hms(h, m, s).ok()
}

fn secs_between(a: &str, b: &str) -> Option<i64> {
    let f = "%Y-%m-%dT%H:%M:%S";
    let a = chrono::NaiveDateTime::parse_from_str(a, f).ok()?;
    let b = chrono::NaiveDateTime::parse_from_str(b, f).ok()?;
    Some((b - a).num_seconds().max(0))
}

const GB: f64 = 1_000_000_000.0;

/// Cell formats of one kind of row (plain rows, subtotals, film total).
struct Formats {
    text: rust_xlsxwriter::Format,
    wrap: rust_xlsxwriter::Format,
    int:  rust_xlsxwriter::Format,
    gb:   rust_xlsxwriter::Format,
    date: rust_xlsxwriter::Format,
    time: rust_xlsxwriter::Format,
    span: rust_xlsxwriter::Format,
}

impl Formats {
    fn new(base: rust_xlsxwriter::Format) -> Self {
        Formats {
            text: base.clone(),
            wrap: base.clone().set_text_wrap(),
            int:  base.clone().set_num_format("#,##0"),
            gb:   base.clone().set_num_format("#,##0.00"),
            date: base.clone().set_num_format("yyyy-mm-dd"),
            time: base.clone().set_num_format("hh:mm:ss"),
            span: base.set_num_format("[h]:mm:ss"),
        }
    }
}

type Ws = rust_xlsxwriter::Worksheet;
type XResult = Result<(), rust_xlsxwriter::XlsxError>;

fn write_cell(ws: &mut Ws, row: u32, col: u16, cell: Cell, f: &Formats) -> XResult {
    match cell {
        Cell::Text(s) if !s.is_empty() => { ws.write_string_with_format(row, col, s, &f.text)?; }
        Cell::Wrap(s) if !s.is_empty() => { ws.write_string_with_format(row, col, s, &f.wrap)?; }
        Cell::Int(n) => { ws.write_number_with_format(row, col, n as f64, &f.int)?; }
        Cell::Gb(b)  => { ws.write_number_with_format(row, col, b as f64 / GB, &f.gb)?; }
        Cell::Date(d) => match excel_date(&d) {
            Some(dt) => { ws.write_datetime_with_format(row, col, &dt, &f.date)?; }
            None => { ws.write_blank(row, col, &f.text)?; }
        },
        Cell::Time(t) => match excel_time(&t) {
            Some(dt) => { ws.write_datetime_with_format(row, col, &dt, &f.time)?; }
            None => { ws.write_blank(row, col, &f.text)?; }
        },
        Cell::Span(Some(s)) => { ws.write_number_with_format(row, col, s as f64 / 86400.0, &f.span)?; }
        _ => { ws.write_blank(row, col, &f.text)?; }
    }
    Ok(())
}

/// A total row: the totals, and `label` in the first column that has no
/// total (the first one when all have).
fn write_total(ws: &mut Ws, row: u32, cells: Vec<Cell>, label: &str, f: &Formats) -> XResult {
    let at = cells.iter().position(|c| matches!(c, Cell::Blank)).unwrap_or(0);
    for (c, cell) in cells.into_iter().enumerate() {
        let cell = if c == at { Cell::Text(label.to_string()) } else { cell };
        write_cell(ws, row, c as u16, cell, f)?;
    }
    Ok(())
}

struct Styles {
    title: rust_xlsxwriter::Format,
    dim:   rust_xlsxwriter::Format,
    head:  rust_xlsxwriter::Format,
    group: rust_xlsxwriter::Format,
    rows:  Formats,
    sub:   Formats,
    total: Formats,
}

fn styles() -> Styles {
    use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder};
    Styles {
        title: Format::new().set_bold().set_font_size(14),
        dim:   Format::new().set_font_color(Color::Gray),
        head:  Format::new().set_bold().set_background_color(Color::RGB(0xE7E9EC))
                   .set_border_bottom(FormatBorder::Thin).set_align(FormatAlign::Top).set_text_wrap(),
        group: Format::new().set_bold().set_font_size(12).set_background_color(Color::RGB(0xDCE6F2)),
        rows:  Formats::new(Format::new().set_align(FormatAlign::Top)),
        sub:   Formats::new(Format::new().set_bold().set_align(FormatAlign::Top).set_border_top(FormatBorder::Thin)),
        total: Formats::new(Format::new().set_bold().set_align(FormatAlign::Top).set_border_top(FormatBorder::Double)
                   .set_background_color(Color::RGB(0xE7E9EC))),
    }
}

/// Title, export date and column headers. Returns the header row.
fn sheet_head(ws: &mut Ws, st: &Styles, project: &str, cols: &[&ColDef]) -> Result<u32, rust_xlsxwriter::XlsxError> {
    ws.write_string_with_format(0, 0, project, &st.title)?;
    ws.write_string_with_format(1, 0, format!("Copy journal — exported {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M")), &st.dim)?;
    let h = 3;
    for (c, def) in cols.iter().enumerate() {
        ws.write_string_with_format(h, c as u16, def.title, &st.head)?;
        ws.set_column_width(c as u16, def.width)?;
    }
    ws.set_freeze_panes(h + 1, 0)?;
    Ok(h)
}

/// "J01 — Monday 2026-12-08" (several dates for a day spread over them).
fn day_title(d: &DaySummary) -> String {
    let day = if d.day.is_empty() { "No shooting day".to_string() } else { d.day.clone() };
    let dates: Vec<String> = d.dates.iter().map(|x| format!("{} {}", weekday(x), x)).collect();
    if dates.is_empty() { day } else { format!("{} — {}", day, dates.join(", ")) }
}

fn write_journal(ws: &mut Ws, st: &Styles, project: &str, records: &[JobRecord], cols: &[&ColDef]) -> XResult {
    let mut row = sheet_head(ws, st, project, cols)? + 1;
    let last_col = cols.len() as u16 - 1;
    for d in day_summaries(records) {
        let recs: Vec<&JobRecord> = records.iter().filter(|r| r.day == d.day).collect();
        let title = day_title(&d);
        if last_col > 0 { ws.merge_range(row, 0, row, last_col, &title, &st.group)?; }
        else { ws.write_string_with_format(row, 0, &title, &st.group)?; }
        row += 1;
        let first = row;
        for r in &recs {
            for (c, def) in cols.iter().enumerate() {
                write_cell(ws, row, c as u16, copy_cell(def.id, r), &st.rows)?;
            }
            row += 1;
        }
        // The day's copies fold away, leaving its title and subtotal.
        ws.group_rows(first, row - 1)?;
        let cells = cols.iter().map(|def| copy_total(def.id, &recs)).collect();
        let label = if d.day.is_empty() { "Total".to_string() } else { format!("Total {}", d.day) };
        write_total(ws, row, cells, &label, &st.sub)?;
        row += 2;
    }
    let all: Vec<&JobRecord> = records.iter().collect();
    let days = day_summaries(records).len();
    let cells = cols.iter().map(|def| copy_total(def.id, &all)).collect();
    write_total(ws, row, cells, &format!("Total film — {} day(s)", days), &st.total)
}

fn write_copies(ws: &mut Ws, st: &Styles, project: &str, records: &[JobRecord], cols: &[&ColDef]) -> XResult {
    let h = sheet_head(ws, st, project, cols)?;
    for (i, r) in records.iter().enumerate() {
        for (c, def) in cols.iter().enumerate() {
            write_cell(ws, h + 1 + i as u32, c as u16, copy_cell(def.id, r), &st.rows)?;
        }
    }
    ws.autofilter(h, 0, h + (records.len() as u32).max(1), cols.len() as u16 - 1)?;
    Ok(())
}

fn write_days(ws: &mut Ws, st: &Styles, project: &str, records: &[JobRecord], cols: &[&ColDef]) -> XResult {
    let mut row = sheet_head(ws, st, project, cols)? + 1;
    let days = day_summaries(records);
    for d in &days {
        for (c, def) in cols.iter().enumerate() {
            write_cell(ws, row, c as u16, day_cell(def.id, d), &st.rows)?;
        }
        row += 1;
    }
    let cells = cols.iter().map(|def| day_total(def.id, &days)).collect();
    write_total(ws, row, cells, "Total", &st.total)
}

/// Writes the journal as an `.xlsx` workbook, one sheet per entry of
/// `sheets` (see `resolve_sheets`).
pub fn export_xlsx(path: &Path, project_name: &str, records: &[JobRecord], sheets: &[ExcelSheet])
    -> Result<(), String>
{
    let err = |e: rust_xlsxwriter::XlsxError| e.to_string();
    let st = styles();
    let mut wb = rust_xlsxwriter::Workbook::new();
    let mut taken: Vec<String> = Vec::new();
    for sheet in resolve_sheets(sheets) {
        let cols = resolve_cols(&sheet.kind, &sheet.columns);
        let name = sheet_name(&sheet.name, &sheet.kind, &taken);
        let ws = wb.add_worksheet();
        ws.set_name(&name).map_err(err)?;
        taken.push(name);
        match sheet.kind.as_str() {
            "journal" => write_journal(ws, &st, project_name, records, &cols),
            "copies"  => write_copies(ws, &st, project_name, records, &cols),
            _         => write_days(ws, &st, project_name, records, &cols),
        }.map_err(err)?;
    }
    wb.save(path).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(day: &str, at: &str, status: &str, bytes: u64) -> JobRecord {
        JobRecord {
            day: day.into(), started_at: at.into(), finished_at: at.into(),
            status: status.into(), bytes, files: 2, clips: Some(1), footage_secs: Some(90),
            camera: "ARRI ALEXA 35".into(), ..Default::default()
        }
    }

    #[test]
    fn columns_follow_the_chosen_order() {
        let ids = |v: Vec<&ColDef>| v.iter().map(|c| c.id).collect::<Vec<_>>();
        let chosen: Vec<String> = ["job", "copy_date", "nope", "job", "errors"].iter().map(|s| s.to_string()).collect();
        assert_eq!(ids(resolve_cols("copies", &chosen)), vec!["job", "copy_date", "errors"]);
        let copies = ids(resolve_cols("copies", &[]));
        assert_eq!(copies[0], "shoot_day");
        assert!(!copies.contains(&"errors") && !copies.contains(&"weekday"));
        // In the journal the day is the group title, not a column.
        let journal = ids(resolve_cols("journal", &[]));
        assert!(!journal.contains(&"shoot_day") && journal.contains(&"job"));
        assert_eq!(ids(resolve_cols("days", &["nope".to_string()])), ids(resolve_cols("days", &[])));
        // Every id has a cell (no column silently blank).
        let r = JobRecord { day: "J01".into(), started_at: "2026-12-12T10:00:00".into(), ..Default::default() };
        for c in COPY_COLS {
            if matches!(c.id, "reel" | "clips" | "footage" | "camera" | "source" | "destinations" | "location" | "note" | "result" | "end" | "copy_time") { continue; }
            assert!(!matches!(copy_cell(c.id, &r), Cell::Blank), "{}", c.id);
        }
        for c in DAY_COLS {
            assert!(!matches!(day_cell(c.id, &DaySummary::default()), Cell::Blank), "{}", c.id);
        }
        assert_eq!(weekday("2026-12-12"), "Saturday");
    }

    /// A made-up film, to look at the workbook by hand:
    /// `BARTLEBY_XLSX_OUT=/tmp/x.xlsx cargo test excel_sample -- --ignored`
    #[test]
    #[ignore]
    fn excel_sample() {
        let out = std::env::var("BARTLEBY_XLSX_OUT").expect("BARTLEBY_XLSX_OUT");
        let mut recs = Vec::new();
        let cams = ["ARRI ALEXA 35", "ARRI ALEXA 35", "RED V-RAPTOR"];
        for (d, date) in [("J01", "2026-12-08"), ("J02", "2026-12-09"), ("J03", "2026-12-11")] {
            for (i, cam) in cams.iter().enumerate() {
                let card = format!("{}{:03}", if i == 2 { 'B' } else { 'A' }, recs.len() + 1);
                recs.push(JobRecord {
                    day: d.into(), started_at: format!("{}T{:02}:15:00", date, 10 + i * 3),
                    finished_at: format!("{}T{:02}:32:10", date, 10 + i * 3),
                    label: card.clone(), camera: cam.to_string(),
                    source: format!("/media/dit/{}", card),
                    destinations: vec![format!("/mnt/RAID/{}/{}", d, card), format!("/mnt/SHUTTLE/{}/{}", d, card)],
                    files: 40 + i as u64 * 7, bytes: 380_000_000_000 + i as u64 * 61_000_000_000,
                    clips: Some(20 + i as u64), footage_secs: Some(2400 + i as u64 * 333),
                    hash_algo: "xxh64".into(),
                    status: if d == "J02" && i == 1 { "errors".into() } else { "ok".into() },
                    location: if d == "J03" { "Studio 3".into() } else { "Marseille — Vieux-Port".into() },
                    summary: "42 file(s) — 2 destination(s) — XXH64 verified".into(),
                    ..Default::default()
                });
            }
        }
        let sheets = vec![
            ExcelSheet { name: "Journal".into(), kind: "journal".into(), columns: vec![] },
            ExcelSheet { name: "Days".into(), kind: "days".into(), columns: vec![] },
            ExcelSheet { name: "All copies".into(), kind: "copies".into(), columns: vec![] },
        ];
        export_xlsx(Path::new(&out), "Le Grand Film", &recs, &sheets).unwrap();
    }

    #[test]
    fn sheets_default_and_names() {
        let d = resolve_sheets(&[]);
        assert_eq!((d.len(), d[0].kind.as_str(), d[0].name.as_str()), (1, "journal", "Journal"));
        let odd = vec![ExcelSheet { name: "x".into(), kind: "pie".into(), columns: vec![] }];
        assert_eq!(resolve_sheets(&odd)[0].kind, "journal");
        let taken = vec!["Journal".to_string()];
        assert_eq!(sheet_name("journal", "journal", &taken), "journal (2)");
        assert_eq!(sheet_name("a/b:[c]", "days", &[]), "abc");
        assert_eq!(sheet_name("  ", "days", &[]), "Days");
        assert_eq!(sheet_name(&"x".repeat(40), "days", &[]).chars().count(), 31);
        let long = "y".repeat(40);
        let first = sheet_name(&long, "days", &[]);
        assert!(sheet_name(&long, "days", &[first]).ends_with(" (2)"));
    }

    #[test]
    fn next_day_keeps_the_padding() {
        assert_eq!(next_day("J09").as_deref(), Some("J10"));
        assert_eq!(next_day("Day 9").as_deref(), Some("Day 10"));
        assert_eq!(next_day("J099").as_deref(), Some("J100"));
        assert_eq!(next_day("Tests"), None);
        assert_eq!(next_day(""), None);
    }

    #[test]
    fn day_is_suggested_only_after_a_date_change() {
        let r = vec![rec("J12", "2026-12-11T23:50:00", "ok", 1)];
        assert_eq!(suggested_day("J12", &r, "2026-12-11"), "J12"); // same date
        assert_eq!(suggested_day("J12", &r, "2026-12-12"), "J13"); // next morning
        assert_eq!(suggested_day("J13", &r, "2026-12-12"), "J13"); // already moved on
        assert_eq!(suggested_day("Tests", &[], "2026-12-12"), "Tests");
    }

    #[test]
    fn days_are_summed_in_order_of_first_use() {
        let r = vec![
            rec("J01", "2026-12-01T10:00:00", "ok", 10),
            rec("J02", "2026-12-02T10:00:00", "errors", 5),
            JobRecord { location: "Studio 3".into(), ..rec("J01", "2026-12-02T01:00:00", "ok", 1) }, // night shoot past midnight
        ];
        let d = day_summaries(&r);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].day, "J01");
        assert_eq!(d[0].dates, vec!["2026-12-01", "2026-12-02"]);
        assert_eq!((d[0].cards, d[0].issues, d[0].bytes, d[0].footage_secs), (2, 0, 11, 180));
        assert_eq!((d[1].cards, d[1].issues), (0, 1));
        assert_eq!(d[0].cameras, vec!["ARRI ALEXA 35"]);
        assert_eq!(d[0].locations, vec!["Studio 3"]);
        assert!(d[1].locations.is_empty());
    }

    #[test]
    fn overlay_keeps_global_keys_and_skips_bad_values() {
        let global = Settings { project_title: "Global".into(), theme: "dark".into(), ..Settings::default() };
        let mut fields = Map::new();
        fields.insert("project_title".into(), Value::String("Film".into()));
        fields.insert("theme".into(), Value::String("light".into()));     // not a project key
        fields.insert("gen_pdf".into(), Value::String("yes".into()));     // wrong type
        fields.insert("col_iso".into(), Value::Bool(false));
        let s = overlay(&global, &fields);
        assert_eq!(s.project_title, "Film");
        assert_eq!(s.theme, "dark");
        assert_eq!(s.gen_pdf, global.gen_pdf);
        assert!(!s.col_iso);
        let back = extract_fields(&s);
        assert!(back.contains_key("col_iso") && !back.contains_key("theme"));
    }

    #[test]
    fn ids_are_safe_and_unique() {
        let dir = std::env::temp_dir().join(format!("bartleby-proj-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("My Film")).unwrap();
        assert_eq!(make_id("My Film", &dir), "My Film (2)");
        assert_eq!(make_id(" a/b:c ", &dir), "a_b_c");
        assert_eq!(make_id("..", &dir), "Project");
        assert!(project_dir("../x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn journal_round_trip_and_export() {
        let dir = std::env::temp_dir().join(format!("bartleby-journal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = rec("J01", "2026-12-01T10:00:00", "ok", 3_000_000_000);
        append_record(&dir, &a).unwrap();
        // A torn line (crash mid-write) is skipped, not fatal.
        std::fs::OpenOptions::new().append(true).open(dir.join(JOURNAL_FILE)).unwrap()
            .write_all(b"{\"day\":\"J0").unwrap();
        append_record(&dir, &rec("J02", "2026-12-02T09:00:00", "cancelled", 0)).unwrap();
        let r = read_journal(&dir);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], a);
        let x = dir.join("journal.xlsx");
        export_xlsx(&x, "My Film", &r, &[]).unwrap();
        // Several sheets, one column, an unknown id (newer version) left out.
        let cols: Vec<String> = ["files", "zzz"].iter().map(|s| s.to_string()).collect();
        let sheets: Vec<ExcelSheet> = ["journal", "copies", "days", "journal"].iter()
            .map(|k| ExcelSheet { name: "Same".into(), kind: k.to_string(), columns: cols.clone() })
            .collect();
        export_xlsx(&x, "My Film", &r, &sheets).unwrap();
        assert!(std::fs::metadata(&x).unwrap().len() > 1000);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
