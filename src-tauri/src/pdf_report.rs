//! # Module `pdf_report`
//!
//! Generates an A4 PDF report with per-file thumbnails and a structured
//! metadata table. Uses the `printpdf 0.7` crate for PDF construction.
//!
//! Settings → Report tweaks chooses the layout and the colours (`Look`):
//! - landscape: one column per value (`Table`), drawn below;
//! - portrait: one column per group — File, Picture, Sound — with a line per
//!   value, label then value (`Stack`); rows are as tall as their longest cell;
//! - light or dark: dark paints every page, rows and thumbnail backgrounds.
//!
//! ## Page layout (A4 landscape: 297 × 210 mm)
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────────┐
//! │  [LEFT COLUMN]                      [RIGHT COLUMN]                      │
//! │  PROJECT TITLE (bold, large)        COMPANY NAME (bold, underlined)     │
//! │  BACKUP REPORT                      Contact Name                        │
//! │  /path/to/source/directory          email@example.com                   │
//! │  Generated  2024-01-15  14:32:00    +33 6 12 34 56 78                  │
//! ├── cyan decorative rule ─────────────────────────────────────────────────┤
//! │  [COLUMN HEADERS — dark blue band, white text]                          │
//! │  Preview  Name  Type  Size  Resolution  Codec  Duration  …  MD5        │
//! ├──────────────────────────────────────────────────────────────────────────┤
//! │  [Row 0 — light grey bg]  [thumb]  clip001.mp4  MP4  2.3 GB  …        │
//! │  [Row 1 — white bg]       [thumb]  clip002.mp4  MP4  1.8 GB  …        │
//! │  …                                                                      │
//! ├── cyan rule ─────────────────────────────────────────────────────────────┤
//! │              Page 1 / 3                Made with Bartleby 0.1 Beta     │
//! └──────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! ## Coordinate system
//!
//! printpdf uses the native PDF coordinate system:
//! - **Y = 0** is at the **bottom** of the page.
//! - **Y increases upward** (opposite to screen coordinates where Y increases down).
//! - The `cursor` variable starts near the **top** (`H - M`) and **decreases** as rows
//!   are added. A row at `cursor` occupies `cursor - RH` to `cursor` vertically.
//!
//! ```text
//! Y = 210 mm (top)  ──► cursor starts here (H - M = 198 mm)
//!                             ↓ cursor decreases per row
//! Y = 0   (bottom) ──► footer drawn here
//! ```
//!
//! ## Thumbnail strategy (priority chain)
//!
//! | File category       | Method                                           |
//! |---------------------|--------------------------------------------------|
//! | Images (JPEG, PNG…) | `image::open` → resize to fit cell               |
//! | RAW camera files    | `image::open` (may fail) → OS icon fallback      |
//! | Video (MP4, MXF…)  | `ffmpeg -ss 1s` extracts one frame as JPEG        |
//! | Audio (WAV, FLAC…) | `ffmpeg showwavespic` renders a waveform PNG      |
//! | Other (PDF, DOCX…) | `python3 + gi` retrieves the OS MIME icon (64 px) |
//! | Final fallback      | Coloured rectangle matching the file type         |
//!
//! ## AUDIT NOTE — printpdf 0.7 API
//! The `add_rect`, `add_shape(Line)`, and `add_polygon` APIs changed between
//! printpdf versions 0.5, 0.6, and 0.7. This module targets exactly 0.7.
//! Upgrading printpdf requires reviewing all drawing calls.
//!
//! ## AUDIT NOTE — temporary files
//! Video and audio thumbnails are written to `std::env::temp_dir()` and deleted
//! immediately after loading. If the process is killed mid-report, up to a few KB
//! of temp files may be left behind. The OS cleans these on reboot or `tmp` purge.

// ── Imports ───────────────────────────────────────────────────────────────────

use std::path::{Path, PathBuf};
// `Path` : borrowed filesystem path (like `&str`). Always used as `&Path`.
// Provides: `.extension()`, `.parent()`, `.join()`, `.display()`, etc.

use std::process::Command;

fn ffmpeg_cmd() -> Command {
    crate::sidecar::ffmpeg_cmd()
}

// `std::process::Command` : builds and spawns external child processes.
// Used to call `ffmpeg` (video frames, audio waveforms) and `python3` (MIME icons).
// `.arg(…)` appends command-line arguments.
// `.output()` runs the process, waits for it, and captures stdout + stderr.
// `.status()` runs the process and returns only the exit code (discards output).
// `.spawn()` starts the process without waiting (non-blocking).

use std::fs::File;
// `std::fs::File` : a handle to an open file.
// `File::create(path)` : creates or truncates. Used for the PDF output file.

use std::io::BufWriter;
// `BufWriter` : wraps a `Write` implementor and buffers writes in userspace.
// printpdf's `doc.save()` makes many small writes internally. BufWriter batches
// them into fewer, larger OS write() syscalls, significantly improving performance.

use chrono::Local;
// `chrono::Local` : the system's local timezone (from the `chrono` crate).
// `Local::now()` : returns the current date and time in local timezone.
// `.format("%Y-%m-%d  %H:%M:%S")` : formats as e.g. "2024-01-15  14:32:00".

use printpdf::*;
// The `printpdf` crate provides PDF construction primitives.
// `use printpdf::*` brings everything into scope: `PdfDocument`, `Mm`, `Px`,
// `PdfPageIndex`, `PdfLayerIndex`, `PdfLayerReference`, `Image`, `ImageXObject`,
// `ImageTransform`, `IndirectFontRef`, `BuiltinFont`, `Color`, `Rgb`,
// `ColorSpace`, `ColorBits`, `Point`, `Polygon`, and more.
// The glob import is acceptable here because printpdf's types are well-namespaced
// and distinct from the rest of the codebase.

use printpdf::path::{PaintMode, WindingOrder};
// These are re-exported under `printpdf::path` in version 0.7.
// `PaintMode::Fill`        : fill the polygon with the current fill colour.
// `WindingOrder::NonZero`  : standard fill rule for simple (non-self-intersecting) polygons.

use ::image::imageops::FilterType;
// `::image` : the `image` crate (the `::` prefix disambiguates from any local `image` module).
// `FilterType::Triangle` : a bilinear resampling filter. Good quality/speed trade-off
// for thumbnail downscaling. Available options: Nearest, Triangle, CatmullRom, Gaussian, Lanczos3.

use ::image::RgbImage;
// `RgbImage` : a heap-allocated 2D array of RGB pixels (no alpha channel).
// Type alias for `ImageBuffer<Rgb<u8>, Vec<u8>>`.
// `.dimensions()` → `(width, height)` in pixels.
// `.into_raw()` → `Vec<u8>` of raw R,G,B bytes (row by row, left to right).
// `.to_rgb8()` : converts any `DynamicImage` to this format (discards alpha).

use crate::metadata::FileMeta;
// `FileMeta` is the struct of technical metadata extracted by `metadata::extract()`.
// Fields: name, file_type, size_human, resolution, codec, duration, etc.
// Defined in `metadata.rs` and `pub` there, so we can use it here.

use crate::report_columns::{self, Column};
use crate::settings::Settings;
// `Settings` controls which columns are visible in the report and what text
// appears in the header (project title, company, contact info).

// ── Page geometry (mm) ────────────────────────────────────────────────────────
//
// All layout constants use millimetres, consistent with `printpdf`'s `Mm(…)` unit wrapper.
// ISO 216 A4 paper: 210 × 297 mm (portrait). Landscape = 297 × 210 mm.

/// Long side of an A4 page (mm): the width in landscape.
const A4_LONG: f32 = 297.0;
/// Short side of an A4 page (mm): the width in portrait.
const A4_SHORT: f32 = 210.0;
/// Uniform page margin applied to all four sides = 12 mm.
/// The printable area is therefore (W - 2M) × (H - 2M) = 273 × 186 mm.
const M: f32 = 12.0;

// ── Thumbnail cell geometry (mm) ──────────────────────────────────────────────

/// Width of the "Preview" (thumbnail) column = 22 mm.
const TW: f32 = 22.0;
/// Maximum height of a thumbnail image within its cell = 16 mm.
/// The remaining 4 mm of the row height (RH - TH = 4 mm) provides top/bottom padding.
const TH: f32 = 16.0;
/// Total height of one data row = 20 mm.
/// This accommodates the thumbnail (16 mm) + 2 mm padding top and bottom.
const RH: f32 = 20.0;
/// Width of the status (OK / ERR) column, when there is one.
const STATUS_W: f32 = 10.0;

// ── Font sizes (points) ───────────────────────────────────────────────────────
//
// PDF font sizes are specified in "points" (pt), where 1 pt = 1/72 inch ≈ 0.3528 mm.
// So 7 pt ≈ 2.47 mm character height — readable at A4 scale but compact.
//
// These constants are `f32` because printpdf's `use_text(…, size: f32, …)` expects f32.

/// Font size for the main header elements: project title, company name.
const FS_TITLE: f32 = 14.0; // ≈ 4.9 mm — prominent, first thing the eye sees
/// Font size for sub-heading text: contact info, source path, generated date.
const FS_SUB:   f32 = 7.5;  // ≈ 2.6 mm — legible secondary text
/// Font size for column header labels (Name, Type, Size…).
const FS_HEAD:  f32 = 7.0;  // ≈ 2.5 mm — fits comfortably in the 8 mm header row
/// Font size for data cell text.
const FS_CELL:  f32 = 6.5;  // ≈ 2.3 mm — smallest readable at A4 printing resolution

// ── Colour palette (normalised RGB floats 0.0–1.0) ────────────────────────────
//
// printpdf uses normalised RGB: each channel is an f32 in [0.0, 1.0].
// To convert from 8-bit HTML hex (#RRGGBB): divide each channel by 255.
// Example: #163460 → R=0x16/255=22/255≈0.086, G=0x34/255=52/255≈0.204, B=0x60/255=96/255≈0.373
//
// Colours are tuples `(f32, f32, f32)` = (Red, Green, Blue).
// Accessed as `COLOR.0`, `COLOR.1`, `COLOR.2` in function calls.

// Default accent colour — used as fallback when settings hex is invalid.
const DEFAULT_ACCENT1: (f32, f32, f32) = (0.122, 0.620, 0.871); // #1F9EDE Bartleby blue
/// Pure white (#FFFFFF) — text colour on the accent band (column headers).
const TEXT_WHITE: (f32, f32, f32) = (1.000, 1.000, 1.000);

type Rgbf = (f32, f32, f32);

/// Page size and colours of one report (Settings → Report tweaks: layout
/// and theme).
struct Look {
    /// Page width and height (mm).
    w:        f32,
    h:        f32,
    /// Portrait: one column per group, a line per value (see `Stack`).
    portrait: bool,
    /// Page background. Light pages are left unpainted (white paper).
    page:     Rgbf,
    dark:     bool,
    /// Alternating row backgrounds.
    row_even: Rgbf,
    row_odd:  Rgbf,
    /// Values; secondary text (contact, paths, labels); titles.
    text:     Rgbf,
    text_mid: Rgbf,
    strong:   Rgbf,
    /// Directory rows: height, background. Row separators; footer text.
    dir_h:    f32,
    dir_bg:   Rgbf,
    rule:     Rgbf,
    footer:   Rgbf,
    accent:   Rgbf,
}

impl Look {
    fn new(settings: &Settings) -> Self {
        let accent   = hex_to_rgb(&settings.accent_color_1, DEFAULT_ACCENT1);
        let portrait = settings.report_portrait();
        let (w, h)   = if portrait { (A4_SHORT, A4_LONG) } else { (A4_LONG, A4_SHORT) };
        // Portrait rows are taller: a thinner directory row leaves them room.
        let dir_h    = if portrait { 12.0 } else { RH };
        let mix = |a: Rgbf, b: Rgbf, t: f32| (
            a.0 * t + b.0 * (1.0 - t), a.1 * t + b.1 * (1.0 - t), a.2 * t + b.2 * (1.0 - t));
        if settings.report_dark() {
            let page = (0.090, 0.098, 0.114); // #171920
            Look {
                w, h, portrait, page, dark: true, dir_h,
                row_even: (0.125, 0.137, 0.157), // #202328
                row_odd:  page,
                text:     (0.890, 0.902, 0.918),
                text_mid: (0.600, 0.627, 0.667),
                strong:   (1.0, 1.0, 1.0),
                dir_bg:   mix(accent, (0.110, 0.118, 0.137), 0.22),
                rule:     (0.200, 0.216, 0.243),
                footer:   (0.520, 0.545, 0.580),
                accent,
            }
        } else {
            Look {
                w, h, portrait, page: (1.0, 1.0, 1.0), dark: false, dir_h,
                row_even: (0.945, 0.953, 0.965), // #F1F3F6
                row_odd:  (1.0, 1.0, 1.0),
                text:     (0.133, 0.133, 0.133), // #222222
                text_mid: (0.400, 0.420, 0.450), // #666B72
                strong:   (0.0, 0.0, 0.0),
                dir_bg:   (0.90, 0.93, 0.96),
                rule:     (0.82, 0.86, 0.90),
                footer:   (0.55, 0.55, 0.58),
                accent,
            }
        }
    }

    /// Paints the page background (dark theme), before anything else is drawn.
    fn paint_page(&self, layer: &PdfLayerReference) {
        if self.dark {
            fill_rect(layer, 0.0, 0.0, self.w, self.h, self.page.0, self.page.1, self.page.2);
        }
    }
}

// ── File type classification (for thumbnail selection) ────────────────────────
//
// These lists determine which thumbnail strategy is applied per file.
// They parallel the lists in `metadata.rs` but are kept separate to avoid coupling:
// `pdf_report.rs` decides *how to render* a file; `metadata.rs` decides *what to query*.
//
// Type `&[&str]` : a slice of string literal references.
// - `&str` : a borrowed string slice. String literals ("jpg") have type `&'static str`
//   (they live in the binary's read-only data section for the entire program lifetime).
// - `&[…]` : a slice — a pointer to the first element + a count of elements.
// No heap allocation occurs; these slices point directly into the binary.




// ── Public entry point ────────────────────────────────────────────────────────

/// Generates a PDF report and writes it to `{dst_dir}/{report_name}_{timestamp}.pdf`.
///
/// # Parameters
/// - `dst_dir`  : destination directory. The PDF is written inside it.
/// - `report_name` : destination folder name, used for the output filename and PDF title.
/// - `timestamp`   : UTC timestamp string shared across all report files (`YYYY-MM-DD_HHMMSSZ`).
///                Example: `"SHOOT_2024"` → file `SHOOT_2024_report.pdf`.
/// - `src_path` : absolute path to the source directory. Used to resolve the
///                absolute path of each file for thumbnail extraction (by joining
///                `src_path` with the relative path `rel` from each entry).
/// - `entries`  : slice of 4-tuples `(FileMeta, md5_hash, rel_path, verify_ok)`:
///   - `FileMeta`     : technical metadata (name, size, codec, etc.)
///   - `String`       : 32-char MD5 hex hash (or `""` in copy-only mode)
///   - `String`       : file path relative to the source root (e.g. `"PRIVATE/A001.MXF"`)
///   - `Option<bool>` : `Some(true)` = verified OK, `Some(false)` = mismatch, `None` = not verified
/// - `settings` : column visibility flags and report header content (project title, company…)
///
/// # Page management
/// A new page is added automatically when `cursor < M + RH + 2.0`.
/// The column header row is redrawn at the top of each new page so every page
/// is self-contained (readable without referring back to page 1).
///
/// # Returns
/// `std::io::Result<()>` — `Ok(())` on success, `Err(e)` if any I/O fails
/// (e.g. permission denied writing the output file, or disk full).
/// The `?` operator inside propagates errors to the caller (`copy_engine::run`).


/// One styled word parsed from the WYSIWYG comment HTML.
#[derive(Clone)]
struct RichWord {
    text:   String,
    bold:   bool,
    italic: bool,  // includes <u> — renders as italic in PDF (no native underline in built-in fonts)
}

/// Parses HTML comment into a flat sequence of styled words and newline tokens.
///
/// Supports `<b>/<strong>`, `<i>/<em>/<u>`, `<br>`, and closing `</div>`/`</p>`.
/// All other tags are stripped. HTML entities are decoded.
fn parse_html_to_rich_words(html: &str) -> Vec<RichWord> {
    let mut out: Vec<RichWord> = Vec::new();
    let mut bold:   u32 = 0;
    let mut italic: u32 = 0;
    let mut buf  = String::new();
    let mut chars = html.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '<' { buf.push(ch); continue; }
        // Flush buffered plain text as words
        for word in buf.split_whitespace() {
            out.push(RichWord { text: word.to_string(), bold: bold > 0, italic: italic > 0 });
        }
        buf.clear();
        // Parse tag
        let mut closing = false;
        if chars.peek() == Some(&'/') { chars.next(); closing = true; }
        let mut tag = String::new();
        while let Some(&c) = chars.peek() {
            if c == '>' || c == ' ' || c == '\t' || c == '/' { break; }
            tag.push(c); chars.next();
        }
        while let Some(c) = chars.next() { if c == '>' { break; } }
        let tag_lc = tag.to_lowercase();
        match tag_lc.as_str() {
            "b" | "strong" => {
                if closing { bold   = bold.saturating_sub(1);   }
                else       { bold   += 1; }
            }
            "i" | "em" | "u" => {
                if closing { italic = italic.saturating_sub(1); }
                else       { italic += 1; }
            }
            "br" | "div" | "p" | "li" =>
                out.push(RichWord { text: "\n".into(), bold: false, italic: false }),
            _ => {}
        }
    }
    for word in buf.split_whitespace() {
        out.push(RichWord { text: word.to_string(), bold: bold > 0, italic: italic > 0 });
    }
    // Decode HTML entities
    for w in &mut out {
        w.text = w.text
            .replace("&amp;",  "&")
            .replace("&lt;",   "<")
            .replace("&gt;",   ">")
            .replace("&nbsp;", " ")
            .replace("&#39;",  "'")
            .replace("&quot;", "\"");
    }
    out
}

/// Reflows styled words into lines that fit within `max_mm` at font size `fs`.
fn wrap_rich_words(words: &[RichWord], max_mm: f32, fs: f32) -> Vec<Vec<RichWord>> {
    let space_w = text_width_mm(" ", fs, false);

    let mut lines: Vec<Vec<RichWord>> = Vec::new();
    let mut cur:   Vec<RichWord>      = Vec::new();
    let mut cur_w  = 0.0f32;

    for word in words {
        if word.text == "\n" {
            if !cur.is_empty() { lines.push(std::mem::take(&mut cur)); cur_w = 0.0; }
            continue;
        }
        let ww       = text_width_mm(&word.text, fs, word.bold);
        let needed_w = if cur.is_empty() { ww } else { space_w + ww };
        if cur_w + needed_w > max_mm && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
            cur_w = 0.0;
        }
        cur_w += if cur.is_empty() { ww } else { space_w + ww };
        cur.push(word.clone());
    }
    if !cur.is_empty() { lines.push(cur); }
    lines
}

/// Draws the rich-text comment block with a "Comments:" label and advances `cursor`.
///
/// Renders "Comments:" bold on its own line, then the comment text below.
fn draw_location_line(
    layer:     &PdfLayerReference,
    look:      &Look,
    font_bold: &IndirectFontRef,
    font_reg:  &IndirectFontRef,
    location:  &str,
    cursor:    &mut f32,
) {
    if location.is_empty() { return; }
    const FS:     f32 = 7.5;
    const TEXT_X: f32 = M + 2.0;
    *cursor -= 2.5;
    let ty = *cursor - 3.2;
    set_color(layer, look.text);
    crate::pdf_fonts::put_text(&layer, "Location:", 8.0, Mm(TEXT_X), Mm(ty), font_bold);
    let lw = text_width_mm("Location:", 8.0, true);
    fill_rect(layer, TEXT_X, ty - 1.0, TEXT_X + lw, ty - 0.5, look.text.0, look.text.1, look.text.2);
    set_color(layer, look.text);
    crate::pdf_fonts::put_text(&layer, location, FS, Mm(TEXT_X + lw + 2.0), Mm(ty), font_reg);
    *cursor -= 4.5 + 3.0;
}

fn draw_rich_comment(
    layer:     &PdfLayerReference,
    look:      &Look,
    font_reg:  &IndirectFontRef,
    font_bold: &IndirectFontRef,
    font_ital: &IndirectFontRef,
    font_bi:   &IndirectFontRef,
    comment:   &str,
    cursor:    &mut f32,
) {
    const FS:       f32 = 7.5;
    const LABEL_FS: f32 = 8.0;
    const LINE_H:   f32 = 4.5;
    const TOP_PAD:  f32 = 2.5;
    const BOT_PAD:  f32 = 3.0;
    const TEXT_X:   f32 = M + 2.0;

    let max_mm  = look.w - M - TEXT_X;
    let space_w = text_width_mm(" ", FS, false);

    let words = parse_html_to_rich_words(comment);
    if !words.iter().any(|w| w.text != "\n" && !w.text.trim().is_empty()) { return; }

    let lines = wrap_rich_words(&words, max_mm, FS);
    if lines.is_empty() { return; }

    // +1 line for the "Comments:" label
    let total_h = TOP_PAD + LINE_H + lines.len() as f32 * LINE_H + BOT_PAD;
    if *cursor - total_h < M + 12.0 { return; }

    *cursor -= TOP_PAD;

    // "Comments:" label — bold, dark, underlined
    let label_ty = *cursor - 3.2;
    set_color(layer, look.text);
    crate::pdf_fonts::put_text(&layer, "Comments:", LABEL_FS, Mm(TEXT_X), Mm(label_ty), font_bold);
    let label_w = text_width_mm("Comments:", LABEL_FS, true);
    let t = look.text;
    fill_rect(layer, TEXT_X, label_ty - 1.0, TEXT_X + label_w, label_ty - 0.5, t.0, t.1, t.2);
    *cursor -= LINE_H;

    // Comment text lines
    for line in &lines {
        let ty = *cursor - 3.2;
        set_color(layer, look.text);
        let mut tx    = TEXT_X;
        let mut first = true;
        for word in line {
            if !first { tx += space_w; }
            first = false;
            let font = match (word.bold, word.italic) {
                (true,  true)  => font_bi,
                (true,  false) => font_bold,
                (false, true)  => font_ital,
                (false, false) => font_reg,
            };
            crate::pdf_fonts::put_text(&layer, &word.text, FS, Mm(tx), Mm(ty), font);
            tx += text_width_mm(&word.text, FS, word.bold);
        }
        *cursor -= LINE_H;
    }
    *cursor -= BOT_PAD;
}

// Wrapper that calls parse_hex_color with the ? operator inside an Option closure.
fn hex_to_rgb(hex: &str, default: (f32, f32, f32)) -> (f32, f32, f32) {
    (|| -> Option<(f32, f32, f32)> {
        let hex = hex.trim_start_matches('#');
        if hex.len() != 6 { return None; }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some((r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0))
    })().unwrap_or(default)
}

pub fn write_pdf(
    dst_dir:         &Path,
    report_name:     &str,
    timestamp:       &str,
    src_path:        &Path,
    src_total_bytes: u64,
    destinations:    &[PathBuf],
    entries:         &[(FileMeta, String, String, Option<bool>)],
    settings:        &Settings,
    hash_col:        &str,
    comment:         &str,
    location:        &str,
) -> std::io::Result<()> {
    let look = Look::new(settings);

    // ── Timestamp ──────────────────────────────────────────────────────────────
    let now = Local::now().format("%Y-%m-%d at %I:%M %p").to_string();

    // ── Create PDF document ────────────────────────────────────────────────────
    // `PdfDocument::new(title, width, height, first_layer_name)` returns the
    // document, the first page and its layer. Every page is drawn on its
    // default layer. Page size: A4, landscape or portrait (`look`).
    let (doc, p1, l1) = PdfDocument::new(
        format!("Bartleby — {}", report_name),
        Mm(look.w), Mm(look.h),
        "Page 1",
    );

    // ── Load built-in fonts ────────────────────────────────────────────────────
    // PDF has 14 standard "built-in" fonts that every conforming PDF viewer must
    // provide without embedding. Using them keeps the file size small (no font data).
    //
    // `doc.add_builtin_font(BuiltinFont::Helvetica)` returns `IndirectFontRef`,
    // which is printpdf's handle to a font resource. It is used in `crate::pdf_fonts::put_text(&layer, …)`.
    //
    // `.unwrap()` is safe here: built-in fonts always load successfully. A failure
    // would indicate a bug in the printpdf library itself.
    // Every string the report may draw, so pdf_fonts can look for system
    // fallback fonts only when a character is missing from Noto Sans.
    let mut texts: Vec<String> = vec![
        report_name.to_string(), src_path.to_string_lossy().to_string(),
        comment.to_string(), location.to_string(),
        settings.company.clone(), settings.contact_name.clone(), settings.email.clone(),
        settings.phone.clone(), settings.project_title.clone(),
    ];
    texts.extend(destinations.iter().map(|d| d.to_string_lossy().to_string()));
    for (m, hash, rel, _) in entries {
        texts.extend([rel.clone(), hash.clone(), m.name.clone(), m.codec.clone(), m.camera.clone(),
                      m.color_space.clone(), m.transfer.clone(), m.white_balance.clone()]);
    }
    let text_refs: Vec<&str> = texts.iter().map(|t| t.as_str()).collect();
    let (fonts, _fonts_guard) = crate::pdf_fonts::install(&doc, &text_refs)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, format!("PDF fonts: {}", e)))?;
    let font_reg     = fonts.regular;
    let font_bold    = fonts.bold;
    let font_ital    = fonts.italic;
    let font_bold_it = fonts.bold_italic;

    // ── Pages ──────────────────────────────────────────────────────────────────
    // Every page is kept: footers ("Page N / M") are drawn once M is known.
    let mut pages: Vec<(PdfPageIndex, PdfLayerIndex)> = vec![(p1, l1)];

    // Vertical cursor. In printpdf, Y = 0 is the BOTTOM of the page.
    let mut cursor: f32;

    // Landscape: one column per value (`Table`). Portrait: one column per
    // group, a line per value (`Stack`).
    let table = Table::new(entries, settings, hash_col, look.w);
    let stack = look.portrait.then(|| Stack::new(entries, settings, hash_col, look.w));
    let headers = |layer: &PdfLayerReference, cursor: &mut f32| match &stack {
        Some(st) => draw_stack_headers(layer, &look, &font_bold, st, cursor),
        None     => draw_col_headers(layer, &look, &font_bold, &table, cursor),
    };
    let new_page = |pages: &mut Vec<(PdfPageIndex, PdfLayerIndex)>, cursor: &mut f32| {
        let (np, nl) = doc.add_page(Mm(look.w), Mm(look.h), format!("Page {}", pages.len() + 1));
        pages.push((np, nl));
        *cursor = look.h - M;
        let layer = doc.get_page(np).get_layer(nl);
        look.paint_page(&layer);
        headers(&layer, cursor);
    };

    // ── Page 1: header, location, comment, column headers ──────────────────────
    {
        let layer   = doc.get_page(pages[0].0).get_layer(pages[0].1);
        look.paint_page(&layer);
        let rule_y  = draw_header(&layer, &look, &font_bold, &font_reg, src_path, src_total_bytes, &now, settings, &destinations);
        cursor      = rule_y;
        draw_location_line(&layer, &look, &font_bold, &font_reg, location, &mut cursor);
        draw_rich_comment(&layer, &look, &font_reg, &font_bold, &font_ital, &font_bold_it, comment, &mut cursor);
        cursor -= 2.0;
        headers(&layer, &mut cursor);
    }

    // ════════════════════════════════════════════════════════════════════════════
    // DATA ROWS — sorted by directory then filename, with directory separator rows
    // ════════════════════════════════════════════════════════════════════════════

    // Case-insensitive (directory, filename) order.
    let mut sorted_indices: Vec<usize> = (0..entries.len()).collect();
    sorted_indices.sort_by(|&a, &b| {
        sort_key_for_rel(&entries[a].2).cmp(&sort_key_for_rel(&entries[b].2))
    });

    let mut current_dir: Option<String> = None; // tracks the last-drawn directory
    let mut file_row_i:  usize = 0;             // counts file rows for alternating bg

    for &entry_idx in &sorted_indices {
        let (meta, hash, rel, verify_ok) = &entries[entry_idx];
        let row_h = stack.as_ref().map_or(RH, |st| st.row_height(meta, hash));

        let dir = {
            let p = Path::new(rel.as_str());
            p.parent()
                .map(|parent| parent.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default()
        };

        // ── Directory separator row, before the first file of a directory ─────
        if current_dir.as_deref() != Some(dir.as_str()) {
            current_dir = Some(dir.clone());
            // Room for the directory row and its first file: a directory row
            // alone at the bottom of a page says nothing.
            if cursor < M + look.dir_h + row_h + 2.0 { new_page(&mut pages, &mut cursor); }
            {
                let (pi, li) = *pages.last().unwrap();
                let layer = doc.get_page(pi).get_layer(li);
                let dir_label = if dir.is_empty() { "/".to_string() } else { dir.clone() };
                draw_dir_separator(&layer, &look, &font_bold, &dir_label, cursor);
            }
            cursor -= look.dir_h;
        }

        // ── Page break check ───────────────────────────────────────────────────
        if cursor < M + row_h + 2.0 { new_page(&mut pages, &mut cursor); }

        let (pi, li) = *pages.last().unwrap();
        let layer    = doc.get_page(pi).get_layer(li);

        // ── Alternating row background (counts only file rows, not dir rows) ───
        let bg = if file_row_i % 2 == 0 { look.row_even } else { look.row_odd };
        fill_rect(&layer, M, cursor - row_h, look.w - M, cursor, bg.0, bg.1, bg.2);
        draw_hline(&layer, &look, M, look.w - M, cursor - row_h);

        // ── Thumbnail ──────────────────────────────────────────────────────────
        let rel_native = rel.replace('/', std::path::MAIN_SEPARATOR_STR);
        let file_path  = src_path.join(&rel_native);
        let ext = Path::new(&meta.name)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        draw_thumb(&doc, &layer, &file_path, &ext, cursor, row_h, bg);

        // ── Vertical position for one-line text in this row ────────────────────
        set_color(&layer, look.text);
        let ty = cursor - row_h / 2.0 - 1.5;

        // ── Status column (OK / ERR) ───────────────────────────────────────────
        if let Some(ok) = verify_ok {
            let (label, (r, g, b)) = if *ok {
                if look.dark { ("OK", (0.35_f32, 0.80_f32, 0.45_f32)) } else { ("OK", (0.15_f32, 0.55_f32, 0.20_f32)) }
            } else if look.dark {
                ("ERR", (1.0_f32, 0.40_f32, 0.35_f32))
            } else {
                ("ERR", (0.75_f32, 0.10_f32, 0.10_f32))
            };
            layer.set_fill_color(Color::Rgb(Rgb::new(r, g, b, None)));
            crate::pdf_fonts::put_text(&layer, label, FS_CELL + 1.0, Mm(M + TW + 3.0), Mm(ty), &font_reg);
            set_color(&layer, look.text);
        }

        if let Some(st) = &stack {
            st.draw_row(&layer, &look, &font_reg, &font_bold, meta, hash, cursor);
            cursor -= row_h;
            file_row_i += 1;
            continue;
        }

        // ── Data columns ───────────────────────────────────────────────────────
        let mut tx = table.data_x();
        for (c, w) in table.columns.iter().zip(table.widths.iter()) {
            let (line1, line2) = wrap_text((c.value)(meta), *w - COL_GAP + 0.3, table.fs_cell);
            match line2 {
                Some(line2) => {
                    crate::pdf_fonts::put_text(&layer, &line1, table.fs_cell, Mm(tx), Mm(ty + 2.2), &font_reg);
                    crate::pdf_fonts::put_text(&layer, &line2, table.fs_cell, Mm(tx), Mm(ty - 1.5), &font_reg);
                }
                None => {
                    crate::pdf_fonts::put_text(&layer, &line1, table.fs_cell, Mm(tx), Mm(ty), &font_reg);
                }
            }
            tx += w;
        }

        // ── Hash column: full digest, same layout on every row ─────────────────
        if !table.hash_col.is_empty() && !hash.is_empty() {
            let (fs, split) = table.hash_style;
            if split {
                let (l1, l2) = split_hash(hash);
                crate::pdf_fonts::put_text(&layer, &l1, fs, Mm(tx), Mm(ty + 2.2), &font_reg);
                crate::pdf_fonts::put_text(&layer, &l2, fs, Mm(tx), Mm(ty - 1.5), &font_reg);
            } else {
                crate::pdf_fonts::put_text(&layer, hash, fs, Mm(tx), Mm(ty), &font_reg);
            }
        }

        cursor -= row_h;
        file_row_i += 1;
    }

    // ════════════════════════════════════════════════════════════════════════════
    // FOOTERS — one per page, drawn after all rows are placed
    // ════════════════════════════════════════════════════════════════════════════
    //
    // Footers contain "Page N / M" where M = total page count. We only know M
    // after all data rows have been placed (adding a row may start a new page).
    // So we draw footers in a second pass over all pages.
    //
    // `pages.iter().enumerate()` yields `(0-based_index, &(PdfPageIndex, PdfLayerIndex))`.
    // `page_i + 1` converts to 1-based page numbers for display.
    for (page_i, (pi, li)) in pages.iter().enumerate() {
        let layer = doc.get_page(*pi).get_layer(*li);
        // `*pi` and `*li` : dereference the references from `pages.iter()`.
        draw_footer(&layer, &look, &font_reg, page_i + 1, pages.len(), entries.len());
    }

    // ════════════════════════════════════════════════════════════════════════════
    // SAVE — write the PDF to disk
    // ════════════════════════════════════════════════════════════════════════════
    //
    // `dst_dir.join(…)` : appends the filename to the destination directory path.
    // `File::create(path)?` : creates (or overwrites) the file. The `?` operator
    //   propagates the `io::Error` to the caller if the file cannot be created.
    // `BufWriter::new(file)` : buffers writes. printpdf's `doc.save()` internally
    //   calls `write()` many times; without BufWriter each call would be a syscall.
    // `doc.save(&mut wr)` : serialises the PDF document to the writer.
    //   Returns `Result<(), printpdf::Error>`.
    // `.map_err(|e| std::io::Error::new(…, e.to_string()))` :
    //   converts `printpdf::Error` to `std::io::Error` so the return type is
    //   consistent: `std::io::Result<()>` throughout this file.
    let path   = if timestamp.is_empty() {
        dst_dir.join(format!("{}.pdf", report_name))
    } else {
        dst_dir.join(format!("{}_{}.pdf", report_name, timestamp))
    };
    let mut wr = BufWriter::new(File::create(path)?);
    doc.save(&mut wr)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    Ok(()) // Signal success to the caller (`copy_engine::run`)
}

// ── Header drawing ────────────────────────────────────────────────────────────

/// Draws the report header and returns the Y position where the rule should be drawn.
///
/// ## Layout
///
/// ```text
/// ┌──────────────────────────────────────────────────────────────────────────────┐
/// │ [Logo]  (top-left, optional, max 30×12 mm)                                  │
/// │ COMPANY NAME  (bold, left-aligned)                                           │
/// │ Contact / Email / Tel  (grey, one line, left-aligned)                        │
/// │                                                                              │
/// │                    PROJECT NAME  (bold, underlined, centered)                │
/// │               Backup Report – YYYY-MM-DD at HH:MM:SS  (bold, centered)      │
/// │              Source : /path/… – 2.34 GB  (grey, centered)                   │
/// │                  Destination 1 : /path/…  (grey, centered)                  │
/// └──────────────────────────────────────────────────────────────────────────────┘
/// ```
fn draw_header(
    layer:           &PdfLayerReference,
    look:            &Look,
    bold:            &IndirectFontRef,
    reg:             &IndirectFontRef,
    src_path:        &Path,
    src_total_bytes: u64,
    now:             &str,
    settings:        &Settings,
    destinations:    &[PathBuf],
) -> f32 {
    let top_y = look.h - M - 4.0;
    let mut ly = top_y;

    // ── LEFT BLOCK — Logo + Company + Contact (drawn first) ──────────────────

    if !settings.logo_path.is_empty() {
        if let Ok(dyn_img) = ::image::open(&settings.logo_path) {
            let rgb = rgba_on_bg(dyn_img.into_rgba8(), look.page);
            let (iw, ih) = (rgb.width() as f32, rgb.height() as f32);
            const LW: f32 = 30.0;
            const LH: f32 = 12.0;
            let scale = (LW / iw).min(LH / ih).min(1.0);
            let dw = iw * scale;
            let dh = ih * scale;
            let dpi: f32 = 96.0;
            let px_per_mm = dpi / 25.4;
            let xobj = ImageXObject {
                width:              Px(iw as usize),
                height:             Px(ih as usize),
                color_space:        ColorSpace::Rgb,
                bits_per_component: ColorBits::Bit8,
                interpolate:        true,
                image_data:         rgb.into_raw(),
                image_filter:       None,
                smask:              None,
                clipping_bbox:      None,
            };
            Image::from(xobj).add_to_layer(layer.clone(), ImageTransform {
                translate_x: Some(Mm(M)),
                translate_y: Some(Mm(ly - dh)),
                scale_x:     Some(dw / (iw / px_per_mm)),
                scale_y:     Some(dh / (ih / px_per_mm)),
                rotate:      None,
                dpi:         Some(dpi),
            });
            ly -= dh + 7.0;
        }
    }

    if !settings.company.is_empty() {
        set_color(layer, look.text);
        crate::pdf_fonts::put_text(&layer, settings.company.to_uppercase(), FS_TITLE, Mm(M), Mm(ly), bold);
        ly -= 5.0;
    }

    let contact_line: String = [
        settings.contact_name.as_str(),
        settings.email.as_str(),
        settings.phone.as_str(),
    ]
    .iter()
    .filter(|s| !s.is_empty())
    .cloned()
    .collect::<Vec<_>>()
    .join(" / ");

    if !contact_line.is_empty() {
        set_color(layer, look.text_mid);
        crate::pdf_fonts::put_text(&layer, &contact_line, FS_SUB, Mm(M), Mm(ly), reg);
        ly -= 4.5;
    }

    // ── CENTER BLOCK — Project name + report info (starts below left block) ──

    // 5 mm gap between contact line and project title.
    let mut cy = ly - 5.0;


    // PROJECT NAME — centered, bold, underlined
    if !settings.project_title.is_empty() {
        let project_text = settings.project_title.to_uppercase();
        set_color(layer, look.strong);
        let text_w = text_width_mm(&project_text, FS_TITLE + 2.0, true);
        let cx = ((look.w / 2.0) - text_w / 2.0).max(M);
        crate::pdf_fonts::put_text(&layer, &project_text, FS_TITLE + 2.0, Mm(cx), Mm(cy), bold);
        // Manual underline: thin filled rect 0.8 mm below baseline
        let k = look.strong;
        fill_rect(layer, cx, cy - 1.3, (cx + text_w).min(look.w - M), cy - 0.7, k.0, k.1, k.2);
        cy -= 7.0;
    }

    // "Backup Report – YYYY-MM-DD at HH:MM:SS" — bold, centered
    let report_line = format!("Backup Report  –  {}", now);
    set_color(layer, look.text);
    let rw = text_width_mm(&report_line, FS_TITLE - 3.0, true);
    let rx = ((look.w / 2.0) - rw / 2.0).max(M);
    crate::pdf_fonts::put_text(&layer, &report_line, FS_TITLE - 3.0, Mm(rx), Mm(cy), bold);
    cy -= 5.5;

    // "Source : /path – size" — regular, centered
    let src_str  = src_path.to_string_lossy().to_string();
    let size_str = crate::metadata::format_size(src_total_bytes);
    let line_w   = look.w - 2.0 * M;
    let src_line = path_line("Source : ", &src_str, &format!("  –  {}", size_str), line_w, FS_SUB);
    set_color(layer, look.text_mid);
    let sw = text_width_mm(&src_line, FS_SUB, false);
    let sx = ((look.w / 2.0) - sw / 2.0).max(M);
    crate::pdf_fonts::put_text(&layer, &src_line, FS_SUB, Mm(sx), Mm(cy), reg);
    cy -= 4.5;

    // Destinations — regular, centered, slightly smaller
    for (i, dst) in destinations.iter().enumerate() {
        let dst_str  = dst.to_string_lossy().to_string();
        let dst_line = path_line(&format!("Destination {} : ", i + 1), &dst_str, "", line_w, FS_SUB - 0.5);
        let dw = text_width_mm(&dst_line, FS_SUB - 0.5, false);
        let dx = ((look.w / 2.0) - dw / 2.0).max(M);
        crate::pdf_fonts::put_text(&layer, &dst_line, FS_SUB - 0.5, Mm(dx), Mm(cy), reg);
        cy -= 4.0;
    }

    cy - 3.0
}

/// Returns the rendered width in mm for a string in Helvetica (or Helvetica-Bold)
/// using the official Adobe AFM glyph-width table (units/1000 em).
/// Fallback for non-ASCII characters: 600 units (reasonable Latin average).
fn text_width_mm(text: &str, font_size_pt: f32, bold: bool) -> f32 {
    // The real fonts of the report (Noto Sans + fallbacks) when installed;
    // the Helvetica AFM table below otherwise (unit tests).
    if let Some(w) = crate::pdf_fonts::width_mm(text, font_size_pt, bold) { return w; }
    // AFM widths for codepoints 32–126 (space → tilde), Helvetica regular then bold.
    #[rustfmt::skip]
    const REG: [u16; 95] = [
    //  sp   !    "    #    $    %    &    '    (    )    *    +    ,    -    .    /
        278, 278, 355, 556, 556, 889, 667, 222, 333, 333, 389, 584, 278, 333, 278, 278,
    //  0    1    2    3    4    5    6    7    8    9
        556, 556, 556, 556, 556, 556, 556, 556, 556, 556,
    //  :    ;    <    =    >    ?    @
        278, 278, 584, 584, 584, 556,1015,
    //  A    B    C    D    E    F    G    H    I    J    K    L    M    N    O    P    Q    R    S    T    U    V    W    X    Y    Z
        667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611,
    //  [    \    ]    ^    _    `
        278, 278, 278, 469, 556, 222,
    //  a    b    c    d    e    f    g    h    i    j    k    l    m    n    o    p    q    r    s    t    u    v    w    x    y    z
        556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500,
    //  {    |    }    ~
        334, 260, 334, 584,
    ];
    #[rustfmt::skip]
    const BOLD: [u16; 95] = [
    //  sp   !    "    #    $    %    &    '    (    )    *    +    ,    -    .    /
        278, 333, 474, 556, 556, 889, 722, 278, 333, 333, 389, 584, 278, 333, 278, 278,
    //  0    1    2    3    4    5    6    7    8    9
        556, 556, 556, 556, 556, 556, 556, 556, 556, 556,
    //  :    ;    <    =    >    ?    @
        333, 333, 584, 584, 584, 611, 975,
    //  A    B    C    D    E    F    G    H    I    J    K    L    M    N    O    P    Q    R    S    T    U    V    W    X    Y    Z
        722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611,
    //  [    \    ]    ^    _    `
        333, 278, 333, 584, 556, 278,
    //  a    b    c    d    e    f    g    h    i    j    k    l    m    n    o    p    q    r    s    t    u    v    w    x    y    z
        611, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500,
    //  {    |    }    ~
        389, 280, 389, 584,
    ];
    let table = if bold { &BOLD } else { &REG };
    let units: f32 = text.chars().map(|c| {
        let cp = c as u32;
        if cp >= 32 && cp <= 126 { table[(cp - 32) as usize] as f32 } else { 600.0 }
    }).sum();
    units / 1000.0 * font_size_pt * 0.3528
}

/// `prefix + path + suffix`, the path cut from the left ("…tail") until the
/// line is at most `max_w` wide.
fn path_line(prefix: &str, path: &str, suffix: &str, max_w: f32, fs: f32) -> String {
    let mut n = path.chars().count();
    loop {
        let line = format!("{}{}{}", prefix, truncate_path_tail(path, n), suffix);
        if n == 0 || text_width_mm(&line, fs, false) <= max_w { return line; }
        n -= 1;
    }
}

/// Truncates a path string to `max_chars` by keeping the tail, prefixed with "…".
fn truncate_path_tail(path: &str, max_chars: usize) -> String {
    let n = path.chars().count();
    if n <= max_chars { return path.to_string(); }
    // Keep the last `max_chars` characters. Counting in chars (not bytes) so
    // the cut never falls inside a multi-byte UTF-8 character (accents…).
    let tail: String = path.chars().skip(n - max_chars).collect();
    format!("…{}", tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(meta: FileMeta, hash: &str) -> (FileMeta, String, String, Option<bool>) {
        (meta, hash.to_string(), "a".into(), Some(true))
    }
    /// A clip with every column filled.
    fn full_meta() -> FileMeta {
        FileMeta {
            name: "A001C003_240101_R1AB.MXF".into(), file_type: "MXF".into(), size_human: "396.2 MB".into(),
            resolution: "8192x4320".into(), codec: "ProRes 4444 XQ".into(), duration: "01:02:03".into(),
            bit_depth: "12 bit".into(), chroma: "RAW".into(), color_space: "S-Gamut3.Cine".into(),
            transfer: "Canon Log 2".into(), camera: "Sony (Atomos Shogun7)".into(), iso: "12800".into(),
            white_balance: "5600K".into(), audio_codec: "PCM float".into(), audio_bit_depth: "32 bit".into(),
            sample_rate: "44.1 kHz".into(), audio_channels: "4 ch (4 × mono)".into(),
            reel: "A001_R1AB".into(),
        }
    }
    fn table(entries: &[(FileMeta, String, String, Option<bool>)]) -> Table<'static> {
        Table::new(entries, &Settings::default(), "MD5", A4_LONG)
    }

    #[test]
    fn tables_fit_the_page_without_cutting_words() {
        let name_only = FileMeta { name: "a.txt".into(), ..Default::default() };
        for (meta, hash) in [
            (full_meta(), "b".repeat(32)), (full_meta(), format!("c4{}", "M".repeat(88))),
            (full_meta(), String::new()), (name_only, "d".repeat(40)),
        ] {
            let e = [entry(meta, &hash)];
            let t = table(&e);
            let right = t.data_x() + t.widths.iter().sum::<f32>() + t.hash_w;
            assert!(right <= A4_LONG - M + 0.1, "{right}");
            for (c, w) in t.columns.iter().zip(&t.widths) {
                let v = (c.value)(&e[0].0);
                let (l1, l2) = wrap_text(v, *w - COL_GAP + 0.3, t.fs_cell);
                let shown = format!("{l1}{}", l2.unwrap_or_default());
                assert_eq!(shown.replace(' ', ""), v.replace(' ', ""), "column {}: {w} mm", c.csv_label);
            }
            let (fs, split) = t.hash_style;
            let (l1, l2) = split_hash(&hash);
            assert_eq!(format!("{l1}{l2}"), hash);
            let line = if split { text_width_mm(&l1, fs, false) } else { text_width_mm(&hash, fs, false) };
            assert!(line <= t.hash_w, "{line} > {}", t.hash_w);
        }
    }

    #[test]
    fn all_hashes_of_a_report_share_one_layout() {
        // A narrow and a wide MD5: the widest decides, for both. With few
        // columns there is room for one line at full size.
        let clip = FileMeta { name: "a.mov".into(), ..Default::default() };
        let t = table(&[entry(clip.clone(), &"f".repeat(32)), entry(clip.clone(), &"b".repeat(32))]);
        assert_eq!(t.hash_style, (FS_CELL, false));
        // SHA-1 and C4 always take two lines; no hash at all is fine too.
        assert!(table(&[entry(clip.clone(), &format!("c4{}", "5".repeat(88)))]).hash_style.1);
        assert_eq!(table(&[entry(clip, "")]).hash_style, (FS_CELL, false));
    }

    #[test]
    fn clip_respects_measured_width() {
        use super::{clip, text_width_mm};
        let name = "A001C003_240101_R1AB_EXTRA_LONG_NAME.MXF";
        let c = clip(name, 30.0, 6.5);
        assert!(text_width_mm(&c, 6.5, false) <= 30.0 + 1e-3, "{c}");
        assert!(c.ends_with('…'));
        assert_eq!(clip("short", 30.0, 6.5), "short");
    }

    #[test]
    fn portrait_cells_fit_their_column() {
        let s = Settings { report_layout: "portrait".into(), ..Settings::default() };
        let e = [entry(full_meta(), &format!("c4{}", "M".repeat(88))), entry(full_meta(), &"b".repeat(32))];
        let st = Stack::new(&e, &s, "C4", A4_SHORT);
        let last = st.blocks.last().unwrap();
        assert!(last.x + last.w <= A4_SHORT - M + 0.1);
        assert_eq!(st.blocks.iter().map(|b| b.group.name()).collect::<Vec<_>>(), ["File", "Picture", "Sound"]);
        for b in &st.blocks {
            for l in st.lines(b, &e[0].0, &e[0].1) {
                let w = text_width_mm(&l.text, l.fs, l.name);
                let room = if l.name { b.w - COL_GAP } else { b.value_w() };
                assert!(w <= room + 0.01, "{}: {w} > {room}", l.text);
            }
        }
        // Every value is shown, whole.
        let file = &st.blocks[0];
        let shown: String = st.lines(file, &e[0].0, &e[0].1).iter().map(|l| l.text.as_str()).collect();
        assert!(shown.contains(&e[0].1));
        assert!(st.row_height(&e[0].0, &e[0].1) >= RH);
    }

    #[test]
    fn wrap_lines_keeps_every_character() {
        for t in ["A001C003_240101_R1AB_EXTRA_LONG_NAME.MXF", "4 ch (4 × mono)", "x", ""] {
            let lines = wrap_lines(t, 12.0, 6.5, false);
            assert_eq!(lines.concat().replace(' ', ""), t.replace(' ', ""));
            for l in &lines { assert!(text_width_mm(l, 6.5, false) <= 12.0 || l.chars().count() == 1); }
        }
        assert_eq!(split_parts("abcdef", 2), ["abc", "def"]);
        assert_eq!(split_parts("abcde", 2), ["abc", "de"]);
    }

    /// Writes PDF and HTML reports of a folder in the four layouts / themes:
    /// `BARTLEBY_REPORT_SRC=… BARTLEBY_REPORT_DST=… cargo test report_fixture -- --ignored`
    #[test]
    #[ignore]
    fn report_fixture() {
        let src = PathBuf::from(std::env::var("BARTLEBY_REPORT_SRC").expect("BARTLEBY_REPORT_SRC"));
        let dst = PathBuf::from(std::env::var("BARTLEBY_REPORT_DST").expect("BARTLEBY_REPORT_DST"));
        std::fs::create_dir_all(&dst).unwrap();
        fn walk(dir: &Path, root: &Path, out: &mut Vec<(FileMeta, String, String, Option<bool>)>) {
            let mut items: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
            items.sort();
            for p in items {
                if p.is_dir() { walk(&p, root, out); continue; }
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((crate::metadata::extract(&p), "0123456789abcdef0123456789abcdef".into(), rel, Some(true)));
            }
        }
        let mut entries = Vec::new();
        walk(&src, &src, &mut entries);
        let total = entries.len() as u64;
        for layout in ["landscape", "portrait"] {
            for theme in ["light", "dark"] {
                let s = Settings {
                    report_layout: layout.into(), report_theme: theme.into(),
                    project_title: "Fixture".into(), company: "Bartleby".into(), ..Settings::default()
                };
                let name = format!("{layout}_{theme}");
                write_pdf(&dst, &name, "", &src, total, &[dst.clone()], &entries, &s, "MD5",
                          "A <b>bold</b> comment", "Paris").unwrap();
                crate::html_report::write_html(&dst, &name, "", &src, total, &[dst.clone()], &entries, &s, "MD5",
                          "A <b>bold</b> comment", "Paris").unwrap();
            }
        }
    }

    #[test]
    fn truncate_path_tail_handles_multibyte_paths() {
        let p = format!("/Volumes/Tournage été/{}", "é".repeat(300));
        let t = truncate_path_tail(&p, 50);
        assert_eq!(t.chars().count(), 51); // "…" + 50
        assert!(t.ends_with("éé"));
        assert_eq!(truncate_path_tail("/court", 50), "/court");
    }
}

/// Draws the dark blue column header band with white labels, and advances `cursor`.
///
/// Called once per page: on page 1 from `write_pdf`, and at the top of each
/// subsequent page after a page break.
///
/// ### `cursor: &mut f32` — mutable reference parameter
/// This is one of Rust's most important concepts for Rust learners:
/// - `&f32` : shared (immutable) reference — "I borrow this, I won't change it".
/// - `&mut f32` : exclusive (mutable) reference — "I borrow this and may modify it".
/// Calling `*cursor -= hh + 1.0` modifies the caller's variable in place.
/// This is the Rust equivalent of passing a pointer to a float in C.
fn draw_col_headers(
    layer:   &PdfLayerReference,
    look:    &Look,
    bold:    &IndirectFontRef,
    table:   &Table,
    cursor:  &mut f32,
) {
    let accent1 = look.accent;
    // Group titles row (Picture / Sound), only when there is such a group.
    let spans = report_columns::group_spans(&table.columns);
    let has_groups = spans.iter().any(|(g, _)| !g.title().is_empty());
    let gh: f32 = if has_groups { 4.5 } else { 0.0 };
    // Header band height: 8 mm fits FS_HEAD (7 pt ≈ 2.5 mm) with ~2.7 mm top/bottom padding.
    let hh: f32 = 8.0 + gh;

    fill_rect(layer, M, *cursor - hh, look.w - M, *cursor,
              accent1.0, accent1.1, accent1.2);

    // Thin white lines between the groups.
    for x in table.group_starts() {
        let x = x - COL_GAP / 2.0;
        fill_rect(layer, x - 0.1, *cursor - hh, x + 0.1, *cursor, 1.0, 1.0, 1.0);
    }

    // White text on the accent band.
    set_color(layer, TEXT_WHITE);

    if has_groups {
        let gy = *cursor - 3.8;
        let mut x = table.data_x();
        let mut i = 0;
        for (group, n) in spans {
            let w: f32 = table.widths[i..i + n].iter().sum();
            let title = group.title().to_uppercase();
            let fs = FS_HEAD - 0.5;
            let tw = text_width_mm(&title, fs, true);
            let gx = (x + (w - COL_GAP - tw) / 2.0).max(x);
            if !title.is_empty() {
                crate::pdf_fonts::put_text(layer, &title, fs, Mm(gx), Mm(gy), bold);
            }
            x += w;
            i += n;
        }
    }

    // Vertical text baseline: 5.5 mm from the top of the labels row.
    let hy = *cursor - gh - 5.5;

    // "Preview" label for the thumbnail column — always present.
    crate::pdf_fonts::put_text(layer, "Preview", FS_HEAD, Mm(M + 1.5), Mm(hy), bold);
    if table.has_status {
        // The full word "Status" would not fit in the column at 7 pt.
        crate::pdf_fonts::put_text(layer, "St.", FS_HEAD, Mm(M + TW + 4.0), Mm(hy), bold);
    }

    let mut tx = table.data_x();
    let labels = table.columns.iter().map(|c| c.label).zip(table.widths.iter().copied())
        .chain((!table.hash_col.is_empty()).then_some((table.hash_col, table.hash_w)));
    for (name, w) in labels {
        // Shrink a label that is wider than its column (they overlapped the
        // next label: "Gamma/Log" over "Camera", "Sample Rate" over the hash).
        let lw = text_width_mm(name, 1.0, true);
        let fs = if lw > 0.0 { FS_HEAD.min((w - COL_GAP) / lw).max(4.0) } else { FS_HEAD };
        crate::pdf_fonts::put_text(layer, name, fs, Mm(tx), Mm(hy), bold);
        tx += w;
    }

    // Advance cursor past the band + 1 mm gap before the first data row.
    *cursor -= hh + 1.0;
}

/// Draws the page footer: a cyan rule, page number, file count, and app credit.
///
/// ### Why drawn after all rows?
/// The footer says "Page N / M". We only know M (total pages) after all data rows
/// have been placed. So footers are drawn in a separate pass at the end of `write_pdf`.
///
/// ### `crate::VERSION`
/// `crate::` refers to the root of the current crate (`main.rs`).
/// `VERSION` is a `pub const &str` defined there. Accessing it here avoids
/// duplicating the version string across multiple files.
fn draw_footer(
    layer:      &PdfLayerReference,
    look:       &Look,
    reg:        &IndirectFontRef,
    page_num:   usize,
    page_total: usize,
    file_count: usize,
) {
    let (accent1, w) = (look.accent, look.w);
    fill_rect(layer, M, M + 1.5, w - M, M + 2.2,
              accent1.0, accent1.1, accent1.2);

    // Switch to medium grey for footer text — secondary, non-distracting.
    // The tuple `(0.55, 0.55, 0.58)` is passed directly to `set_color`.
    set_color(layer, look.footer);

    // Page number: approximately centred on the page width.
    // `W / 2.0 - 8.0` : rough centring. A "Page X / Y" string is ~16 mm wide
    // at 6 pt, so we start 8 mm left of centre.
    let page_str = format!("Page {} / {}", page_num, page_total);
    crate::pdf_fonts::put_text(&layer, &page_str, 6.0, Mm(w / 2.0 - 8.0), Mm(M - 1.5), reg);

    // App credit: 4 mm below the page number, slightly smaller font.
    // Positioned at `M - 5.5` mm (close to the bottom margin).
    let made_str = format!("Made with Bartleby {}", crate::VERSION);
    crate::pdf_fonts::put_text(&layer, &made_str, 5.5, Mm(w / 2.0 - 14.0), Mm(M - 5.5), reg);

    // File count: right-aligned, shown only on the last page.
    // `page_num == page_total` : equality check. In Rust, `==` is used for all types;
    // there is no `===` (strict equality) — Rust has no implicit type coercion.
    if page_num == page_total {
        let count_str = format!("{} file(s)", file_count);
        crate::pdf_fonts::put_text(&layer, &count_str, 6.0, Mm(w - M - 20.0), Mm(M - 1.5), reg);
    }
}

// ── Table layout ──────────────────────────────────────────────────────────────

/// Space left between two columns (mm).
const COL_GAP: f32 = 1.5;
/// Widest a hash kept on one line can be (mm). Longer digests go to two lines.
const HASH_W: f32 = 45.0;
/// Smallest font at which a hash is still kept on one line; below it, the
/// whole column goes to two lines.
const FS_HASH_ONE_LINE_MIN: f32 = 5.0;
/// Smallest hash font on two lines (C4).
const FS_HASH_MIN: f32 = 3.5;
/// Smallest fonts of the values and of the column labels.
const FS_CELL_MIN:  f32 = 4.5;
const FS_LABEL_MIN: f32 = 5.0;

/// The table of one report: which columns, how wide, and how hashes are laid
/// out. Computed once from all the entries, so that every row agrees.
struct Table<'a> {
    columns:    Vec<&'static Column>,
    /// Width (mm) of each of `columns`.
    widths:     Vec<f32>,
    /// Font size of the values.
    fs_cell:    f32,
    /// Empty: no hash column.
    hash_col:   &'a str,
    hash_w:     f32,
    /// Font size, and whether hashes are split on two lines — the same for every
    /// row: the glyphs are not monospaced ("f" is half as wide as "b"), so
    /// deciding per row made some hashes wrap and others not. A hash is never
    /// shortened: a cut digest cannot be checked by hand.
    hash_style: (f32, bool),
    has_status: bool,
}

impl<'a> Table<'a> {
    fn new(
        entries:  &[(FileMeta, String, String, Option<bool>)],
        settings: &Settings,
        hash_col: &'a str,
        page_w:   f32,
    ) -> Self {
        let hash_col   = report_columns::hash_label(settings, hash_col);
        let columns    = report_columns::used(settings, entries.iter().map(|e| &e.0));
        let has_status = entries.iter().any(|(_, _, _, ok)| ok.is_some());

        // Each column has a natural width (longest value or label, up to its own
        // maximum) and a minimum one, where every value still fits on two
        // lines broken at a space or underscore: "MXF" or "5600K" is not cut.
        let sizes: Vec<(f32, f32)> = columns.iter().map(|c| {
            let mut natural = text_width_mm(c.label, FS_HEAD, true);
            let mut min     = text_width_mm(c.label, FS_LABEL_MIN, true);
            for e in entries {
                let v = (c.value)(&e.0);
                natural = natural.max(text_width_mm(v, FS_CELL, false));
                min = min.max(two_line_width(v, FS_CELL));
            }
            let natural = (natural + COL_GAP).min(c.width);
            (natural, (min + COL_GAP).min(natural))
        }).collect();

        // Hash column: on one line, or on two when the others need the room.
        let widest = |f: &dyn Fn(&str) -> f32| entries.iter().map(|e| f(&e.1)).fold(0.0_f32, f32::max);
        let one_line = widest(&|h| text_width_mm(h, 1.0, false));
        let half     = widest(&|h| {
            let (l1, l2) = split_hash(h);
            text_width_mm(&l1, 1.0, false).max(text_width_mm(&l2, 1.0, false))
        });
        let hash_label = text_width_mm(hash_col, FS_HEAD, true);
        let hash_size = |at_1pt: f32, fs_min: f32| if hash_col.is_empty() { (0.0, 0.0) } else {
            ((at_1pt * FS_CELL).max(hash_label) + COL_GAP, (at_1pt * fs_min).max(hash_label) + COL_GAP)
        };

        // Room left by the margins, the thumbnail and status columns. `t` is how
        // far each column can go from its minimum (0) to its natural width (1).
        let avail = (page_w - M) - (M + TW + 2.0) - if has_status { STATUS_W } else { 0.0 };
        let fill = |hash: (f32, f32)| {
            let natural = sizes.iter().map(|s| s.0).sum::<f32>() + hash.0;
            let min     = sizes.iter().map(|s| s.1).sum::<f32>() + hash.1;
            if natural <= avail { 1.0 } else { (avail - min) / (natural - min).max(0.01) }
        };
        let mut hash = hash_size(one_line, FS_HASH_ONE_LINE_MIN);
        let mut split = hash.1 > HASH_W; // SHA-1, C4
        if split || fill(hash) < 0.0 {
            split = true;
            hash  = hash_size(half, FS_HASH_MIN);
        }
        let t = fill(hash);
        // Even the minimum widths do not fit: smaller text. Few columns: spread
        // them a little.
        let natural_total = sizes.iter().map(|s| s.0).sum::<f32>() + hash.0;
        let min_total     = sizes.iter().map(|s| s.1).sum::<f32>() + hash.1;
        let k = if t < 0.0 { avail / min_total }
                else if natural_total > 0.0 { (avail / natural_total).clamp(1.0, 1.3) }
                else { 1.0 };
        let width = |(natural, min): (f32, f32)| (min + t.max(0.0) * (natural - min)) * k;
        let widths: Vec<f32> = sizes.iter().map(|s| width(*s)).collect();
        let hash_w  = width(hash);
        let fs_cell = (FS_CELL * k).clamp(FS_CELL_MIN, FS_CELL);

        let at_1pt = if split { half } else { one_line };
        let hash_fs = if at_1pt > 0.0 { ((hash_w - COL_GAP) / at_1pt).min(FS_CELL) } else { FS_CELL };
        let hash_style = (hash_fs, split);
        Table { columns, widths, fs_cell, hash_col, hash_w, hash_style, has_status }
    }

    /// X position of the first data column (after the thumbnail and status).
    fn data_x(&self) -> f32 {
        M + TW + 2.0 + if self.has_status { STATUS_W } else { 0.0 }
    }

    /// X positions where a new group of columns starts (Picture, Sound, hash).
    fn group_starts(&self) -> Vec<f32> {
        let mut xs = Vec::new();
        let mut x = self.data_x();
        for (i, w) in self.widths.iter().enumerate() {
            if i > 0 && self.columns[i].group != self.columns[i - 1].group { xs.push(x); }
            x += w;
        }
        if !self.hash_col.is_empty() && !self.columns.is_empty() { xs.push(x); }
        xs
    }
}

// ── Portrait layout ───────────────────────────────────────────────────────────
//
// A4 portrait has no room for one column per value. Each group (File, Picture,
// Sound) gets one column instead, with a line per value: label, then value.
//
// ```text
// Preview │ FILE                    │ PICTURE                 │ SOUND
// [thumb] │ A001C003_240101.MXF     │ Resolution  3840x2160   │ Codec        PCM
//         │ Type      MXF           │ Codec       ProRes 4444 │ Sample Rate  48 kHz
//         │ Size      396.2 MB      │ Gamut       S-Gamut3    │ Channels     2 ch
//         │ MD5       7f3c…         │ …                       │
// ```

/// Height of one line of a portrait cell (mm).
const STACK_LH: f32 = 3.0;
/// Least space above the first and below the last line of a portrait cell (mm).
const STACK_PAD: f32 = 2.2;
/// Font size of the labels of a portrait cell.
const FS_STACK_LABEL: f32 = 5.5;
/// Space between a label and its value (mm).
const LABEL_GAP: f32 = 1.5;
/// Widest a portrait column gets before the others share the room (mm).
const BLOCK_MAX_W: f32 = 90.0;

/// One column of a portrait report: a group, with a line per value.
struct Block {
    group:   report_columns::Group,
    columns: Vec<&'static Column>,
    /// The checksum is the last line of the File column.
    hash:    bool,
    x:       f32,
    w:       f32,
    /// Width of the widest label.
    label_w: f32,
}

impl Block {
    /// Width left for a value after its label.
    fn value_w(&self) -> f32 { (self.w - COL_GAP - self.label_w - LABEL_GAP).max(5.0) }
}

/// One line of a portrait cell.
struct StackLine<'a> {
    /// Shown on the first line of a value only.
    label: Option<&'a str>,
    text:  String,
    /// The file name: bold, over the whole width of the column.
    name:  bool,
    fs:    f32,
}

/// The table of a portrait report, computed once from all the entries.
struct Stack<'a> {
    blocks:     Vec<Block>,
    hash_col:   &'a str,
    has_status: bool,
    /// Hashes are cut in this many equal parts at this size — the same on
    /// every row, as in the landscape table, and never shortened.
    hash_parts: usize,
    hash_fs:    f32,
}

fn is_name(c: &Column) -> bool { c.csv_label == "Name" }

impl<'a> Stack<'a> {
    fn new(
        entries:  &[(FileMeta, String, String, Option<bool>)],
        settings: &Settings,
        hash_col: &'a str,
        page_w:   f32,
    ) -> Self {
        use report_columns::Group;
        let hash_col   = report_columns::hash_label(settings, hash_col);
        let columns    = report_columns::used(settings, entries.iter().map(|e| &e.0));
        let has_status = entries.iter().any(|(_, _, _, ok)| ok.is_some());
        let has_hash   = !hash_col.is_empty() && entries.iter().any(|e| !e.1.is_empty());

        let mut blocks: Vec<Block> = Vec::new();
        let mut i = 0;
        for (group, n) in report_columns::group_spans(&columns) {
            blocks.push(Block { group, columns: columns[i..i + n].to_vec(), hash: false, x: 0.0, w: 0.0, label_w: 0.0 });
            i += n;
        }
        if has_hash {
            match blocks.iter_mut().find(|b| b.group == Group::File) {
                Some(b) => b.hash = true,
                None => blocks.insert(0, Block {
                    group: Group::File, columns: Vec::new(), hash: true, x: 0.0, w: 0.0, label_w: 0.0,
                }),
            }
        }

        // Natural width: widest label + widest value; least: label + 18 mm.
        let widest_hash = entries.iter().map(|e| text_width_mm(&e.1, FS_CELL, false)).fold(0.0_f32, f32::max);
        let mut sizes: Vec<(f32, f32)> = Vec::new();
        for b in &mut blocks {
            let labels = b.columns.iter().filter(|c| !is_name(c)).map(|c| c.label)
                .chain(b.hash.then_some(hash_col));
            b.label_w = labels.map(|l| text_width_mm(l, FS_STACK_LABEL, false)).fold(0.0_f32, f32::max);
            let lead = b.label_w + LABEL_GAP;
            let mut natural = text_width_mm(b.group.name(), FS_HEAD, true);
            for e in entries {
                for c in &b.columns {
                    let v = (c.value)(&e.0);
                    natural = natural.max(if is_name(c) { text_width_mm(v, FS_CELL, true) }
                                          else { lead + text_width_mm(v, FS_CELL, false) });
                }
            }
            if b.hash { natural = natural.max(lead + widest_hash); }
            let natural = (natural + COL_GAP).min(BLOCK_MAX_W);
            sizes.push((natural, (lead + 18.0 + COL_GAP).min(natural)));
        }

        let x0    = M + TW + 2.0 + if has_status { STATUS_W } else { 0.0 };
        let avail = page_w - M - x0;
        let nat: f32 = sizes.iter().map(|s| s.0).sum();
        let min: f32 = sizes.iter().map(|s| s.1).sum();
        let widths: Vec<f32> = if nat <= avail {
            // Spread the room left over, in proportion.
            sizes.iter().map(|s| s.0 * avail / nat.max(0.01)).collect()
        } else if min <= avail {
            let t = (avail - min) / (nat - min).max(0.01);
            sizes.iter().map(|s| s.1 + t * (s.0 - s.1)).collect()
        } else {
            sizes.iter().map(|s| s.1 * avail / min).collect()
        };
        let mut x = x0;
        for (b, w) in blocks.iter_mut().zip(widths) {
            b.x = x;
            b.w = w;
            x += w;
        }

        // Hash: as many equal parts as the widest one needs.
        let (mut hash_parts, mut hash_fs) = (1, FS_CELL);
        if let Some(b) = blocks.iter().find(|b| b.hash) {
            let vw = b.value_w();
            hash_parts = ((widest_hash / vw).ceil() as usize).max(1);
            let part_w = entries.iter()
                .flat_map(|e| split_parts(&e.1, hash_parts))
                .map(|p| text_width_mm(&p, 1.0, false))
                .fold(0.0_f32, f32::max);
            if part_w > 0.0 { hash_fs = (vw / part_w).min(FS_CELL); }
        }
        Stack { blocks, hash_col, has_status, hash_parts, hash_fs }
    }

    /// Lines of one cell.
    fn lines(&self, b: &Block, meta: &FileMeta, hash: &str) -> Vec<StackLine<'_>> {
        let mut out = Vec::new();
        for c in &b.columns {
            let v = (c.value)(meta);
            if v.is_empty() { continue; }
            if is_name(c) {
                for t in wrap_lines(v, b.w - COL_GAP, FS_CELL, true) {
                    out.push(StackLine { label: None, text: t, name: true, fs: FS_CELL });
                }
            } else {
                for (i, t) in wrap_lines(v, b.value_w(), FS_CELL, false).into_iter().enumerate() {
                    out.push(StackLine { label: (i == 0).then_some(c.label), text: t, name: false, fs: FS_CELL });
                }
            }
        }
        if b.hash && !hash.is_empty() {
            for (i, t) in split_parts(hash, self.hash_parts).into_iter().enumerate() {
                out.push(StackLine { label: (i == 0).then_some(self.hash_col), text: t, name: false, fs: self.hash_fs });
            }
        }
        out
    }

    /// Height of the row of one file: its tallest cell, at least `RH`.
    fn row_height(&self, meta: &FileMeta, hash: &str) -> f32 {
        let n = self.blocks.iter().map(|b| self.lines(b, meta, hash).len()).max().unwrap_or(0);
        (n as f32 * STACK_LH + 2.0 * STACK_PAD).max(RH)
    }

    fn draw_row(
        &self,
        layer:  &PdfLayerReference,
        look:   &Look,
        reg:    &IndirectFontRef,
        bold:   &IndirectFontRef,
        meta:   &FileMeta,
        hash:   &str,
        cursor: f32,
    ) {
        let cells: Vec<Vec<StackLine>> = self.blocks.iter().map(|b| self.lines(b, meta, hash)).collect();
        let n = cells.iter().map(|c| c.len()).max().unwrap_or(0);
        let row_h = (n as f32 * STACK_LH + 2.0 * STACK_PAD).max(RH);
        // The lines of every cell start on the same baseline, the whole
        // block centred in the row.
        let top = cursor - (row_h - n as f32 * STACK_LH) / 2.0;
        for (i, (b, lines)) in self.blocks.iter().zip(&cells).enumerate() {
            if i > 0 {
                let x = b.x - COL_GAP / 2.0;
                let r = look.rule;
                fill_rect(layer, x - 0.1, cursor - row_h + 1.5, x + 0.1, cursor - 1.5, r.0, r.1, r.2);
            }
            for (j, l) in lines.iter().enumerate() {
                let y = top - (j as f32 + 1.0) * STACK_LH + 0.8;
                if let Some(label) = l.label {
                    set_color(layer, look.text_mid);
                    crate::pdf_fonts::put_text(layer, label, FS_STACK_LABEL, Mm(b.x), Mm(y), reg);
                }
                set_color(layer, look.text);
                let x = if l.name { b.x } else { b.x + b.label_w + LABEL_GAP };
                crate::pdf_fonts::put_text(layer, &l.text, l.fs, Mm(x), Mm(y), if l.name { bold } else { reg });
            }
        }
    }
}

/// Column headers of a portrait report: one title per group.
fn draw_stack_headers(
    layer:  &PdfLayerReference,
    look:   &Look,
    bold:   &IndirectFontRef,
    stack:  &Stack,
    cursor: &mut f32,
) {
    let hh: f32 = 8.0;
    let a = look.accent;
    fill_rect(layer, M, *cursor - hh, look.w - M, *cursor, a.0, a.1, a.2);
    for b in stack.blocks.iter().skip(1) {
        let x = b.x - COL_GAP / 2.0;
        fill_rect(layer, x - 0.1, *cursor - hh, x + 0.1, *cursor, 1.0, 1.0, 1.0);
    }
    set_color(layer, TEXT_WHITE);
    let hy = *cursor - 5.5;
    crate::pdf_fonts::put_text(layer, "Preview", FS_HEAD, Mm(M + 1.5), Mm(hy), bold);
    if stack.has_status {
        crate::pdf_fonts::put_text(layer, "St.", FS_HEAD, Mm(M + TW + 4.0), Mm(hy), bold);
    }
    for b in &stack.blocks {
        crate::pdf_fonts::put_text(layer, b.group.name().to_uppercase(), FS_HEAD, Mm(b.x), Mm(hy), bold);
    }
    *cursor -= hh + 1.0;
}

/// `text` on as many lines of width `w` as it needs, broken at a space or
/// after an underscore when there is one, else where the line is full.
fn wrap_lines(text: &str, w: f32, fs: f32, bold: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if text_width_mm(rest, fs, bold) <= w { out.push(rest.to_string()); break; }
        let mut end = 0;
        for (i, c) in rest.char_indices() {
            let e = i + c.len_utf8();
            if text_width_mm(&rest[..e], fs, bold) > w { break; }
            end = e;
        }
        if end == 0 { end = rest.chars().next().map_or(rest.len(), char::len_utf8); }
        let search_end = end + usize::from(rest[end..].starts_with(' '));
        let split = rest[..search_end].rfind([' ', '_'])
            .map(|i| if rest[i..].starts_with('_') { i + 1 } else { i })
            .filter(|&i| i > 0)
            .unwrap_or(end);
        out.push(rest[..split].trim_end().to_string());
        rest = rest[split..].trim_start();
    }
    out
}

/// `text` cut in `n` parts of (almost) equal length.
fn split_parts(text: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() { return Vec::new(); }
    let n = n.clamp(1, chars.len());
    let size = (chars.len() + n - 1) / n;
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

/// Returns a `(directory, filename)` sort key for a relative path, lower-cased.
/// Used to sort entries by directory then filename, case-insensitively.
fn sort_key_for_rel(rel: &str) -> (String, String) {
    let p = Path::new(rel);
    let dir = p.parent()
        .map(|parent| parent.to_string_lossy().replace('\\', "/").to_lowercase())
        .unwrap_or_default();
    let name = p.file_name()
        .map(|n| n.to_string_lossy().to_string().to_lowercase())
        .unwrap_or_default();
    (dir, name)
}

/// Draws an outlined folder icon centred at `(cx, cy)`, matching the app's ico-folder SVG path.
///
/// The original SVG (viewBox 0 0 24 24) occupies x∈[3,21] y∈[5,20] (18×15 units).
/// Points are scaled uniformly to fit inside an 11×9 mm bounding box, then mapped to
/// printpdf's Y-up coordinate system (SVG y=20 → PDF y_bottom, SVG y=5 → PDF y_top).
fn draw_folder_icon_pdf(
    layer: &PdfLayerReference,
    cx: f32, cy: f32,
    r: f32, g: f32, b: f32,
) {
    let svg_w: f32 = 18.0; // SVG width of shape (x: 21-3)
    let svg_h: f32 = 15.0; // SVG height of shape (y: 20-5)
    let max_w: f32 = 11.0; // bounding box width  (mm)
    let max_h: f32 =  9.0; // bounding box height (mm)
    let scale  = (max_w / svg_w).min(max_h / svg_h);

    let ox = cx - (svg_w * scale) / 2.0; // bottom-left x
    let oy = cy - (svg_h * scale) / 2.0; // bottom-left y (PDF Y-up)

    // Maps an SVG (xs, ys) coordinate to a PDF Point.
    // Y is flipped: SVG y=20 (bottom of shape) maps to PDF oy (bottom of icon).
    let pt = |xs: f32, ys: f32| -> (Point, bool) {
        (Point::new(Mm(ox + (xs - 3.0) * scale), Mm(oy + (20.0 - ys) * scale)), false)
    };

    // Simplified 7-point polygon — straight-line approximation of the SVG arcs:
    //   bottom-left → bottom-right → body upper-right
    //   → tab/body join → fold crease → tab top-left → body upper-left
    let pts = vec![
        pt( 3.0, 20.0), // body bottom-left
        pt(21.0, 20.0), // body bottom-right
        pt(21.0,  7.0), // body upper-right
        pt(12.5,  7.0), // where tab joins body
        pt(10.5,  5.0), // fold crease (angled top of tab)
        pt( 5.0,  5.0), // tab upper-left
        pt( 3.0,  7.0), // body upper-left
    ];

    layer.set_outline_color(Color::Rgb(Rgb::new(r, g, b, None)));
    layer.set_outline_thickness(1.2_f32);
    layer.add_polygon(Polygon {
        rings:         vec![pts],
        mode:          PaintMode::Stroke,
        winding_order: WindingOrder::NonZero,
    });
}

/// Draws a full-width directory separator row: light background, folder icon, directory label.
fn draw_dir_separator(
    layer:   &PdfLayerReference,
    look:    &Look,
    bold:    &IndirectFontRef,
    dir:     &str,
    cursor:  f32,
) {
    let (accent1, d) = (look.accent, look.dir_bg);
    fill_rect(layer, M, cursor - look.dir_h, look.w - M, cursor, d.0, d.1, d.2);
    draw_hline(layer, look, M, look.w - M, cursor - look.dir_h);
    let icon_cx = M + 1.0 + TW / 2.0;
    let icon_cy = cursor - look.dir_h / 2.0;
    draw_folder_icon_pdf(layer, icon_cx, icon_cy, accent1.0, accent1.1, accent1.2);
    set_color(layer, look.text);
    let ty = cursor - look.dir_h / 2.0 - 1.5;
    crate::pdf_fonts::put_text(&layer, dir, FS_HEAD + 0.5, Mm(M + TW + 3.0), Mm(ty), bold);
}

// ── Thumbnail dispatch ────────────────────────────────────────────────────────

/// Draws the best available thumbnail for `path` in the leftmost cell of a data row.
///
/// Works through a priority chain, falling back to the next strategy if the current
/// one fails (file not decodable, external tool not installed, etc.):
///
/// 1. **Image files** (`IMAGE_EXTS`) — try `image::open` directly.
///    Works for: JPEG, PNG, TIFF, WebP, BMP, GIF. Fails for most RAW formats.
/// 2. **Video files** (`VIDEO_EXTS`) — extract a frame at t=1 s via `ffmpeg`.
///    Works for any format `ffmpeg` can decode (H.264, ProRes, MXF, R3D, BRAW…).
/// 3. **Audio files** (`AUDIO_EXTS`) — render a waveform PNG via `ffmpeg showwavespic`.
///    Works for: WAV, FLAC, MP3, AIFF, AAC, ALAC…
/// 4. **All other files** — try to get the OS MIME icon via `python3 + gi`.
///    Falls back to a small coloured rectangle if `python3` or `gi` is unavailable.
///
/// ### Thumbnail cell geometry
/// ```text
/// row_y ──────────────────────────── ← top of row (= cursor at draw time)
///          ┌────────────────────┐
///          │   thumbnail image  │   vertically centred: y = row_y - RH + (RH-TH)/2
///          └────────────────────┘
/// row_y - RH ─────────────────────── ← bottom of row
/// ```
fn draw_thumb(
    doc:   &PdfDocumentReference,
    layer: &PdfLayerReference,
    path:  &Path,
    ext:   &str,
    row_y: f32,
    row_h: f32,
    bg:    (f32, f32, f32),   // row background colour for alpha compositing
) {
    // X position: M (left margin) + 1 mm inset so the image doesn't touch the row rule.
    let x = M + 1.0;
    // Y position: vertically centred within the row.
    // `row_y - RH` = bottom of row. `(RH - TH) / 2.0` = top/bottom padding.
    // Together: `row_y - RH + (RH - TH) / 2.0` = bottom of the thumbnail cell.
    let y = row_y - row_h + (row_h - TH) / 2.0;

    // `.contains(&ext.as_ref())` :
    //   `IMAGE_EXTS` is `&[&str]`. `.contains(item)` checks if any element equals `item`.
    //   `ext.as_ref()` converts `&String` to `&str` (via the `AsRef<str>` trait).
    //   Since `ext` is already `&str` (from the caller), this is a no-op here,
    //   but it is written defensively for clarity.
    // One frame of an image sequence: icon only (see SEQUENCE_EXTS).
    let is_sequence_frame = crate::metadata::SEQUENCE_EXTS.contains(&ext.as_ref());
    if !is_sequence_frame && crate::metadata::IMAGE_EXTS.contains(&ext.as_ref()) {
        // Load as RGBA so we can composite the alpha channel onto the row background.
        // This avoids a black or white halo: transparent pixels take the row colour
        // (light grey for even rows, white for odd rows).
        let rgba_opt = ::image::open(path).ok().map(|i|
            i.resize(224, 144, FilterType::Triangle).into_rgba8()
        );
        if let Some(rgba) = rgba_opt {
            // `rgba_on_bg` composites RGBA onto the row background colour,
            // producing a plain RGB image ready for embedding.
            let rgb = rgba_on_bg(rgba, bg);
            embed_rgb(doc, layer, rgb, None, x, y, TW, TH);
            return;
        }
        // Fall through if the image could not be loaded (e.g. unsupported RAW).
    }
    if !is_sequence_frame && crate::metadata::VIDEO_EXTS.contains(&ext.as_ref()) {
        if let Some(rgb) = video_frame(path) {
            embed_rgb(doc, layer, rgb, None, x, y, TW, TH);
            return;
        }
    }
    if !is_sequence_frame && crate::metadata::AUDIO_EXTS.contains(&ext.as_ref()) {
        if let Some(rgb) = audio_wave(path, bg) {
            embed_rgb(doc, layer, rgb, None, x, y, TW, TH);
            return;
        }
    }
    // All strategies failed (or the extension matches none of the lists).
    // Show an OS MIME icon or a coloured rectangle.
    draw_file_icon(doc, layer, ext, x, y, bg);
}

/// Loads a still image and resizes it to at most 224×144 px for thumbnail use.
///
/// Returns `None` if the file cannot be opened or the format is not supported.
///
/// ### `::image::open(path)`
/// `::image` refers to the external `image` crate. The `::` prefix disambiguates
/// from any local module named `image`. `open()` tries to guess the format from
/// the file header (magic bytes), not the extension. Returns `io::Result<DynamicImage>`.
///
/// ### `.ok()?`
/// `.ok()` converts `Result<T, E>` to `Option<T>` (discarding the error).
/// `?` returns `None` from the function if the value is `None`.
/// Together, `.ok()?` means "if this fails, return None from `load_image`".
///
/// ### `.resize(224, 144, FilterType::Triangle)`
/// Scales the image to fit within a 224×144 bounding box while preserving aspect ratio.
/// `Triangle` is a bilinear filter: better quality than `Nearest` (pixelated),
/// faster than `Lanczos3` (slightly sharper). A good trade-off for thumbnails.
///
/// Composites an RGBA image onto a white background, producing an RGB image.
///
/// PDF's `ImageXObject` only supports `ColorSpace::Rgb` — no alpha channel.
/// Images with transparency (PNG logos, OS MIME icons rendered by GTK/Python)
/// would show black transparent regions if converted directly with `to_rgb8()`,
/// because the `image` crate's default compositing background is black.
///
/// This function composites each pixel's alpha against white (255, 255, 255):
///   `out = alpha/255 × fg + (1 − alpha/255) × 255`
///
/// Splits an RGBA image into RGB + optional greyscale SMask for PDF transparency.
///
/// PDF supports soft-mask (SMask) transparency: a separate greyscale XObject encodes
/// per-pixel opacity. The PDF viewer composites the RGB image with the SMask at
/// display time, respecting the actual background (row colour, page background).
/// This gives true transparency — no white halo, no black fill.
///
/// If all pixels are fully opaque, `smask` is `None` (no extra XObject, smaller PDF).
///
/// ## Usage
/// ```rust
/// let (rgb, smask_opt) = rgba_split(rgba);
/// let xobj = ImageXObject {
///     color_space: ColorSpace::Rgb,
///     image_data:  rgb.into_raw(),
///     smask:       smask_opt,  // Option<SMask> directly — no Box needed
///     ..
/// };
/// ```
/// Splits an RGBA image: composites alpha onto a given background colour.
///
/// ## Why not use printpdf's SMask?
/// printpdf 0.7's `SMask` struct does not expose an `image_data` field in its
/// public API, making it impossible to build one from raw alpha bytes at runtime.
/// This is a known limitation — the genpdf crate documents that transparency
/// is not currently renderable via printpdf.
///
/// ## Workaround: composite onto background colour
/// Instead of true PDF transparency, we pre-multiply the alpha against the
/// row background colour (passed as `bg: (f32, f32, f32)` in 0.0–1.0 range).
/// This means the thumbnail blends correctly with its row colour rather than
/// showing a black or white halo.
///
/// For thumbnails on alternating rows (ROW_EVEN / ROW_ODD), the caller passes
/// the correct background. For the PDF logo, `rgba_to_rgb_white` is used instead.
fn rgba_on_bg(rgba: ::image::RgbaImage, bg: (f32, f32, f32)) -> RgbImage {
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);
    let (br, bg_g, bb) = (bg.0 * 255.0, bg.1 * 255.0, bg.2 * 255.0);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let a = pixel[3] as f32 / 255.0;
        let r = (a * pixel[0] as f32 + (1.0 - a) * br) as u8;
        let g = (a * pixel[1] as f32 + (1.0 - a) * bg_g) as u8;
        let b = (a * pixel[2] as f32 + (1.0 - a) * bb) as u8;
        rgb.put_pixel(x, y, ::image::Rgb([r, g, b]));
    }
    rgb
}


/// The result is a flat RGB image suitable for embedding in a PDF, where
/// transparent areas appear white (matching the page background).
///
/// ### Type note
/// `::image::RgbaImage` = `ImageBuffer<Rgba<u8>, Vec<u8>>`
/// `::image::RgbImage`  = `ImageBuffer<Rgb<u8>, Vec<u8>>`
/// Both are re-exported from the `image` crate with the `::image::` prefix
/// used throughout this file to avoid ambiguity with any local `image` module.
fn rgba_to_rgb_white(rgba: ::image::RgbaImage) -> RgbImage {
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        // `pixel[3]` is the alpha channel (0 = fully transparent, 255 = opaque).
        let a = pixel[3] as f32 / 255.0;
        // Composite: out = a × fg + (1 − a) × 255 (white background).
        let r = (a * pixel[0] as f32 + (1.0 - a) * 255.0) as u8;
        let g = (a * pixel[1] as f32 + (1.0 - a) * 255.0) as u8;
        let b = (a * pixel[2] as f32 + (1.0 - a) * 255.0) as u8;
        // `image::Rgb([r, g, b])` wraps three u8 values in the `Rgb` pixel type.
        // `put_pixel` writes it at the (x, y) coordinate.
        // `image::Rgb` is re-exported from the `image` crate.
        // Since `use ::image::RgbImage` is in scope, we can access Rgb via the crate path.
        rgb.put_pixel(x, y, ::image::Rgb([r, g, b]));
    }
    rgb
}


/// Extracts a single video frame at t=1 s via `ffmpeg` and returns it as an `RgbImage`.
///
/// ### ffmpeg command constructed
/// ```sh
/// ffmpeg -y -ss 00:00:01 -i <path>
///        -map 0:v:0 -vframes 1
///        -vf "scale=224:144:force_original_aspect_ratio=decrease,
///             pad=224:144:(ow-iw)/2:(oh-ih)/2:color=black"
///        -pix_fmt rgb24 -q:v 3 /tmp/_bartleby_vthumb.jpg
/// ```
///
/// Key arguments explained:
/// - `-y` : overwrite the output file without asking.
/// - `-ss 00:00:01` : seek to 1 second before decoding.
///   Using 2 s or more risks failure for short clips. 1 s is safe for clips ≥ 1 s.
/// - `-i <path>` : input file (`.arg(path)` passes as `OsStr` — handles spaces safely).
/// - `-map 0:v:0` : select the first video stream of input 0.
///   MXF containers often contain multiple audio/data streams. Without `-map`,
///   ffmpeg might select an audio stream and produce a blank image.
/// - `-vframes 1` : extract exactly one frame.
/// - `-vf "scale=…,pad=…"` : scale to fit 224×144 (preserving aspect ratio),
///   then pad to exactly 224×144 with black bars (letterbox/pillarbox).
/// - `-pix_fmt rgb24` : force output to 8-bit RGB (3 bytes per pixel).
///   MXF H.264 High 4:2:2 produces `yuv422p10le` which `image::open()` cannot decode.
/// - `-q:v 3` : JPEG quality 3 (scale 1–31, lower=better). Balances quality and speed.
///
/// Returns `None` if `ffmpeg` is not installed, the file is unreadable, or the clip
/// is shorter than 1 second (seek fails). In debug builds, the last line of ffmpeg's
/// stderr is printed to the terminal for diagnostics.
fn video_frame(path: &Path) -> Option<RgbImage> {
    // Temporary file for the extracted JPEG frame.
    // `std::env::temp_dir()` : the OS temp directory (/tmp on Linux).
    // `.join(…)` : append a filename, giving e.g. `/tmp/_bartleby_vthumb.jpg`.
    let tmp = crate::sidecar::temp_path("_bartleby_vthumb", "jpg");

    // Frame extraction (with fallbacks for invalid colour tags and clips
    // shorter than 1 s) lives in `sidecar::extract_video_thumbnail`.
    if let Err(e) = crate::sidecar::extract_video_thumbnail(path, &tmp, "black", "rgb24") {
        // `eprintln!` writes to stderr — visible in the terminal during `npm run dev`.
        eprintln!("[Bartleby] ffmpeg video_frame failed for: {}", path.display());
        eprintln!("[Bartleby] ffmpeg stderr: {}", e);
        return None;
    }

    // Load the JPEG that ffmpeg wrote to /tmp.
    let rgb = ::image::open(&tmp).ok().map(|i| rgba_to_rgb_white(i.into_rgba8()));
    // Delete the temp file immediately after loading.
    // `let _ = …` discards the io::Result — failure to delete is non-critical.
    let _   = std::fs::remove_file(&tmp);
    rgb // return Option<RgbImage>
}

/// Renders an audio waveform image via ffmpeg's `showwavespic` filter.
///
/// ### ffmpeg command constructed
/// ```sh
/// ffmpeg -y -i <path>
///        -filter_complex "showwavespic=s=224x144:colors=#4dffd8|#2a6abf:scale=sqrt"
///        -frames:v 1 /tmp/_bartleby_wave.png
/// ```
///
/// The `showwavespic` filter produces a static waveform image:
/// - `s=224x144` : output image size in pixels.
/// - `colors=#4dffd8|#2a6abf` : two colours — the top/bottom halves of the waveform.
///   These are Bartleby's brand colours (teal and blue).
/// - `scale=sqrt` : apply square-root scaling to the amplitude axis.
///   This makes quiet passages more visible (linear scale compresses quiet audio).
///
/// `.stdout(Stdio::null()).stderr(Stdio::null())` : suppress all ffmpeg output.
/// We use `.status()` (returns only the exit code) instead of `.output()` (captures
/// stdout + stderr). This is slightly more efficient when we don't need the output.
///
/// Returns `None` if `ffmpeg` is not installed or the file cannot be decoded.
fn audio_wave(path: &Path, bg: Rgbf) -> Option<RgbImage> {
    let tmp = crate::sidecar::temp_path("_bartleby_wave", "png");

    // Suppress console window on Windows, then run ffmpeg.
    let mut wave_cmd = ffmpeg_cmd();
    wave_cmd
        .arg("-y")
        .arg("-i").arg(path)
        .arg("-filter_complex")
        .arg("showwavespic=s=224x144:colors=#4dffd8|#2a6abf:scale=sqrt")
        .arg("-frames:v").arg("1")
        .arg(&tmp);
    // Killed after WAVEFORM_TIMEOUT so a file that makes ffmpeg hang cannot
    // freeze report generation.
    let ok = crate::sidecar::run_with_timeout(&mut wave_cmd, crate::sidecar::WAVEFORM_TIMEOUT)
        .map(|o| o.status.success()).unwrap_or(false);
    if !ok { let _ = std::fs::remove_file(&tmp); return None; }

    let rgb = ::image::open(&tmp).ok().map(|i| rgba_on_bg(i.into_rgba8(), bg));
    let _   = std::fs::remove_file(&tmp);
    rgb
}

/// Draws an OS MIME icon or a coloured fallback rectangle in the thumbnail cell.
///
/// ### Strategy
/// 1. Try `get_mime_icon(ext)` → runs a Python script via `python3 -c …` to get
///    the GTK icon theme icon for this file type (64×64 px PNG).
/// 2. If that fails: draw a small coloured square. The colour is chosen by file type
///    (Word = blue, Excel = green, PDF = red, etc.).
///
/// ### Why Python for icons?
/// GTK icon theme queries require GObject Introspection (`gi.repository`), which is
/// a Python binding to the GTK/GNOME C libraries. There is no mature Rust crate for
/// this. The Python script is short (<10 lines), runs quickly (~50 ms), and produces
/// the exact icon the user would see in the file manager for the same file type.
///
/// ### No text in the fallback square
/// At 20×16 mm and 6 pt, text would be illegible in the final printed PDF.
/// A coloured square is more visually useful — it gives a quick type hint by colour.
fn draw_file_icon(
    doc:   &PdfDocumentReference,
    layer: &PdfLayerReference,
    ext:   &str,   // lowercase file extension, e.g. "pdf", "docx", "zip"
    x:     f32,    // left edge of the thumbnail cell (mm)
    y:     f32,    // bottom edge of the thumbnail cell (mm)
    bg:    Rgbf,   // row background, under the icon's transparent pixels
) {
    if let Some(rgb) = get_mime_icon(ext, bg) {
        // Convert the icon size from pixels to mm.
        // 64 px at 96 dpi: 64 / (96 / 25.4) = 64 / 3.779 ≈ 16.93 mm.
        // `.min(TH).min(TW)` : clamp to the cell dimensions so the icon never overflows.
        let icon_mm: f32 = (64.0_f32 / (96.0_f32 / 25.4_f32)).min(TH).min(TW);

        // Centre the icon in the cell horizontally and vertically.
        // `(TW - icon_mm) / 2.0` : half the remaining horizontal space.
        // `(TH - icon_mm) / 2.0` : half the remaining vertical space.
        let ox = x + (TW - icon_mm) / 2.0;
        let oy = y + (TH - icon_mm) / 2.0;
        embed_rgb(doc, layer, rgb, None, ox, oy, icon_mm, icon_mm);
        return; // icon drawn successfully — skip the fallback rectangle
    }

    // Fallback: coloured square (12×12 mm), centred in the cell.
    // Colours chosen to match common application brand colours for quick recognition.
    // `match ext { … }` matches on the `&str` value directly.
    // `|` in a match arm = OR: the arm matches if ext is either value.
    let (r, g, b): (f32, f32, f32) = match ext {
        "pdf"                           => (0.80, 0.10, 0.10), // Adobe red
        "doc"  | "docx"                 => (0.18, 0.42, 0.70), // Microsoft Word blue
        "xls"  | "xlsx"                 => (0.13, 0.54, 0.30), // Microsoft Excel green
        "ppt"  | "pptx"                 => (0.83, 0.34, 0.14), // Microsoft PowerPoint orange
        "zip"  | "tar" | "gz" | "rar" | "7z" => (0.55, 0.42, 0.14), // archive brown
        "txt"  | "md"                   => (0.50, 0.50, 0.55), // text grey-blue
        _                               => (0.38, 0.38, 0.44), // generic dark grey
    };
    let sq: f32 = 12.0; // square size in mm
    // Centre the square in the cell.
    // Left edge:  x + (TW - sq) / 2.0
    // Right edge: x + (TW + sq) / 2.0
    // (Same formula as (x + TW/2 - sq/2) and (x + TW/2 + sq/2))
    fill_rect(layer,
              x + (TW - sq) / 2.0, y + (TH - sq) / 2.0,
              x + (TW + sq) / 2.0, y + (TH + sq) / 2.0,
              r, g, b);
}

/// Retrieves a 64×64 px MIME icon from the OS GTK icon theme, via a Python script.
///
/// ### Why a Python script?
/// GTK icon theme lookups require the `gi.repository` (GObject Introspection) Python
/// bindings to the GNOME C libraries. There is no Rust crate for this on Linux.
/// The script is short, starts in ~30 ms, and returns the *exact* icon the file
/// manager (Nautilus, Nemo, Thunar) would show for the same file type.
///
/// ### Script steps
/// 1. Convert the extension to a MIME type (e.g. "docx" → "application/vnd.openxmlformats…").
/// 2. Get the icon for that MIME type from the GTK icon registry.
/// 3. Look up the icon in the current desktop theme (Mint-Y, Adwaita, Yaru…).
/// 4. Scale to 64×64 px and save as PNG to a temp file.
///
/// ### Inline Python with `r#"…"#`
/// Rust raw string literals start with `r` and any number of `#` characters.
/// Inside a raw string, backslashes and quotes are literal — no escape sequences.
/// This is ideal for embedding Python code which uses `'` for strings.
///
/// ### `format!(r#"…{mime}…{path}…"#, mime = mime, path = …)`
/// Named format arguments: `{mime}` is replaced by the value of `mime`,
/// `{path}` by the temp file path. This is equivalent to Python's f-strings.
///
/// ### AUDIT NOTE — injection risk
/// The `{path}` value is embedded inside a Python string literal.
/// If `std::env::temp_dir()` returned a path containing a single quote (`'`),
/// it would break the Python string. We mitigate this by using a hard-coded,
/// safe filename `_bartleby_icon_{ext}.png` where `ext` is always an ASCII
/// alphabetic string (file extensions are safe).
fn get_mime_icon(ext: &str, bg: Rgbf) -> Option<RgbImage> {
    // Shared, cached, injection-safe lookup (see sidecar::mime_icon).
    crate::sidecar::mime_icon(ext_to_mime(ext)).map(|i| rgba_on_bg(i, bg))
}

/// Maps common file extensions to their canonical MIME type strings.
///
/// Used by `get_mime_icon` to look up the OS icon for a given file type.
///
/// ### `&str` return type
/// All return values are string literals with `'static` lifetime — no heap allocation.
///
/// ### Fallback: `"application/octet-stream"`
/// This is the generic binary MIME type. GTK typically maps it to a plain file icon.
/// It is used for any extension not explicitly listed.
fn ext_to_mime(ext: &str) -> &str {
    match ext {
        "pdf"          => "application/pdf",
        "doc"          => "application/msword",
        "docx"         => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls"          => "application/vnd.ms-excel",
        "xlsx"         => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt"          => "application/vnd.ms-powerpoint",
        "pptx"         => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip"          => "application/zip",
        "tar"          => "application/x-tar",
        "gz"           => "application/gzip",
        "rar"          => "application/x-rar-compressed",
        "7z"           => "application/x-7z-compressed",
        "txt" | "md"   => "text/plain",       // `|` in match: OR — matches either
        "xml"          => "application/xml",
        "json"         => "application/json",
        "html" | "htm" => "text/html",
        "svg"          => "image/svg+xml",
        "py"           => "text/x-python",
        "rs"           => "text/x-rust",
        _              => "application/octet-stream", // unknown type → generic binary
    }
}

// ── Drawing primitives ────────────────────────────────────────────────────────
//
// These four functions form the low-level drawing API for this module.
// They wrap printpdf's somewhat verbose API into concise, reusable helpers.

/// Embeds an `RgbImage` into the PDF at `(x, y)` mm (bottom-left), scaled uniformly
/// to fit within the `max_w × max_h` mm bounding box (letterbox, no distortion).
///
/// ### Coordinate convention
/// `(x, y)` is the BOTTOM-LEFT corner of the image in PDF's Y-up coordinate system.
/// An image at `y = 50` has its bottom edge 50 mm from the page bottom.
///
/// ### Aspect-ratio-preserving scale calculation
/// ```text
/// px_per_mm  = dpi / 25.4               (96 dpi → 3.779 px per mm)
/// img_w_mm   = image_width_px  / px_per_mm   (pixels → mm at 96 dpi)
/// img_h_mm   = image_height_px / px_per_mm
///
/// sx = max_w / img_w_mm   (scale needed to fill horizontal space)
/// sy = max_h / img_h_mm   (scale needed to fill vertical space)
///
/// scale = min(sx, sy)     (use the smaller to avoid overflowing either axis)
/// ```
/// This is the "object-fit: contain" CSS behaviour: the image fills the bounding box
/// as much as possible without exceeding it in either dimension.
///
/// ### `_doc` parameter
/// Prefixing with `_` tells the compiler (and readers) that this parameter is
/// intentionally unused in the function body. Without `_`, the compiler would emit
/// a `dead_code` warning. The parameter is kept for potential future use (e.g. if
/// printpdf requires the document handle for embedded resources in a future version).
///
/// ### `rgb.into_raw()`
/// `into_raw()` consumes the `RgbImage` and returns its underlying `Vec<u8>`.
/// This is a zero-copy transfer of the pixel data from the image buffer to printpdf.
/// The raw bytes are in row-major order: R₀G₀B₀ R₁G₁B₁ … (left to right, top to bottom).
fn embed_rgb(
    _doc:  &PdfDocumentReference,
    layer: &PdfLayerReference,
    rgb:   RgbImage,                         // RGB pixel data
    smask: Option<SMask>,                   // pre-computed alpha SMask, or None
    x:     f32,
    y:     f32,
    max_w: f32,
    max_h: f32,
) {
    let (pw, ph) = (rgb.width(), rgb.height());

    // Use pre-computed smask if provided; otherwise no transparency.
    // embed_rgb receives a plain RgbImage (alpha already handled by caller via
    // rgba_split or discarded for JPEG/video thumbnails that have no alpha).
    let (rgb_img, smask_xobj) = (rgb, smask);
    let xobj = ImageXObject {
        width:              Px(pw as usize),
        height:             Px(ph as usize),
        color_space:        ColorSpace::Rgb,
        bits_per_component: ColorBits::Bit8,
        interpolate:        true,
        image_data:         rgb_img.into_raw(),
        image_filter:       None,
        // `smask` field expects `Option<SMask>` directly — no Box needed.
        // rgba_split() already returns Option<SMask> (the correct type).
        smask:              smask_xobj,
        clipping_bbox:      None,
    };
    let img = Image::from(xobj);

    // Compute the uniform scale factor (fit mode, no distortion).
    let dpi: f32  = 96.0;              // reference DPI: how many pixels per inch the image was rendered at
    let px_per_mm = dpi / 25.4;        // pixels per mm (1 inch = 25.4 mm → 96 px / 25.4 mm ≈ 3.779 px/mm)
    let sx        = max_w / (pw as f32 / px_per_mm); // scale to fit width
    let sy        = max_h / (ph as f32 / px_per_mm); // scale to fit height
    let scale     = sx.min(sy);        // use the smaller: "contain" mode

    // Add the image to the PDF layer with the computed transform.
    // `layer.clone()` : printpdf requires an owned `PdfLayerReference` here.
    // Cloning a `PdfLayerReference` is cheap — it is Arc-backed, so it just increments a counter.
    img.add_to_layer(layer.clone(), ImageTransform {
        translate_x: Some(Mm(x)),    // X position (left edge)
        translate_y: Some(Mm(y)),    // Y position (bottom edge, Y-up)
        scale_x:     Some(scale),    // horizontal scale factor
        scale_y:     Some(scale),    // vertical scale factor (same → no distortion)
        rotate:      None,           // no rotation
        dpi:         Some(dpi),      // reference DPI for printpdf's internal scaling
    });
}

/// Fills a solid-colour axis-aligned rectangle.
///
/// ### Why `add_polygon` and not a simpler API?
/// printpdf 0.7 removed the `add_rect` helper and changed the `Line`/`add_shape`
/// API that existed in 0.5/0.6. The `add_polygon` API with `PaintMode::Fill` and
/// a 4-point ring is the correct approach in 0.7 for solid rectangles.
///
/// ### Parameter convention
/// `(x1, y1)` = bottom-left corner, `(x2, y2)` = top-right corner.
/// (In printpdf's Y-up system, y1 < y2 means y1 is the lower edge.)
///
/// ### `PaintMode::Fill`
/// The polygon is filled with the current fill colour and no visible stroke.
/// We set both fill and outline to the same colour to avoid any sub-pixel stroke artefacts.
///
/// ### `WindingOrder::NonZero`
/// The non-zero fill rule: points inside simple (non-self-intersecting) polygons are filled.
/// For a convex rectangle this is equivalent to the even-odd rule.
///
/// ### Points and `false`
/// `(Point, bool)` : each vertex + a boolean for "is this a Bézier control point?".
/// `false` = straight line to this point (not a curve). We need 4 straight-line vertices
/// to form a rectangle.
fn fill_rect(
    layer: &PdfLayerReference,
    x1: f32, y1: f32, x2: f32, y2: f32,   // bottom-left and top-right corners
    r: f32, g: f32, b: f32,                // fill colour (normalised RGB)
) {
    // Set the fill colour for the polygon interior.
    layer.set_fill_color(Color::Rgb(Rgb::new(r, g, b, None)));
    // Set the outline (stroke) colour to the same colour.
    // Without this, printpdf might use a default stroke colour that creates a visible border.
    layer.set_outline_color(Color::Rgb(Rgb::new(r, g, b, None)));

    // Define the four corners of the rectangle (clockwise order).
    let pts = vec![
        (Point::new(Mm(x1), Mm(y1)), false), // bottom-left
        (Point::new(Mm(x2), Mm(y1)), false), // bottom-right
        (Point::new(Mm(x2), Mm(y2)), false), // top-right
        (Point::new(Mm(x1), Mm(y2)), false), // top-left
    ];

    layer.add_polygon(Polygon {
        rings: vec![pts],               // one ring = one closed shape
        mode:  PaintMode::Fill,         // fill only (no stroke)
        winding_order: WindingOrder::NonZero,
    });
}

/// Draws a thin (0.3 mm tall) horizontal line using a filled rectangle.
///
/// A "line" in PDF is normally drawn with a stroke path, but printpdf 0.7's stroke
/// API changed between versions. A 0.3 mm tall `fill_rect` is the reliable equivalent.
/// At typical print resolution (300 dpi), 0.3 mm ≈ 3.5 pixels — clearly visible.
///
/// Colour: `(0.82, 0.86, 0.90)` = a light silver-grey (#D0DBDA), subtle enough not
/// to compete with the data but visible enough to delineate rows.
fn draw_hline(layer: &PdfLayerReference, look: &Look, x1: f32, x2: f32, y: f32) {
    // `y` = the Y of the top edge of the line.
    // `y + 0.3` = the Y of the bottom edge (0.3 mm below).
    let c = look.rule;
    fill_rect(layer, x1, y, x2, y + 0.3, c.0, c.1, c.2);
}

/// Sets the active fill colour for all subsequent drawing operations on this layer.
///
/// ### `layer.set_fill_color(…)`
/// In PDF, colours are part of the graphics state. Setting the fill colour here affects
/// all subsequent `use_text(…)` and `add_polygon(…)` calls until the colour is changed again.
/// Text rendering uses the fill colour (not the stroke colour) for the character bodies.
///
/// ### `(f32, f32, f32)` tuple parameter
/// The colour is passed as a plain 3-tuple, matching the `TEXT_DARK`, `TEXT_MID`,
/// `TEXT_WHITE`, etc. constants defined at the top of this file. This avoids
/// constructing a `Color::Rgb(Rgb::new(…))` at every call site.
fn set_color(layer: &PdfLayerReference, c: (f32, f32, f32)) {
    layer.set_fill_color(Color::Rgb(Rgb::new(c.0, c.1, c.2, None)));
    // `c.0`, `c.1`, `c.2` : tuple field access by index (Rust tuples use `.0`, `.1`, `.2`).
    // `None` : optional ICC colour profile — not used here.
}

/// Clips `text` to fit within `col_w` mm at font size `fs` points, appending `"…"` if truncated.
///
/// ### Character width estimation
/// Helvetica Regular character width ≈ `fs × 0.155` mm (empirically derived).
/// This accounts for the average width of mixed-case ASCII text at various sizes.
/// The factor 0.155 = 0.3528 mm/pt × 0.44 char_width_ratio ≈ 0.155 mm/pt.
///
/// ### Why estimate instead of exact metrics?
/// Exact character widths require querying the font's kerning and advance width tables.
/// printpdf does not expose these. The 0.155 factor is accurate enough for layout:
/// in the worst case (all narrow characters like `iiiii`), the clip is too conservative.
/// The alternative (overflow into the adjacent column) is worse than over-clipping.
///
/// ### `text.chars().count()` vs `text.len()`
/// `.len()` returns the number of **bytes** in a UTF-8 string.
/// `.chars().count()` returns the number of **Unicode codepoints** (characters).
/// For ASCII text they are equal, but for multibyte characters (é = 2 bytes, 1 char)
/// they differ. We use `.chars().count()` to correctly handle non-ASCII filenames.
///
/// ### `char_indices()` and `nth()`
/// `text.char_indices()` yields `(byte_offset, char)` pairs.
/// `.nth(n)` seeks to the nth element — O(n) for UTF-8 strings.
/// We need the byte offset (not the char index) because Rust string slicing (`&text[..end]`)
/// uses byte offsets. Slicing at a char boundary is valid; slicing mid-character panics.
fn clip(text: &str, col_w: f32, fs: f32) -> String {
    // Measured with the Helvetica AFM widths (text_width_mm), not estimated
    // per character: digits and capitals are much wider than the average,
    // so a character count let camera names and hashes overflow the column.
    if text_width_mm(text, fs, false) <= col_w {
        return text.to_string();
    }
    let mut out = String::new();
    for c in text.chars() {
        out.push(c);
        if text_width_mm(&format!("{}…", out), fs, false) > col_w {
            out.pop();
            break;
        }
    }
    format!("{}…", out)
}

/// Longest prefix of `text` (in chars) whose width fits `col_w`.
fn fit_prefix_len(text: &str, col_w: f32, fs: f32) -> usize {
    let mut w = String::new();
    let mut n = 0;
    for c in text.chars() {
        w.push(c);
        if text_width_mm(&w, fs, false) > col_w { break; }
        n += 1;
    }
    n
}

/// The two halves of a hash shown on two lines.
fn split_hash(hash: &str) -> (String, String) {
    let chars: Vec<char> = hash.chars().collect();
    let mid = (chars.len() + 1) / 2;
    (chars[..mid].iter().collect(), chars[mid..].iter().collect())
}

/// Narrowest column (mm) where `wrap_text` shows all of `text` on two lines,
/// broken at a space or underscore. A text without any needs its full width.
fn two_line_width(text: &str, fs: f32) -> f32 {
    let mut best = text_width_mm(text, fs, false);
    for (i, _) in text.match_indices([' ', '_']) {
        // Same break as wrap_text: after an underscore, around a space.
        let cut = if text[i..].starts_with('_') { i + 1 } else { i };
        if cut == 0 { continue; }
        let l1 = text_width_mm(text[..cut].trim_end(),  fs, false);
        let l2 = text_width_mm(text[cut..].trim_start(), fs, false);
        best = best.min(l1.max(l2));
    }
    best
}

/// Splits `text` into at most 2 lines for the Name column, returning `(line1, Option<line2>)`.
///
/// This is specifically designed for camera filenames which follow patterns like:
/// `"A001C001_240115_RJMF.mov"` or `"IMG_20240115_143245_HDR.jpg"` — long names
/// with no natural word boundaries that would benefit from breaking at underscores.
///
/// ### Split strategy
/// 1. If `text` is ≤ `MAX_NAME_CHARS` chars, return `(text, None)` — no wrapping needed.
/// 2. Find the byte position of character `MAX_NAME_CHARS`.
/// 3. Try to split at the last space (' ') before that position (`rfind` on the slice).
///    If no space found, split at the character boundary exactly.
/// 4. Return `(line1, Some(clip(rest, col_w, fs)))` — line2 is clipped if still too long.
///
/// ### `rfind(' ')`
/// `str::rfind(pattern)` returns the byte offset of the *last* occurrence of `pattern`.
/// We search in `text[..boundary]` (the first `MAX_NAME_CHARS` chars) to find the
/// last space before the cut point. This gives a more natural line break than a hard cut.
///
/// ### `.trim_end()` / `.trim_start()`
/// After splitting at a space, `line1` may have a trailing space and `rest` a leading space.
/// `.trim_end()` removes trailing whitespace; `.trim_start()` removes leading whitespace.
/// We call `.to_string()` to get owned `String` values from the `&str` slices.
fn wrap_text(text: &str, col_w: f32, fs: f32) -> (String, Option<String>) {
    if text_width_mm(text, fs, false) <= col_w {
        return (text.to_string(), None); // fits on one line
    }
    // Fill line 1 up to the column width (measured), preferring to break at
    // the last space or underscore inside that span.
    let n = fit_prefix_len(text, col_w, fs).max(1);
    let boundary = text.char_indices().nth(n).map(|(i, _)| i).unwrap_or(text.len());
    // A space right after the last character that fits is a break too.
    let search_end = boundary + usize::from(text[boundary..].starts_with(' '));
    let split = text[..search_end].rfind([' ', '_'])
        .map(|i| if text[i..].starts_with('_') { i + 1 } else { i })
        .filter(|&i| i > 0)
        .unwrap_or(boundary);
    let line1 = text[..split].trim_end().to_string();
    let rest  = text[split..].trim_start();
    let line2 = if rest.is_empty() { None } else { Some(clip(rest, col_w, fs)) };
    (line1, line2)
}
