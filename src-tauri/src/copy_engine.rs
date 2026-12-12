//! # Module `copy_engine` — multi-destination transfer engine
//!
//! Core engine for Bartleby. Copies files from one source directory to N
//! destination directories with optional MD5 and/or XXH3 integrity verification.
//!
//! ## Three-phase architecture
//!
//! ```text
//! Phase 1 ── Kernel copy ──────────────────────────────────────────────────
//!   For each file (sequentially):                                           
//!     ┌── Copy to dst1 ──┐                                                  
//!     ├── Copy to dst2 ──┤  ← rayon parallel per destination               
//!     └── Copy to dstN ──┘                                                  
//!   syncfs(dst1) … syncfs(dstN)  ← one call per filesystem, after all files
//!
//! Phase 2 ── Integrity verification ──────────────────────────────────────
//!   [Linux/FUSE: fadvise(DONTNEED) per FUSE path before each hash]
//!   For each file (sequentially):
//!     ┌── hash(src)  ──┐
//!     ├── hash(dst1) ──┤  ← rayon parallel, O_DIRECT or fadvise+buffered
//!     └── hash(dstN) ──┘                                                    
//!     compare: src_hash == dst1_hash == dstN_hash ?                        
//!                                                                            
//! Phase 3 ── Reports ──────────────────────────────────────────────────────  
//!   Write .md5 / .xxh3 / .csv / .pdf as requested                          
//! ```
//!
//! ## Why copy first, then hash separately?
//!
//! An earlier version hashed during the copy (read chunk → hash → write).
//! This prevented the kernel from using `copy_file_range()` (zero-copy),
//! reducing throughput from ~2 GB/s to ~100 MB/s — a 20× slowdown.
//! Separating copy and hash recovers kernel-speed copy performance.
//!
//! ## Why O_DIRECT for hashing?
//!
//! After `syncfs()` (Linux) or `sync_all()` (other platforms), the kernel page
//! cache and physical disk are identical. However, reading through the cache
//! would hash RAM copies of the data rather than verifying the physical disk.
//! O_DIRECT forces reads directly from the storage device for a true end-to-end
//! integrity check.
//!
//! ## FUSE filesystems (Linux: ntfs-3g, fuse-exfat …)
//!
//! O_DIRECT fails with EINVAL on FUSE filesystems (ntfs-3g, fuse-exfat, sshfs).
//! Two mitigations are applied on Linux when a FUSE destination is detected:
//!
//! 1. **Phase 1**: `syncfs()` replaces `sync_all()` per file. One flush per
//!    filesystem covers all files at once. This avoids the ntfs-3g performance
//!    cliff where every `fsync()` triggers a full FUSE cache flush.
//!
//! 2. **Phase 2**: `posix_fadvise(FADV_DONTNEED)` is called on each FUSE-backed
//!    path before hashing. This evicts the pages from the OS page cache so the
//!    subsequent buffered read is forced through the FUSE driver to the physical
//!    disk — restoring the disk-to-disk guarantee despite the absence of O_DIRECT.
//!
//! ## Hash algorithms
//!
//! - **MD5** via OpenSSL EVP (Linux), CommonCrypto (macOS), CNG (Windows).
//!   System libraries use SHA-NI/AVX2 assembly: ~3–5 GB/s.
//! - **XXH3-128** via `twox-hash 2.x` with `target-cpu=native`.
//!   Pure Rust + AVX2: ~8–12 GB/s in release builds.
//! - Both can run simultaneously in a single read pass — zero extra I/O.
//!
//! ## Thread model
//!
//! `run()` blocks its OS thread for the entire transfer duration.
//! It is always called from `std::thread::spawn()` in `main.rs`, never
//! from the Tokio async executor, which would block the event loop.
//! Progress updates are sent via `mpsc::Sender<Msg>` to the Tauri frontend.

// libc: C standard library bindings for Unix-specific syscalls.
// Used for:
//   - O_DIRECT flag on Linux (open file bypassing the page cache)
//   - F_NOCACHE fcntl on macOS (disable unified buffer cache per-fd)
//   - posix_memalign() for 4096-byte aligned buffer allocation (O_DIRECT requirement)
// `#[cfg(unix)]` : compiled only on Unix platforms (Linux + macOS).
// On Windows, the equivalent is FILE_FLAG_NO_BUFFERING via windows-sys.
#[cfg(unix)]
use libc;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use rayon::prelude::*;
use crate::metadata;
use crate::pdf_report;
use crate::html_report;
use crate::mhl_report;
use crate::settings::Settings;

// ── Hash algorithm selector ───────────────────────────────────────────────────

/// Which hash algorithm (if any) to compute and verify during Phase 2.
///
/// This enum replaces the previous three boolean flags (`gen_md5`, `gen_xxh`,
/// `gen_size`).  Exactly one algorithm is active per copy job.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HashAlgo {
    None,    // copy-only — no verification
    Size,    // fast file-size comparison via stat()
    Md5,     // MD5 via system crypto library → .md5 checksum file
    Sha1,    // SHA-1 via RustCrypto → .sha1 checksum file
    Xxh64,   // XXHash 64-bit → .xxh64 checksum file
    Xxh3_64, // XXH3 64-bit variant → .xxh3 checksum file
    Xxh128,  // XXH3 128-bit variant → .xxh128 checksum file
    C4,      // C4 ID (SHA-512 + base58) → .c4 checksum file
}

impl HashAlgo {
    /// Parse the string value sent from JavaScript.
    pub fn from_str(s: &str) -> Self {
        match s {
            "md5"    => Self::Md5,
            "sha1"   => Self::Sha1,
            "xxh64"  => Self::Xxh64,
            "xxh3"   => Self::Xxh3_64,
            "xxh128" => Self::Xxh128,
            "c4"     => Self::C4,
            "size"   => Self::Size,
            _        => Self::None,
        }
    }

    /// `true` when a cryptographic hash (or size check) must run in Phase 2.
    pub fn needs_verify(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// `true` when a hash digest is computed (excludes None and Size).
    pub fn needs_hash(&self) -> bool {
        !matches!(self, Self::None | Self::Size)
    }

    /// File extension for the checksum sidecar file (without the leading dot).
    pub fn checksum_ext(&self) -> Option<&'static str> {
        match self {
            Self::Md5    => Some("md5"),
            Self::Sha1   => Some("sha1"),
            Self::Xxh64  => Some("xxh64"),
            Self::Xxh3_64 => Some("xxh3"),
            Self::Xxh128 => Some("xxh128"),
            Self::C4     => Some("c4"),
            _             => None,
        }
    }

    /// Human-readable name shown in log messages.
    pub fn log_name(&self) -> &'static str {
        match self {
            Self::Md5    => "MD5",
            Self::Sha1   => "SHA-1",
            Self::Xxh64  => "XXH64",
            Self::Xxh3_64 => "XXH3-64",
            Self::Xxh128 => "XXH3-128",
            Self::C4     => "C4",
            Self::Size   => "file size",
            Self::None   => "",
        }
    }

    /// Column label for CSV / PDF / HTML report headers.
    pub fn col_label(&self) -> &'static str {
        match self {
            Self::Md5    => "MD5",
            Self::Sha1   => "SHA-1",
            Self::Xxh64  => "XXH64",
            Self::Xxh3_64 => "XXH3",
            Self::Xxh128 => "XXH3-128",
            Self::C4     => "C4",
            _             => "",
        }
    }

    /// Reverse of `mhl_element()`: parse an XML element name into a `HashAlgo`.
    pub fn from_mhl_element(s: &str) -> Self {
        match s {
            "md5"    => Self::Md5,
            "sha1"   => Self::Sha1,
            "xxh64"  => Self::Xxh64,
            "xxh3"   => Self::Xxh3_64,
            "xxh128" => Self::Xxh128,
            "c4"     => Self::C4,
            _        => Self::None,
        }
    }

    /// MHL XML element name for the hash value.
    pub fn mhl_element(&self) -> Option<&'static str> {
        match self {
            Self::Md5    => Some("md5"),
            Self::Sha1   => Some("sha1"),
            Self::Xxh64  => Some("xxh64"),
            Self::Xxh3_64 => Some("xxh3"),
            Self::Xxh128 => Some("xxh128"),
            Self::C4     => Some("c4"),
            _             => None,
        }
    }
}

/// Size of each read chunk in the hash pipeline (bytes).
///
/// ## Why 4 MiB?
///
/// O_DIRECT requires the userspace buffer to be aligned to the disk sector
/// size (512 or 4096 bytes). We allocate 4 MiB chunks via `posix_memalign()`.
///
/// 4 MiB is a sweet spot:
///   - Large enough to amortise syscall overhead (few `read()` calls per file).
///   - Small enough to fit in CPU L3 cache (typical L3 = 8–32 MiB), keeping
///     hash computation cache-warm.
///   - A power of two and a multiple of 4096 — satisfies all sector alignments.
///
/// Increasing to 16 MiB gives marginal throughput improvement on NVMe but
/// uses 4× more RAM per concurrent hash operation.
const HASH_CHUNK: usize = 4 * 1024 * 1024; // 4 MiB = 4_194_304 bytes

// ── Pause / Cancel control ────────────────────────────────────────────────────

/// Shared pause/cancel state threaded through the copy engine.
///
/// - `paused`    : a Condvar-guarded bool. When `true`, worker threads block
///   on `wait_if_paused()` between 64 MiB chunks until `resume()` is called.
/// - `cancelled` : an atomic flag. When set, `wait_if_paused()` returns `Err(())`
///   so the caller can clean up and return immediately.
pub struct PauseCancel {
    paused:    (Mutex<bool>, Condvar),
    cancelled: AtomicBool,
}

impl PauseCancel {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            paused:    (Mutex::new(false), Condvar::new()),
            cancelled: AtomicBool::new(false),
        })
    }
    pub fn pause(&self) { *self.paused.0.lock().unwrap() = true; }
    pub fn resume(&self) {
        *self.paused.0.lock().unwrap() = false;
        self.paused.1.notify_all();
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.resume();
    }
    pub fn is_cancelled(&self) -> bool { self.cancelled.load(Ordering::Acquire) }
    pub fn wait_if_paused(&self) -> Result<(), ()> {
        if self.is_cancelled() { return Err(()); }
        let (lock, cvar) = &self.paused;
        let guard = lock.lock().unwrap();
        if !*guard { return Ok(()); }
        let _guard = cvar.wait_while(guard, |p| *p && !self.is_cancelled()).unwrap();
        if self.is_cancelled() { Err(()) } else { Ok(()) }
    }
}

// ── Byte counters for progress + per-disk speed ────────────────────────────────

/// Twin byte counter passed into `copy_file` / `hash_direct`. Each chunk bumps:
///   - `total`  : the aggregate in-flight counter (reset per file) that drives the
///                progress *fraction* — semantics unchanged from the original engine.
///   - `device` : a *cumulative* per-device counter that drives the per-disk speed
///                readout in the ticker. Never reset; one counter per medium
///                (index 0 = source, 1..=N = destinations).
struct ByteTally<'a> {
    total:  &'a AtomicU64,
    device: &'a AtomicU64,
}
impl ByteTally<'_> {
    #[inline]
    fn add(&self, n: u64) {
        self.total.fetch_add(n, Ordering::Relaxed);
        self.device.fetch_add(n, Ordering::Relaxed);
    }
}

// ── Hash result ───────────────────────────────────────────────────────────────

/// Holds the computed hash digest for one file (single algorithm, one at a time).
#[derive(Clone, Default, Debug)]
struct FileHashes {
    /// Hex-encoded digest for the selected algorithm, or `None` if not computed.
    hash: Option<String>,
}

impl FileHashes {
    fn matches(&self, other: &FileHashes) -> bool {
        match (&self.hash, &other.hash) {
            (Some(a), Some(b)) => a == b,
            // Fail closed: if either digest is missing (could not be computed),
            // never report a match. An integrity check must err on the side of
            // "not verified" rather than silently passing a file it never hashed.
            _ => false,
        }
    }

    fn short(&self) -> String {
        self.hash.as_deref()
            .map(|h| h[..8.min(h.len())].to_string())
            .unwrap_or_default()
    }
}

/// Information about one conflicting file sent to the UI for the conflict dialog.
///
/// `size_match` and `date_match` are `true` only if **all** conflicting destinations
/// have the same size / modification time as the source. A single mismatch → `false`.
pub struct ConflictInfo {
    pub rel_path:   String,
    pub size_match: bool,
    pub date_match: bool,
}

// ── IPC — inter-process communication between engine and UI ──────────────────
//
// The copy engine runs on a dedicated OS thread (spawned by main.rs) and
// communicates with the Tauri frontend via two mpsc channels:
//
//   engine → UI  :  Sender<Msg>            (progress, logs, completion)
//   UI → engine  :  Receiver<Reply>        (user decisions on conflicts)
//
// mpsc = Multiple Producer, Single Consumer. Rust's standard channel type.
// `Sender<T>` can be cloned and shared across threads; `Receiver<T>` cannot.

/// Messages sent from the copy engine to the forwarding thread in `main.rs`.
///
/// The forwarding thread receives these and emits them as Tauri events to
/// the JavaScript frontend. Using an enum (rather than separate channels)
/// preserves message ordering — all messages arrive in the order they were sent.
pub enum Msg {
    /// Progress bar update: (fraction 0.0–1.0, label string, ETA in seconds).
    /// The fraction is clamped to 0.98 during operation and set to 1.0 on completion.
    /// The ETA is `None` until enough speed data is gathered (warmup), or when not
    /// applicable (scan / done / report phases).
    Progress(f64, String, Option<f64>),
    /// One log line to append to the UI log panel. Always ends with `\n`.
    Log(String),
    /// Operation complete: (success: bool, one-line summary for the status bar).
    /// After sending Done, the engine thread exits.
    Done(bool, String),
    /// Figures of the finished job for the project journal. Sent just before
    /// `Done` once the copy phase has run (not on an early failure).
    Stats(JobStats),
    /// Pre-copy prompt: one or more destinations already contain files.
    /// The engine blocks on `reply_rx.recv()` until the user responds.
    NonEmptyDest(Vec<String>),
    /// Pre-copy prompt: specific files already exist in a destination.
    /// Same blocking mechanism as `NonEmptyDest`.
    Conflicts(Vec<ConflictInfo>),
}

/// What a finished job leaves in the project journal (see `project.rs`).
#[derive(Debug, Clone, Default)]
pub struct JobStats {
    /// Files copied (skipped conflicts excluded).
    pub files: u64,
    /// Bytes of those files (one copy of the source).
    pub bytes: u64,
    /// Video clips (an image sequence counts once) and their total duration
    /// in seconds. `None` when no metadata was read.
    pub clips: Option<u64>,
    pub footage_secs: Option<u64>,
    /// Camera models found in the metadata, most frequent first.
    pub cameras: Vec<String>,
    /// Reel names found in the metadata, in file order.
    pub reels: Vec<String>,
    /// Copy, flush and verification errors.
    pub errors: u64,
    /// Checksum file and reports written (one destination's copies).
    pub reports: Vec<PathBuf>,
}

/// `"01:32:07"` or `"03:45"` (metadata::FileMeta::duration) → seconds.
fn duration_secs(d: &str) -> Option<u64> {
    let parts: Vec<u64> = d.split(':').map(|p| p.trim().parse::<u64>().ok()).collect::<Option<_>>()?;
    match parts.as_slice() {
        [h, m, s] => Some(h * 3600 + m * 60 + s),
        [m, s]    => Some(m * 60 + s),
        _         => None,
    }
}

/// Clips, footage and cameras of a job, from the metadata read for the
/// reports. Frames of an image sequence share one entry.
fn clip_stats(copied: &[(PathBuf, String)], meta: &[(String, metadata::FileMeta)], have_meta: bool)
    -> (Option<u64>, Option<u64>, Vec<String>, Vec<String>)
{
    if !have_meta { return (None, None, Vec::new(), Vec::new()); }
    let mut reels: Vec<String> = Vec::new();
    for (_, m) in meta {
        let r = m.reel.trim();
        if !r.is_empty() && !reels.iter().any(|x| x == r) { reels.push(r.to_string()); }
    }
    let mut seen_seq = std::collections::HashSet::new();
    let (mut clips, mut secs) = (0u64, 0u64);
    let mut cams: Vec<(String, usize)> = Vec::new();
    for ((path, _), (_, m)) in copied.iter().zip(meta) {
        if let Some(k) = metadata::sequence_key(path) {
            if !seen_seq.insert(k) { continue; }
        }
        let Some(d) = duration_secs(&m.duration) else { continue; };
        if m.resolution.is_empty() { continue; } // audio file, not a clip
        clips += 1;
        secs += d;
        let cam = m.camera.trim();
        if !cam.is_empty() {
            match cams.iter_mut().find(|(c, _)| c == cam) {
                Some(e) => e.1 += 1,
                None => cams.push((cam.to_string(), 1)),
            }
        }
    }
    cams.sort_by(|a, b| b.1.cmp(&a.1));
    (Some(clips), Some(secs), cams.into_iter().map(|(c, _)| c).collect(), reels)
}

/// User replies sent from the UI thread back to the blocked copy engine.
///
/// Sent via `Sender<Reply>` in `main.rs` when the user clicks a dialog button.
/// The engine receives this via `reply_rx.recv()` and resumes accordingly.
pub enum Reply {
    /// Proceed — overwrite all conflicting files.
    Continue,
    /// Smart skip: skip files where size AND date match; overwrite files that differ.
    Skip,
    /// Skip all conflicting files; keep existing destination files untouched.
    SkipKeep,
    /// Abort the entire operation immediately.
    Cancel,
}

/// Per-destination conflict data — used internally during the pre-copy conflict check.
struct ConflictEntry {
    rel_path:    String,
    dst_matches: Vec<(usize, bool, bool)>, // (dst_idx, size_match, date_match)
}

/// Returns `true` when two mtimes are within 2 seconds of each other.
///
/// Exact equality fails across filesystem boundaries because different filesystems
/// have different timestamp precisions:
///   - ext4 / btrfs / XFS : nanosecond
///   - NTFS (via ntfs-3g) : 100 nanoseconds — up to 99 ns lost on round-trip
///   - FAT32               : 2 seconds
///
/// 2 seconds covers all of the above with margin.
fn mtimes_close(a: std::time::SystemTime, b: std::time::SystemTime) -> bool {
    let diff = if a >= b { a.duration_since(b) } else { b.duration_since(a) };
    diff.map(|d| d < std::time::Duration::from_secs(2)).unwrap_or(false)
}

/// Returns elapsed time since `start` as a timecode: `HH:MM:SS.d`.
///
/// Example output: `00:00:06.6`, `00:02:05.3`
fn ts(start: &Instant) -> String {
    let total = start.elapsed().as_secs_f64();
    let h = (total / 3600.0) as u64;
    let m = ((total % 3600.0) / 60.0) as u64;
    let s = total % 60.0;
    // {:04.1} → zero-padded to width 4 with 1 decimal place: "06.6", "00.0"
    format!("{:02}:{:02}:{:04.1}", h, m, s)
}

// ── Entry point ───────────────────────────────────────────────────────────────

/// Runs the full transfer pipeline: pre-checks → copy → verify → reports.
///
/// ## Blocking behaviour
/// This function **blocks** its calling thread for the entire duration of the
/// transfer (seconds to minutes). It must be called from a dedicated OS thread
/// spawned via `std::thread::spawn()` in `main.rs` — never from an async task
/// or the Tauri command handler, which would deadlock the event loop.
///
/// ## Parameters
/// - `src`                : absolute path to the source directory to copy.
/// - `destinations`       : list of destination root directories (1 or more).
/// - `hash_algo`          : which integrity check to run in Phase 2 and which
///                          checksum sidecar to write (None / Size / Md5 / Sha1 /
///                          Xxh64 / Xxh3_64 / Xxh128 / C4). `None` = copy only.
/// - `gen_csv`            : generate a `.csv` metadata table report.
/// - `gen_pdf`            : generate a `.pdf` visual report with thumbnails.
/// - `gen_html`           : generate a self-contained `.html` report with thumbnails.
/// - `gen_mhl`            : generate an ASC MHL v2.0 hash list (ignored for None/Size).
/// - `copy_as_subfolder`  : copy the source folder itself into each destination.
/// - `comment`            : per-job note for the CSV/PDF/HTML report headers (HTML).
/// - `mhl_comment`        : per-job plain-text note for the MHL `<comment>` field.
/// - `location`           : per-job shooting location for report headers and MHL.
/// - `checksum_name_override` / `report_name_override` / `report_subfolder` :
///                          optional filename/placement overrides for outputs.
/// - `settings`           : snapshot of user preferences (column flags, header text).
/// - `tx`                 : channel to send `Msg` events to the Tauri forwarding thread.
/// - `reply_rx`           : channel to receive `Reply` decisions from the user.
/// - `pc`                 : shared pause/cancel handle checked between chunks.
///
/// ## Error handling
/// Errors are reported via `Msg::Log` (appended to the UI log) and
/// `Msg::Done(false, summary)` at the end. The function never panics —
/// all error paths send a Done message and return cleanly.
pub fn run(
    src:               PathBuf,
    destinations:      Vec<PathBuf>,
    hash_algo:         HashAlgo,
    gen_csv:           bool,
    gen_pdf:           bool,
    gen_html:          bool,
    gen_mhl:           bool,
    copy_as_subfolder: bool,
    comment:           String,
    mhl_comment:       String,
    location:          String,
    checksum_name_override: String,
    report_name_override:   String,
    report_subfolder:       String,
    settings:          Settings,
    collect_meta:      bool,
    tx:                Sender<Msg>,
    reply_rx:          std::sync::mpsc::Receiver<Reply>,
    pc:                Arc<PauseCancel>,
) {
    let start = Instant::now();

    let verify   = hash_algo.needs_verify();
    let gen_hash = hash_algo.needs_hash();

    log(&tx, &format!("→  Source : {}\n", src.display()));
    for dst in &destinations { log(&tx, &format!("→  Dest   : {}\n", dst.display())); }
    if verify { log(&tx, &format!("→  Hash   : {}\n", hash_algo.log_name())); }
    log(&tx, "\n");

    let src_name = src.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "source".to_string());

    // ── Refuse destinations that would overwrite the source ──────────────────
    if let Err(msg) = check_destinations(&src, &destinations, copy_as_subfolder, &src_name) {
        log(&tx, &format!("✖  {}\n", msg));
        let _ = tx.send(Msg::Done(false, format!("✖  {}", msg)));
        return;
    }

    // ── Scan source ───────────────────────────────────────────────────────────
    let _ = tx.send(Msg::Progress(0.0, "Scanning source directory…".into(), None));
    let mut skipped: Vec<String> = Vec::new();
    let files = match collect_files(&src, &mut skipped) {
        Ok(f) => f,
        Err(e) => {
            log(&tx, &format!("✖  Cannot read source: {}\n", e));
            let _ = tx.send(Msg::Done(false, format!("✖  {}", e)));
            return;
        }
    };
    if files.is_empty() {
        log(&tx, "△  Source directory is empty.\n");
        let _ = tx.send(Msg::Done(false, "△  Source directory is empty.".into()));
        return;
    }
    log(&tx, &format!("◎  {} file(s) found\n", files.len()));
    if !skipped.is_empty() {
        log(&tx, &format!("△  {} item(s) not copied:\n", skipped.len()));
        for s in skipped.iter().take(50) { log(&tx, &format!("   ↷  {}\n", s)); }
        if skipped.len() > 50 { log(&tx, &format!("   … and {} more\n", skipped.len() - 50)); }
    }
    log(&tx, "\n");

    for dst in &destinations {
        if let Err(e) = fs::create_dir_all(dst) {
            log(&tx, &format!("✖  Cannot create {}: {}\n", dst.display(), e));
            let _ = tx.send(Msg::Done(false, format!("✖  {}", e)));
            return;
        }
    }

    // ── Pre-copy checks ───────────────────────────────────────────────────────
    let non_empty: Vec<String> = destinations.iter()
        .filter(|d| {
            let check = if copy_as_subfolder { d.join(&src_name) } else { d.to_path_buf() };
            fs::read_dir(&check)
                .map(|entries| entries.filter_map(|e| e.ok())
                    .any(|e| !is_os_system_entry(&e.file_name().to_string_lossy())))
                .unwrap_or(false)
        })
        .map(|d| d.to_string_lossy().to_string())
        .collect();
    if !non_empty.is_empty() {
        drain_replies(&reply_rx);
        let _ = tx.send(Msg::NonEmptyDest(non_empty));
        match reply_rx.recv().unwrap_or(Reply::Cancel) {
            Reply::Cancel => {
                log(&tx, "✖  Cancelled.\n");
                let _ = tx.send(Msg::Done(false, "Cancelled.".into()));
                return;
            }
            _ => {}
        }
    }

    // Detect conflicts per (file, destination) pair, comparing size and modification time.
    let conflict_entries: Vec<ConflictEntry> = files.iter().filter_map(|p| {
        let rel = p.strip_prefix(&src).unwrap_or(p);
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let src_meta = fs::metadata(p).ok();
        let dst_matches: Vec<(usize, bool, bool)> = destinations.iter().enumerate()
            .filter_map(|(i, d)| {
                let dst_path = if copy_as_subfolder { d.join(&src_name).join(rel) } else { d.join(rel) };
                if !dst_path.exists() { return None; }
                let dst_meta = fs::metadata(&dst_path).ok();
                let size_match = match (&src_meta, &dst_meta) {
                    (Some(sm), Some(dm)) => sm.len() == dm.len(),
                    _ => false,
                };
                let date_match = match (&src_meta, &dst_meta) {
                    (Some(sm), Some(dm)) => match (sm.modified(), dm.modified()) {
                        (Ok(st), Ok(dt)) => mtimes_close(st, dt),
                        _ => false,
                    },
                    _ => false,
                };
                Some((i, size_match, date_match))
            })
            .collect();
        if dst_matches.is_empty() { None } else { Some(ConflictEntry { rel_path: rel_str, dst_matches }) }
    }).collect();

    let conflict_infos: Vec<ConflictInfo> = conflict_entries.iter()
        .map(|e| ConflictInfo {
            rel_path:   e.rel_path.clone(),
            size_match: e.dst_matches.iter().all(|(_, sm, _)| *sm),
            date_match: e.dst_matches.iter().all(|(_, _, dm)| *dm),
        })
        .collect();

    // skip_pairs: (rel_path, dst_index) pairs excluded from the main copy loop
    // (size+date match → file already there, identical).
    let mut skip_pairs: std::collections::HashSet<(String, usize)> =
        std::collections::HashSet::new();
    // rename_dest_pairs: differing conflicts in "skip-and-keep" mode — the existing
    // destination file is renamed to _conflict_01 before the source is copied normally.
    let mut rename_dest_pairs: std::collections::HashSet<(String, usize)> =
        std::collections::HashSet::new();

    if !conflict_entries.is_empty() {
        drain_replies(&reply_rx);
        let _ = tx.send(Msg::Conflicts(conflict_infos));
        match reply_rx.recv().unwrap_or(Reply::Cancel) {
            Reply::Cancel => {
                log(&tx, "✖  Cancelled.\n");
                let _ = tx.send(Msg::Done(false, "Cancelled.".into()));
                return;
            }
            Reply::SkipKeep => {
                let mut skip_count   = 0usize;
                let mut rename_count = 0usize;
                for entry in &conflict_entries {
                    for &(dst_idx, size_match, date_match) in &entry.dst_matches {
                        if size_match && date_match {
                            skip_pairs.insert((entry.rel_path.clone(), dst_idx));
                            skip_count += 1;
                        } else {
                            rename_dest_pairs.insert((entry.rel_path.clone(), dst_idx));
                            rename_count += 1;
                        }
                    }
                }
                if skip_count   > 0 { log(&tx, &format!("△  Skipping {} identical file(s) (size & date match).\n", skip_count)); }
                if rename_count > 0 { log(&tx, &format!("△  {} differing file(s): existing destination copy renamed _conflict_01.\n", rename_count)); }
            }
            Reply::Skip => {
                for entry in &conflict_entries {
                    for &(dst_idx, size_match, date_match) in &entry.dst_matches {
                        if size_match && date_match {
                            skip_pairs.insert((entry.rel_path.clone(), dst_idx));
                        }
                    }
                }
                log(&tx, &format!("△  Skipping {} identical file×destination pair(s); different files will be overwritten.\n", skip_pairs.len()));
            }
            Reply::Continue => { log(&tx, "△  Conflicting files will be overwritten.\n"); }
        }
    }

    // ── Progress tracking setup ───────────────────────────────────────────────
    let file_sizes: Vec<u64> = files.iter()
        .map(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .collect();
    let total_bytes: u64 = file_sizes.iter().sum();
    let n_dst = destinations.len() as u64;
    // Size-only Phase 2 is pure stat() calls — no bytes read, no progress weight.
    let grand_total = total_bytes * n_dst
        + if gen_hash { total_bytes * (1 + n_dst) } else { 0 };
    let mut bytes_done: u64 = 0;

    // Atomic counters shared with the ticker thread.
    // bytes_done_arc: updated after each file completes (end-of-file state).
    // in_flight:      updated per chunk inside copy_file / hash_direct (intra-file).
    // dev_bytes:      cumulative per-medium counters for the per-disk speed readout.
    //                 Index 0 = source (read during Phase 2), 1..=n_dst = destinations
    //                 (written in Phase 1, read in Phase 2). Never reset.
    // is_verifying:   false during Phase 1 (copy), true during Phase 2 (verify).
    let bytes_done_arc = Arc::new(AtomicU64::new(0u64));
    let in_flight      = Arc::new(AtomicU64::new(0u64));
    let dev_bytes: Vec<Arc<AtomicU64>> =
        (0..=destinations.len()).map(|_| Arc::new(AtomicU64::new(0u64))).collect();
    let is_verifying   = Arc::new(AtomicBool::new(false));
    // Current file label shared with the ticker (e.g. "Copying clip.mxf").
    let action = Arc::new(std::sync::Mutex::new(String::new()));

    // Ticker: emits Msg::Progress every 500 ms with a 2-second speed window.
    // Runs on a dedicated thread so it never blocks the copy/hash threads.
    let ticker_stop = Arc::new(AtomicBool::new(false));
    {
        let tx_t    = tx.clone();
        let bd      = bytes_done_arc.clone();
        let inf     = in_flight.clone();
        let dev     = dev_bytes.iter().cloned().collect::<Vec<_>>();
        let is_ver  = is_verifying.clone();
        let act     = action.clone();
        let stop    = ticker_stop.clone();
        let gt      = grand_total;
        let n_dst_f = destinations.len() as f64;
        let tb      = total_bytes;   // bytes per single device (one copy of the source)
        let gh      = gen_hash;      // whether Phase 2 verification runs
        std::thread::spawn(move || {
            let n_paths = dev.len();                          // 1 (source) + n_dst
            let mut snap_dev: Vec<u64> = vec![0; n_paths];    // per-medium snapshot
            let mut speeds:   Vec<f64> = vec![0.0; n_paths];  // per-medium bytes/s
            let mut snap_t       = Instant::now();
            let     global_start = Instant::now();
            // ── Phase-aware ETA state (slowest-medium model) ──────────────────
            // The verify wall-time is governed by the slowest medium's READ speed,
            // NOT the destination count: source + all dsts are read in parallel,
            // gated by the slowest. While copying, read speeds are unknown, so we
            // proxy them with the measured (slowest) WRITE speed — reads are ≥
            // writes, so the estimate is safe and slightly conservative, and self-
            // corrects once Phase 2 measures real read speeds.
            //   ema_copy_bot : slowest destination WRITE speed (bytes/s, Phase 1)
            //   ema_ver_bot  : slowest medium  READ  speed (bytes/s, Phase 2)
            let mut ema_copy_bot: f64 = 0.0;
            let mut ema_ver_bot:  f64 = 0.0;
            const ALPHA: f64 = 0.3;        // EMA weight on the newest sample
            const WARMUP_SECS: f64 = 3.0;  // hide ETA until we have real data
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if stop.load(Ordering::Relaxed) { break; }
                let done  = bd.load(Ordering::Relaxed);
                let inflt = inf.load(Ordering::Relaxed);
                let total = done + inflt;
                let fraction = if gt > 0 { (total as f64 / gt as f64).min(0.98) } else { 0.0 };
                let verifying      = is_ver.load(Ordering::Relaxed);
                let global_elapsed = global_start.elapsed().as_secs_f64();

                // ── Per-medium speeds: 2-second window; cumulative avg in warmup ──
                // dev_bytes are cumulative per medium, so a window delta gives each
                // disk's real throughput. With many small files the per-file barrier
                // makes all disks converge to the slowest (true effective rate); on a
                // single large file they diverge, exposing each disk's real speed.
                let dev_now: Vec<u64> = dev.iter().map(|a| a.load(Ordering::Relaxed)).collect();
                let win = snap_t.elapsed().as_secs_f64();
                if win >= 2.0 {
                    for k in 0..n_paths {
                        speeds[k] = dev_now[k].saturating_sub(snap_dev[k]) as f64 / win;
                    }
                    snap_dev = dev_now.clone();
                    snap_t   = Instant::now();
                } else if global_elapsed > 0.5 && global_elapsed <= 2.0 {
                    // Still in the very first window — show a cumulative average so
                    // the readout isn't blank for the first couple of seconds.
                    for k in 0..n_paths { speeds[k] = dev_now[k] as f64 / global_elapsed; }
                }
                // Otherwise: keep the last computed window speeds between boundaries.

                // Media relevant to the current phase: copy → destinations only
                // (index 1..), verify → source + all destinations (index 0..).
                let phase_speeds: &[f64] = if verifying { &speeds[..] } else { &speeds[1..] };

                // ── ETA: the slowest active medium sets the tempo ────────────────
                let slowest = phase_speeds.iter().cloned()
                    .filter(|s| *s > 0.0)
                    .fold(f64::INFINITY, f64::min);
                if slowest.is_finite() {
                    if verifying {
                        ema_ver_bot = if ema_ver_bot == 0.0 { slowest }
                                      else { ALPHA * slowest + (1.0 - ALPHA) * ema_ver_bot };
                    } else {
                        ema_copy_bot = if ema_copy_bot == 0.0 { slowest }
                                       else { ALPHA * slowest + (1.0 - ALPHA) * ema_copy_bot };
                    }
                }
                let eta_secs: Option<f64> =
                    if global_elapsed >= WARMUP_SECS && ema_copy_bot > 0.0 {
                        let tbf = tb as f64;
                        // Remaining copy work (per slowest device) → wall-time.
                        let copy_done_dev = if verifying { tbf }
                                            else { (total as f64 / n_dst_f).min(tbf) };
                        let rem_copy = (tbf - copy_done_dev).max(0.0) / ema_copy_bot;
                        // Remaining verify work (per slowest device) → wall-time.
                        let rem_verify = if gh {
                            let read_speed = if verifying && ema_ver_bot > 0.0 { ema_ver_bot }
                                             else { ema_copy_bot };  // proxy during copy
                            let ver_done_dev = if verifying {
                                ((total as f64 - tbf * n_dst_f) / (n_dst_f + 1.0)).max(0.0)
                            } else { 0.0 };
                            (tbf - ver_done_dev).max(0.0) / read_speed
                        } else { 0.0 };
                        Some(rem_copy + rem_verify)
                    } else {
                        None
                    };

                // ── Label: real speed of each disk, joined by " / " ──────────────
                let agg: f64 = phase_speeds.iter().sum();
                let action_str = act.lock().unwrap().clone();
                let label = if agg >= 100.0 {
                    let parts: Vec<String> = phase_speeds.iter().map(|s| fmt_speed(*s)).collect();
                    let speed_str = if verifying {
                        format!("R: {}", parts.join(" / "))
                    } else {
                        format!("W: {}", parts.join(" / "))
                    };
                    if action_str.is_empty() { speed_str }
                    else { format!("{} — {}", action_str, speed_str) }
                } else {
                    action_str
                };
                let _ = tx_t.send(Msg::Progress(fraction, label, eta_secs));
            }
        });
    }
    // RAII guard: sets ticker_stop on every return path so the ticker exits cleanly.
    struct TickerGuard(Arc<AtomicBool>);
    impl Drop for TickerGuard { fn drop(&mut self) { self.0.store(true, Ordering::Relaxed); } }
    let _ticker = TickerGuard(ticker_stop);

    // ══════════════════════════════════════════════════════════════════════════
    // PHASE 1 — Kernel copy, file by file, destinations in parallel
    //
    // Files are processed sequentially to avoid read-head contention on HDD.
    // For each file, all destination copies run in parallel via rayon —
    // each destination gets its own thread. Efficient when destinations are
    // on separate buses (USB, Thunderbolt, NVMe).
    //
    // Linux sync strategy: instead of sync_all() (fsync) after each individual
    // file, a single syncfs() per destination filesystem is issued at the END
    // of the whole copy loop. syncfs(2) flushes all dirty pages on the filesystem
    // in one kernel round-trip, equivalent to fsync() on every written file but
    // with far fewer IPC transitions to FUSE daemons (ntfs-3g, fuse-exfat) where
    // each fsync triggers a full flush and is very expensive.
    //
    // Other platforms: sync_all() (fsync) is called per-file as before, giving
    // per-file crash-safety granularity.
    // ══════════════════════════════════════════════════════════════════════════

    // ── Linux: detect FUSE-mounted filesystems ────────────────────────────────
    //
    // FUSE filesystems (ntfs-3g, fuse-exfat, sshfs …) have two critical quirks:
    //
    //   1. O_DIRECT returns EINVAL: Phase 2 hash_direct() falls back to buffered
    //      I/O, which reads from the page cache instead of the physical disk.
    //      Without mitigation, this breaks the disk-to-disk integrity guarantee.
    //
    //   2. fsync is slow: ntfs-3g serialises every fsync through the FUSE daemon,
    //      making N×M per-file fsync calls very expensive (N files × M destinations).
    //
    // Mitigations applied when FUSE is detected:
    //   • Phase 1 end   : syncfs() once per destination filesystem (see below).
    //   • Phase 2 start : posix_fadvise(FADV_DONTNEED) on each FUSE path before
    //                     hashing, evicting pages so the buffered read hits disk.
    //
    // FUSE_SUPER_MAGIC = 0x65735546 (linux/magic.h) — reported by all FUSE mounts.
    #[cfg(target_os = "linux")]
    let (fuse_src, fuse_dests, any_fuse) = {
        let src_fuse   = is_fuse_path(&src);
        let dests_fuse: Vec<bool> = destinations.iter().map(|d| is_fuse_path(d)).collect();
        let any        = src_fuse || dests_fuse.iter().any(|&f| f);
        (src_fuse, dests_fuse, any)
    };

    #[cfg(target_os = "linux")]
    if any_fuse {
        log(&tx, "△  FUSE filesystem detected (e.g. ntfs-3g)\n");
        log(&tx, "   Phase 1: syncfs per filesystem instead of per-file fsync\n");
        log(&tx, "   Phase 2: fadvise(DONTNEED) before each hash to ensure disk reads\n\n");
    }

    log(&tx, &format!("── Phase 1 — Copy {} ──────────────────────\n", ts(&start)));

    // Create all source subdirectories on every destination, including empty ones.
    // The per-file create_dir_all below only covers parents of copied files,
    // so empty directories would otherwise be silently skipped.
    if let Ok(src_dirs) = collect_dirs(&src) {
        for src_dir in &src_dirs {
            let rel = src_dir.strip_prefix(&src).unwrap_or(src_dir);
            for dst in &destinations {
                let dst_dir = if copy_as_subfolder {
                    dst.join(&src_name).join(rel)
                } else {
                    dst.join(rel)
                };
                if let Err(e) = fs::create_dir_all(&dst_dir) {
                    log(&tx, &format!("  △  mkdir {}: {}\n", dst_dir.display(), e));
                }
            }
        }
    }

    let mut copied: Vec<(PathBuf, String)> = Vec::new();
    // Source size of each entry of `copied` (same index). `file_sizes` is indexed
    // on `files`, which diverges from `copied` as soon as one file fails.
    let mut copied_sizes: Vec<u64> = Vec::new();
    // Per entry of `copied`: one flag per destination, true when the file is
    // complete there. A file that failed on one destination but succeeded on
    // another stays in `copied`, so the good destinations still list it.
    let mut copied_dst_ok: Vec<Vec<bool>> = Vec::new();
    // "relative path → destination" for every failed file × destination pair.
    let mut copy_failed: Vec<String> = Vec::new();
    // Number of files with at least one failed destination.
    let mut copy_errors = 0usize;
    // Destination-wide flush failures (syncfs / FlushFileBuffers): data may not
    // be on disk even though every write() succeeded.
    let mut flush_errors = 0usize;

    for (idx, src_path) in files.iter().enumerate() {
        if let Err(_) = pc.wait_if_paused() {
            log(&tx, "✖  Cancelled.\n");
            let _ = tx.send(Msg::Done(false, "Cancelled.".into()));
            return;
        }
        let rel     = src_path.strip_prefix(&src).unwrap_or(src_path);
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let fsize   = file_sizes[idx];

        in_flight.store(0, Ordering::Relaxed);
        *action.lock().unwrap() = format!("Copying {}", rel_str);

        // Filter destinations: exclude those where this file is already complete (size + date match).
        let dst_entries: Vec<(usize, PathBuf)> = destinations.iter().enumerate()
            .filter(|(i, _)| !skip_pairs.contains(&(rel_str.clone(), *i)))
            .map(|(i, d)| (i, if copy_as_subfolder { d.join(&src_name).join(rel) } else { d.join(rel) }))
            .collect();

        for (i, d) in destinations.iter().enumerate() {
            if skip_pairs.contains(&(rel_str.clone(), i)) {
                log(&tx, &format!("  ↷  skipped (size & date match): {} → {}\n", rel_str, d.display()));
            }
        }

        if dst_entries.is_empty() {
            // All destinations already have this file — add to `copied` for verification/reports.
            copied.push((src_path.clone(), rel_str.clone()));
            copied_sizes.push(fsize);
            copied_dst_ok.push(vec![true; destinations.len()]);
            bytes_done += fsize * n_dst;
            bytes_done_arc.store(bytes_done, Ordering::Relaxed);
            continue;
        }

        // Status of this file on each destination (true = complete there).
        // Destinations skipped above (identical file already present) are ok.
        let mut dst_ok: Vec<bool> = vec![true; destinations.len()];

        // Create subdirectories in active destinations only.
        for (i, dst_path) in &dst_entries {
            if let Some(parent) = dst_path.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    log(&tx, &format!("  ✖  mkdir {}: {}\n", parent.display(), e));
                    dst_ok[*i] = false;
                }
            }
        }

        // Rename conflicting destination files before overwriting (skip-and-keep mode).
        // If the rename fails, that destination is left untouched for this file
        // (the user asked to keep the existing file) and counts as failed.
        for (i, dst_path) in dst_entries.iter() {
            if !dst_ok[*i] { continue; }
            if rename_dest_pairs.contains(&(rel_str.clone(), *i)) && dst_path.exists() {
                let conflict_path = find_conflict_rename(dst_path);
                match fs::rename(dst_path, &conflict_path) {
                    Ok(_)  => log(&tx, &format!("  ↷  existing file renamed: {} → {}\n",
                        dst_path.file_name().unwrap_or_default().to_string_lossy(),
                        conflict_path.file_name().unwrap_or_default().to_string_lossy())),
                    Err(e) => {
                        log(&tx, &format!(
                            "  ✖  could not rename existing {}: {} — kept, not overwritten\n",
                            dst_path.display(), e));
                        dst_ok[*i] = false;
                    }
                }
            }
        }
        let (dst_paths, dst_indices): (Vec<PathBuf>, Vec<usize>) = dst_entries.iter()
            .filter(|(i, _)| dst_ok[*i])
            .map(|(i, p)| (p.clone(), *i))
            .unzip();

        // Copy to active destinations in parallel.
        let copy_results: Vec<io::Result<u64>> = dst_paths.par_iter().enumerate()
            .map(|(i, dst_path)| {
                // dst_indices[i] maps this (possibly filtered) slot back to the
                // original destination index → per-device counter (0 = source).
                let tally = ByteTally { total: &in_flight, device: &dev_bytes[dst_indices[i] + 1] };
                copy_file(src_path, dst_path, &pc, &tally)
            })
            .collect();

        for (i, res) in copy_results.iter().enumerate() {
            if let Err(e) = res {
                if e.kind() == io::ErrorKind::Interrupted {
                    log(&tx, "✖  Cancelled.\n");
                    let _ = tx.send(Msg::Done(false, "Cancelled.".into()));
                    return;
                }
                log(&tx, &format!("  ✖  → {}: {}\n", destinations[dst_indices[i]].display(), e));
                dst_ok[dst_indices[i]] = false;
            }
        }

        // macOS: fsync each destination file immediately after copy.
        // Per-file fsync gives crash-safety granularity on macOS (APFS/HFS+
        // where fsync is cheap). Linux uses a single syncfs() after all files
        // (see below). Windows uses a batch flush after all files (see below)
        // — per-file FlushFileBuffers on FAT/exFAT is catastrophically slow
        // because each call forces a FAT-chain + directory-entry metadata write,
        // serialising copy→flush→copy→flush and dropping throughput ~13×.
        #[cfg(target_os = "macos")]
        {
            let sync_results: Vec<(usize, io::Result<()>)> = dst_paths.par_iter().zip(dst_indices.par_iter())
                .filter(|(_, i)| dst_ok[**i])
                .map(|(dst_path, i)| (*i, fs::OpenOptions::new().write(true).open(dst_path)
                    .and_then(|f| f.sync_all())))
                .collect();
            for (i, res) in &sync_results {
                if let Err(e) = res {
                    log(&tx, &format!("  ✖  sync {}: {}\n", destinations[*i].display(), e));
                    dst_ok[*i] = false;
                }
            }
        }

        bytes_done += fsize * n_dst;
        bytes_done_arc.store(bytes_done, Ordering::Relaxed);

        let failed_here: Vec<usize> = (0..destinations.len()).filter(|i| !dst_ok[*i]).collect();
        for i in &failed_here {
            copy_failed.push(format!("{}  →  {}", rel_str, destinations[*i].display()));
        }
        if !failed_here.is_empty() { copy_errors += 1; }
        if dst_ok.iter().any(|&ok| ok) {
            if failed_here.is_empty() {
                log(&tx, &format!("  ✓  {}\n", rel_str));
            } else {
                log(&tx, &format!("  △  {} — copied to {}/{} destination(s)\n",
                    rel_str, destinations.len() - failed_here.len(), destinations.len()));
            }
            copied.push((src_path.clone(), rel_str.clone()));
            copied_sizes.push(fsize);
            copied_dst_ok.push(dst_ok);
        }
    }

    // ── Linux: single syncfs() per destination filesystem ────────────────────
    //
    // All file copies are now buffered in the kernel page cache (data is correct
    // in RAM, not yet guaranteed on physical disk). We flush everything at once
    // with syncfs(2), which is equivalent to calling fsync() on every written
    // file on that filesystem, but in one kernel round-trip instead of N×M.
    //
    // We deduplicate by st_dev (device number): two destination paths that share
    // the same mounted filesystem (same st_dev) need only one syncfs() call.
    // In the common case — each destination on a separate drive — there is one
    // syncfs() per destination, matching the previous per-file fsync() count.
    //
    // syncfs() is called unconditionally, even when verify=false: the user always
    // wants their data persisted on disk, regardless of hash verification.
    //
    // If syncfs() fails, the job fails: a deferred write error (e.g. a USB drive
    // dropping out during writeback) surfaces only here. A hash verification
    // might catch it, but size-only and copy-only modes would not, so the error
    // is always counted (`flush_errors`).
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        // Track which physical devices have already been synced.
        // st_dev uniquely identifies a mounted filesystem on Linux.
        let mut synced_devs: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for dst in &destinations {
            // stat() the destination root to obtain its device number.
            // On error (destination was never created), skip silently.
            let dev = fs::metadata(dst).map(|m| m.dev()).unwrap_or(0);
            if synced_devs.insert(dev) {
                // This device has not been synced yet — flush it now.
                if let Err(e) = syncfs_dir(dst) {
                    log(&tx, &format!(
                        "  ✖  syncfs {} failed: {} — data may not be on disk\n",
                        dst.display(), e));
                    flush_errors += 1;
                }
            }
            // dev == 0 or already synced: skip without logging (normal case).
        }
    }

    // ── Windows: single batch flush after all files are copied ───────────────
    //
    // Per-file FlushFileBuffers (sync_all) is skipped in the copy loop above.
    // All file data now sits in the Windows write-back cache. We issue one
    // parallel flush of every written file here, before Phase 2 hashing, so
    // that FILE_FLAG_NO_BUFFERING reads in Phase 2 see on-disk data.
    //
    // Flushing after all copies lets the Windows cache manager write all dirty
    // pages in a single large sequential pass — far more efficient than the
    // per-file pattern which forces one FAT-chain + directory-entry metadata
    // update per file, each blocking the next copy.
    #[cfg(target_os = "windows")]
    {
        log(&tx, "△  Windows: flushing write cache to storage…\n");
        let flush_paths: Vec<PathBuf> = copied.iter().flat_map(|(_, rel_str)| {
            let rel_native = rel_str.replace('/', "\\");
            destinations.iter().map(|dst| {
                if copy_as_subfolder {
                    dst.join(&src_name).join(&rel_native)
                } else {
                    dst.join(&rel_native)
                }
            }).collect::<Vec<_>>()
        }).collect();
        let flush_failures: Vec<(PathBuf, io::Error)> = flush_paths.par_iter()
            .filter_map(|path| {
                let res = fs::OpenOptions::new().write(true).open(path)
                    .and_then(|f| f.sync_all());
                res.err().map(|e| (path.clone(), e))
            })
            .collect();
        for (path, e) in &flush_failures {
            log(&tx, &format!("  ✖  flush {} failed: {} — data may not be on disk\n",
                path.display(), e));
        }
        flush_errors += flush_failures.len();
    }

    log(&tx, &format!("\n── Phase 1 complete {} ─────────────────────\n", ts(&start)));

    // ── Metadata extraction (only when CSV, PDF, or HTML is requested) ───────
    // Metadata feeds the reports and, with a project open, the journal
    // (clips, footage, cameras).
    let have_meta = gen_csv || gen_pdf || gen_html || collect_meta;
    if have_meta {
        log(&tx, &format!("\n── Metadata {} ─────────────────────────────\n", ts(&start)));
    }
    let meta_entries: Vec<(String, metadata::FileMeta)> = if have_meta {
        // Image sequences (DPX / EXR / ARRIRAW): mediainfo on the first frame
        // of each sequence only; the other frames reuse its media fields.
        let mut first_of_seq: std::collections::HashMap<(PathBuf, String), usize> =
            std::collections::HashMap::new();
        for (i, (src_path, _)) in copied.iter().enumerate() {
            if let Some(k) = metadata::sequence_key(src_path) { first_of_seq.entry(k).or_insert(i); }
        }
        let is_leader = |i: usize, p: &Path| metadata::sequence_key(p)
            .map_or(true, |k| first_of_seq.get(&k) == Some(&i));
        let leaders: std::collections::HashMap<usize, metadata::FileMeta> = copied.par_iter().enumerate()
            .filter(|(i, (p, _))| is_leader(*i, p))
            .map(|(i, (p, _))| (i, metadata::extract(p)))
            .collect();
        copied.iter().enumerate()
            .map(|(i, (src_path, rel_str))| {
                let meta = match leaders.get(&i) {
                    Some(m) => m.clone(),
                    None => {
                        let k = metadata::sequence_key(src_path).expect("non-leader is a sequence frame");
                        metadata::extract_like(src_path, &leaders[&first_of_seq[&k]])
                    }
                };
                (rel_str.clone(), meta)
            })
            .collect()
    } else {
        copied.iter()
            .map(|(src_path, rel_str)| {
                let name = src_path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                (rel_str.clone(), metadata::FileMeta { name, ..Default::default() })
            })
            .collect()
    };

    // ── Copy-only path ────────────────────────────────────────────────────────
    let (clips, footage_secs, cameras, reels) = clip_stats(&copied, &meta_entries, have_meta);
    let job_stats = |errors: usize, reports: Vec<PathBuf>| JobStats {
        files: copied.len() as u64,
        bytes: copied_sizes.iter().sum(),
        clips, footage_secs, cameras: cameras.clone(), reels: reels.clone(),
        errors: errors as u64,
        reports,
    };

    if !verify {
        let no_hashes: Vec<(FileHashes, Vec<bool>)> =
            copied_dst_ok.iter().map(|ok| (FileHashes::default(), ok.clone())).collect();
        let reports = generate_reports(&tx, &destinations, &src_name, copy_as_subfolder, &src, total_bytes,
                         &meta_entries, &no_hashes,
                         hash_algo, gen_csv, gen_pdf, gen_html, gen_mhl, false,
                         &comment, &mhl_comment, &location,
                         &checksum_name_override, &report_name_override, &report_subfolder,
                         &settings);
        restore_dir_mtimes(&src, &destinations, copy_as_subfolder, &src_name);
        log_failed_copies(&tx, &copy_failed, flush_errors);
        let _ = tx.send(Msg::Progress(1.0, "Done".into(), None));
        let total_errors = copy_errors + flush_errors;
        let _ = tx.send(Msg::Stats(job_stats(total_errors, reports)));
        if total_errors == 0 {
            let summary = format!("✓  {} file(s) copied to {} destination(s) — no verification",
                copied.len(), destinations.len());
            log(&tx, &format!("\n{}\n", summary));
            let _ = tx.send(Msg::Done(true, summary));
        } else {
            let complete = copied_dst_ok.iter().filter(|v| v.iter().all(|&ok| ok)).count();
            let summary = format!("△  {} error(s) — {}/{} file(s) copied to every destination — no verification",
                total_errors, complete, files.len());
            log(&tx, &format!("\n{}\n", summary));
            let _ = tx.send(Msg::Done(false, summary));
        }
        return;
    }

    // ══════════════════════════════════════════════════════════════════════════
    // PHASE 2 — Verification
    //
    // Two paths depending on what the user requested:
    //
    // A) Size check (gen_size): compare source vs destination file sizes via
    //    fs::metadata() — no disk reads, completes in milliseconds.
    //
    // B) Hash check (gen_md5 / gen_xxh): re-read source and all destinations
    //    with O_DIRECT / F_NOCACHE / FILE_FLAG_NO_BUFFERING to hash what is
    //    physically on disk, then compare digests.
    // ══════════════════════════════════════════════════════════════════════════
    log(&tx, &format!("\n── Phase 2 — Verification {} ──────────────\n", ts(&start)));
    is_verifying.store(true, Ordering::Relaxed);

    let n_files = copied.len();
    // Per file: source hash + one flag per destination (starts from the Phase 1
    // status; a destination that was not copied stays false and is not read).
    let mut results: Vec<(FileHashes, Vec<bool>)> = copied_dst_ok.iter()
        .map(|ok| (FileHashes::default(), ok.clone()))
        .collect();
    // Number of files that failed verification on at least one destination.
    let mut verify_errors = 0usize;
    // One warning per path (source + each destination) when the hash had to
    // fall back to a buffered read.
    let mut buffered_warned = vec![false; 1 + destinations.len()];

    let dst_file_path = |dst: &Path, rel_str: &str| -> PathBuf {
        let rel_native = rel_str.replace('/', std::path::MAIN_SEPARATOR_STR);
        if copy_as_subfolder { dst.join(&src_name).join(&rel_native) } else { dst.join(&rel_native) }
    };

    if hash_algo == HashAlgo::Size {
        // ── Path A: fast file-size comparison ────────────────────────────────
        for (file_idx, (_src_path, rel_str)) in copied.iter().enumerate() {
            if let Err(_) = pc.wait_if_paused() {
                log(&tx, "✖  Cancelled.\n");
                let _ = tx.send(Msg::Done(false, "Cancelled.".into()));
                return;
            }
            let src_size = copied_sizes[file_idx];

            *action.lock().unwrap() = format!("Checking size {}/{} — {}", file_idx + 1, n_files, rel_str);

            let mut mismatch = false;
            for (i, dst) in destinations.iter().enumerate() {
                if !results[file_idx].1[i] { continue; } // not copied there
                match fs::metadata(dst_file_path(dst, rel_str)) {
                    Ok(m) if m.len() != src_size => {
                        log(&tx, &format!(
                            "  ✖  SIZE MISMATCH — {}\n     src: {} B  dst[{}]: {} B\n",
                            rel_str, src_size, i + 1, m.len()));
                        results[file_idx].1[i] = false;
                        mismatch = true;
                    }
                    Err(e) => {
                        log(&tx, &format!(
                            "  ✖  stat error {} (dst[{}]): {}\n", rel_str, i + 1, e));
                        results[file_idx].1[i] = false;
                        mismatch = true;
                    }
                    _ => {}
                }
            }
            if mismatch {
                verify_errors += 1;
            } else if results[file_idx].1.iter().all(|&ok| ok) {
                log(&tx, &format!("  ✓  {}  [{} B]\n", rel_str, src_size));
            }
        }
    } else {
        // ── Path B: hash from physical storage ───────────────────────────────
        //
        // Reads use O_DIRECT on Linux, F_NOCACHE on macOS, FILE_FLAG_NO_BUFFERING
        // on Windows, so we hash what is physically on disk, not cached RAM.
        // For each file: the source and every destination it was copied to are
        // hashed in parallel.
        for (file_idx, (src_path, rel_str)) in copied.iter().enumerate() {
            if let Err(_) = pc.wait_if_paused() {
                log(&tx, "✖  Cancelled.\n");
                let _ = tx.send(Msg::Done(false, "Cancelled.".into()));
                return;
            }
            let fsize = copied_sizes[file_idx];

            in_flight.store(0, Ordering::Relaxed);
            *action.lock().unwrap() = format!("Verifying {}/{} — {}", file_idx + 1, n_files, rel_str);

            // Paths to hash: [source, destinations the file was copied to].
            // `slots[k]` = index in `destinations` of all_paths[k + 1].
            let slots: Vec<usize> = (0..destinations.len())
                .filter(|i| results[file_idx].1[*i]).collect();
            let mut all_paths: Vec<PathBuf> = vec![src_path.clone()];
            for &i in &slots { all_paths.push(dst_file_path(&destinations[i], rel_str)); }
            // Device counter / FUSE flag / warning slot of all_paths[k]:
            // 0 = source, i + 1 = destination i.
            let dev_of = |k: usize| if k == 0 { 0 } else { slots[k - 1] + 1 };

            // Linux, FUSE paths (ntfs-3g, fuse-exfat…): O_DIRECT is refused and
            // hash_direct() falls back to a buffered read; evicting the pages
            // written in Phase 1 makes that read go to the device.
            #[cfg(target_os = "linux")]
            {
                for (k, path) in all_paths.iter().enumerate() {
                    let path_is_fuse = if k == 0 { fuse_src } else { fuse_dests[slots[k - 1]] };
                    if path_is_fuse { fadvise_dontneed(path); }
                }
            }

            let hash_results: Vec<io::Result<(FileHashes, bool)>> = all_paths.par_iter().enumerate()
                .map(|(k, path)| {
                    let tally = ByteTally { total: &in_flight, device: &dev_bytes[dev_of(k)] };
                    hash_direct(path, hash_algo, &pc, &tally)
                })
                .collect();

            let mut hashes: Vec<Option<FileHashes>> = Vec::with_capacity(hash_results.len());
            for (k, r) in hash_results.into_iter().enumerate() {
                let label = if k == 0 { "source".to_string() }
                            else { destinations[slots[k - 1]].display().to_string() };
                match r {
                    Ok((h, buffered)) => {
                        if buffered && !buffered_warned[dev_of(k)] {
                            buffered_warned[dev_of(k)] = true;
                            log(&tx, &format!(
                                "  △  {}: direct I/O unavailable — verifying with a buffered read (page cache dropped first on Linux)\n",
                                label));
                        }
                        hashes.push(Some(h));
                    }
                    Err(e) => {
                        if e.kind() == io::ErrorKind::Interrupted {
                            log(&tx, "✖  Cancelled.\n");
                            let _ = tx.send(Msg::Done(false, "Cancelled.".into()));
                            return;
                        }
                        log(&tx, &format!("  ✖  read error {} ({}): {}\n", rel_str, label, e));
                        hashes.push(None);
                    }
                }
            }

            let mut failed = false;
            match &hashes[0] {
                None => {
                    // Source unreadable: nothing can be verified for this file.
                    for &i in &slots { results[file_idx].1[i] = false; }
                    failed = !slots.is_empty();
                }
                Some(src_hash) => {
                    for (k, dst_hash) in hashes[1..].iter().enumerate() {
                        let i = slots[k];
                        match dst_hash {
                            Some(h) if src_hash.matches(h) => {}
                            Some(h) => {
                                log(&tx, &format!(
                                    "  ✖  MISMATCH — {}\n     src: {}\n     dst[{}]: {}\n",
                                    rel_str, src_hash.short(), i + 1, h.short()));
                                results[file_idx].1[i] = false;
                                failed = true;
                            }
                            None => { results[file_idx].1[i] = false; failed = true; }
                        }
                    }
                    results[file_idx].0 = src_hash.clone();
                    if !failed && results[file_idx].1.iter().all(|&ok| ok) {
                        log(&tx, &format!("  ✓  {}  [{}]\n", rel_str, src_hash.short()));
                    }
                }
            }
            if failed { verify_errors += 1; }

            bytes_done += fsize * (1 + n_dst);
            bytes_done_arc.store(bytes_done, Ordering::Relaxed);
        }
    }

    log(&tx, &format!("\n── Phase 2 complete {} ─────────────────────\n", ts(&start)));

    // ── Phase 3: reports ──────────────────────────────────────────────────────
    let reports = generate_reports(&tx, &destinations, &src_name, copy_as_subfolder, &src, total_bytes,
                     &meta_entries, &results,
                     hash_algo, gen_csv, gen_pdf, gen_html, gen_mhl, true,
                     &comment, &mhl_comment, &location,
                     &checksum_name_override, &report_name_override, &report_subfolder,
                     &settings);

    if verify_errors > 0 {
        log(&tx, "\n━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
        log(&tx, &format!("⚠  {} file(s) failed verification:\n", verify_errors));
        for (i, (_, rel)) in copied.iter().enumerate() {
            for (d, ok) in results[i].1.iter().enumerate() {
                // Copy failures are listed separately below.
                if !ok && copied_dst_ok[i][d] {
                    log(&tx, &format!("   ✖  {}  →  {}\n", rel, destinations[d].display()));
                }
            }
        }
        log(&tx, "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
    }
    restore_dir_mtimes(&src, &destinations, copy_as_subfolder, &src_name);
    log_failed_copies(&tx, &copy_failed, flush_errors);

    let total_errors = copy_errors + flush_errors + verify_errors;
    let _ = tx.send(Msg::Progress(1.0, "Done".into(), None));
    let _ = tx.send(Msg::Stats(job_stats(total_errors, reports)));
    let hash_label = if verify {
        format!(" — {} verified", hash_algo.log_name())
    } else {
        String::new()
    };
    if total_errors == 0 {
        let summary = format!("✓  {} file(s) — {} destination(s){}",
            copied.len(), destinations.len(), hash_label);
        log(&tx, &format!("\n{}\n", summary));
        let _ = tx.send(Msg::Done(true, summary));
    } else {
        // Files that are complete and verified on every destination.
        let ok = results.iter().filter(|(_, v)| v.iter().all(|&b| b)).count();
        let summary = format!("△  {} error(s) — {}/{} file(s) OK on every destination",
            total_errors, ok, files.len());
        log(&tx, &format!("\n{}\n", summary));
        let _ = tx.send(Msg::Done(false, summary));
    }
}

/// Resolves `p` like `canonicalize`, but also for a path that does not exist
/// yet: the deepest existing ancestor is canonicalized and the missing tail
/// appended. Used to compare destinations that will be created by the job.
fn canonical_lenient(p: &Path) -> PathBuf {
    use std::path::Component;
    // Walk the components, canonicalizing as long as the path exists (so
    // symlinks are resolved before any ".." is applied), and appending the
    // rest lexically once a component does not exist yet.
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut cur = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => { cur.pop(); }
            other => {
                cur.push(other.as_os_str());
                if let Ok(c) = cur.canonicalize() { cur = c; }
            }
        }
    }
    cur
}

/// Refuses a job whose files would land on the source itself: a destination
/// folder equal to the source or inside it, or two destinations resolving to
/// the same folder (parallel writes to the same files).
fn check_destinations(src: &Path, destinations: &[PathBuf], copy_as_subfolder: bool, src_name: &str)
    -> Result<(), String>
{
    let src_c = canonical_lenient(src);
    let mut seen: Vec<PathBuf> = Vec::new();
    for dst in destinations {
        let target = if copy_as_subfolder { dst.join(src_name) } else { dst.clone() };
        let target_c = canonical_lenient(&target);
        if target_c == src_c || target_c.starts_with(&src_c) {
            return Err(format!(
                "Destination {} would write into the source folder {} — refused.",
                target.display(), src.display()));
        }
        if seen.contains(&target_c) {
            return Err(format!(
                "Destination {} is listed twice (same folder) — refused.", target.display()));
        }
        seen.push(target_c);
    }
    Ok(())
}

/// True when both paths exist and are the same file on disk.
fn is_same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (a.canonicalize(), b.canonicalize()) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

/// Hashes one file for the Verifier the same way Phase 2 does: cache-bypassing
/// read (O_DIRECT / F_NOCACHE / NO_BUFFERING, buffered fallback only when
/// direct I/O is unavailable), pausable and cancellable inside the file
/// (`ErrorKind::Interrupted` on cancel).
pub(crate) fn hash_file_verified(path: &Path, algo: HashAlgo, pc: &Arc<PauseCancel>) -> io::Result<String> {
    let total  = AtomicU64::new(0);
    let device = AtomicU64::new(0);
    let tally  = ByteTally { total: &total, device: &device };
    let (h, _buffered) = hash_direct(path, algo, pc, &tally)?;
    h.hash.ok_or_else(|| io::Error::new(io::ErrorKind::Other, "no digest computed"))
}

/// Discards replies left over from an earlier prompt (e.g. a double click),
/// so the next prompt gets the user's answer to THAT prompt.
fn drain_replies(reply_rx: &std::sync::mpsc::Receiver<Reply>) {
    while reply_rx.try_recv().is_ok() {}
}

/// Gives every copied folder the modification date of its source folder
/// (files already keep theirs). Done at the very end of the job: creating
/// files, checksum files or the ascmhl/ history inside a folder updates its
/// date. The destination root itself is left alone when copying without a
/// subfolder (it is the user's folder, not a copy of the source).
fn restore_dir_mtimes(src: &Path, destinations: &[PathBuf], copy_as_subfolder: bool, src_name: &str) {
    let mut dirs: Vec<PathBuf> = collect_dirs(src).unwrap_or_default();
    if copy_as_subfolder { dirs.push(src.to_path_buf()); }
    for src_dir in &dirs {
        let Some(mtime) = fs::metadata(src_dir).ok().and_then(|m| m.modified().ok()) else { continue };
        let rel = src_dir.strip_prefix(src).unwrap_or(Path::new(""));
        for dst in destinations {
            let base = if copy_as_subfolder { dst.join(src_name) } else { dst.clone() };
            let dst_dir = if rel.as_os_str().is_empty() { base } else { base.join(rel) };
            if dst_dir.is_dir() { set_dir_mtime(&dst_dir, mtime); }
        }
    }
}

/// Sets a directory's modification time (best effort).
fn set_dir_mtime(path: &Path, mtime: std::time::SystemTime) {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path_c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
        let dur = mtime.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let times = [
            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
            libc::timespec { tv_sec: dur.as_secs() as libc::time_t, tv_nsec: dur.subsec_nanos() as _ },
        ];
        unsafe { libc::utimensat(libc::AT_FDCWD, path_c.as_ptr(), times.as_ptr(), 0); }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A directory handle needs FILE_FLAG_BACKUP_SEMANTICS; FILE_WRITE_ATTRIBUTES
        // is enough to change its times.
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        if let Ok(f) = fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        {
            let _ = f.set_modified(mtime);
        }
    }
}

/// Logs the files that could not be copied and any destination flush failure,
/// so the end-of-job summary lists every problem, not only verification ones.
fn log_failed_copies(tx: &Sender<Msg>, copy_failed: &[String], flush_errors: usize) {
    if copy_failed.is_empty() && flush_errors == 0 { return; }
    log(tx, "\n━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
    if !copy_failed.is_empty() {
        log(tx, &format!("⚠  could not be copied ({} file × destination):\n", copy_failed.len()));
        for rel in copy_failed { log(tx, &format!("   ✖  {}\n", rel)); }
    }
    if flush_errors > 0 {
        log(tx, &format!(
            "⚠  {} flush error(s): data may not have reached the disk — re-copy or verify with a hash.\n",
            flush_errors));
    }
    log(tx, "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
}

// ── Direct I/O hash (bypasses OS page cache) ──────────────────────────────────

/// Opens a file with cache-bypassing flags and hashes its content.
///
/// ## Why bypass the cache?
///
/// After `syncfs()` (Linux) or `sync_all()` (other platforms), the page cache
/// and physical disk are identical. However, reading through the cache means we
/// might be comparing two identical RAM copies rather than verifying what is on
/// disk. Direct I/O forces the read to come from the storage device itself,
/// making the verification a true end-to-end integrity check.
///
/// ## FUSE fallback
///
/// On FUSE filesystems (ntfs-3g, fuse-exfat …), O_DIRECT returns EINVAL.
/// The caller (`run()`) must call `posix_fadvise(FADV_DONTNEED)` on the path
/// before invoking this function. That evicts the pages from the kernel page
/// cache so that the buffered fallback inside `hash_direct` reads from the FUSE
/// driver → physical disk, restoring the disk-to-disk guarantee. See
/// `fadvise_dontneed()` and the Phase 2 loop in `run()`.
///
/// ## Platform implementations
///
/// ### Linux — O_DIRECT
/// O_DIRECT bypasses the page cache entirely. The kernel transfers data
/// directly between the storage device and the userspace buffer.
/// Requirements: buffer must be aligned to the sector size (512 or 4096 bytes).
/// We use `aligned_buf()` to guarantee 4096-byte alignment.
///
/// ### macOS — F_NOCACHE
/// macOS does not support O_DIRECT on most filesystems (APFS, HFS+).
/// Instead, `fcntl(F_NOCACHE, 1)` disables the unified buffer cache (UBC)
/// for this file descriptor. Equivalent effect: reads bypass the cache.
/// No alignment requirement — the standard read() API is used.
///
/// ### Windows — FILE_FLAG_NO_BUFFERING
/// Opens the file with CreateFile() using FILE_FLAG_NO_BUFFERING.
/// Similar to O_DIRECT: bypasses the Windows cache manager.
/// Requires buffer alignment to the volume sector size (typically 512 bytes).
/// We use the same 4096-aligned buffer as Linux.
///
/// ## Fallback
/// Falls back to a buffered read ONLY when direct I/O is not available for this
/// file: the cache-bypassing open fails (FUSE, network share, overlay…) or the
/// first reads are rejected for alignment (EINVAL / ERROR_INVALID_PARAMETER).
/// A genuine read error (EIO, bad sector, unplugged drive…) is returned as is:
/// re-reading through the page cache could hash the data still in RAM from
/// Phase 1 and report a damaged file as verified.
///
/// Returns the hashes and `true` when the buffered fallback was used, so the
/// caller can warn that the cache-bypass guarantee is weaker for this path.
fn hash_direct(path: &Path, algo: HashAlgo, pc: &Arc<PauseCancel>, bytes_out: &ByteTally) -> io::Result<(FileHashes, bool)> {
    // macOS: F_NOCACHE (set by open_direct) keeps NEW data out of the unified
    // buffer cache, but pages already cached — e.g. written by Phase 1 — can
    // still satisfy the read. Invalidate them first so the hash comes from
    // the disk.
    #[cfg(target_os = "macos")]
    purge_cached_pages(path);
    let file = match open_direct(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
        // Direct open not supported here: buffered fallback (an unreadable or
        // missing file will fail again in the fallback and be reported).
        Err(_) => return hash_fallback(path, algo, pc, bytes_out),
    };
    match hash_buffered_file(file, algo, pc.clone(), bytes_out) {
        Ok(h) => Ok((h, false)),
        Err(e) if is_direct_io_unsupported(&e) => hash_fallback(path, algo, pc, bytes_out),
        Err(e) => Err(e),
    }
}

/// Buffered re-read used when direct I/O is unavailable. On Linux the page
/// cache of the file is dropped first, so the read goes to the device (or FUSE
/// driver) instead of returning the pages written in Phase 1.
fn hash_fallback(path: &Path, algo: HashAlgo, pc: &Arc<PauseCancel>, bytes_out: &ByteTally) -> io::Result<(FileHashes, bool)> {
    #[cfg(target_os = "linux")]
    fadvise_dontneed(path);
    hash_buffered(path, algo, pc, bytes_out).map(|h| (h, true))
}

/// True for the error a filesystem returns when it refuses an unbuffered read
/// (alignment / unsupported flag), as opposed to a real I/O failure.
fn is_direct_io_unsupported(e: &io::Error) -> bool {
    #[cfg(unix)]
    { e.raw_os_error() == Some(libc::EINVAL) }
    #[cfg(windows)]
    { e.raw_os_error() == Some(87) } // ERROR_INVALID_PARAMETER
    #[cfg(not(any(unix, windows)))]
    { let _ = e; false }
}

/// Drops the cached pages of a file on macOS: maps it and calls
/// msync(MS_INVALIDATE), which discards the cached copies of the mapped range
/// so later reads go to the storage device. Best effort (errors ignored).
#[cfg(target_os = "macos")]
fn purge_cached_pages(path: &Path) {
    use std::os::unix::io::AsRawFd;
    let Ok(f) = fs::File::open(path) else { return };
    let len = match f.metadata() { Ok(m) if m.len() > 0 => m.len() as usize, _ => return };
    // Map and invalidate in 1 GiB windows to keep the mapping size modest.
    const WIN: usize = 1 << 30;
    let mut off = 0usize;
    while off < len {
        let n = WIN.min(len - off);
        unsafe {
            let p = libc::mmap(std::ptr::null_mut(), n, libc::PROT_READ, libc::MAP_SHARED,
                               f.as_raw_fd(), off as libc::off_t);
            if p == libc::MAP_FAILED { return; }
            libc::msync(p, n, libc::MS_INVALIDATE);
            libc::munmap(p, n);
        }
        off += n;
    }
}

// ── Platform-specific file openers ───────────────────────────────────────────

/// Opens a file with cache-bypassing flags.
/// Returns a standard fs::File (which wraps the OS file handle).
#[cfg(target_os = "linux")]
fn open_direct(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    // O_DIRECT (0x4000 on x86_64 Linux): bypass the page cache.
    // The kernel transfers data directly between the block device and
    // our userspace buffer — no copy through the page cache RAM.
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)
}

#[cfg(target_os = "macos")]
fn open_direct(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::io::AsRawFd;
    // macOS: open normally, then disable the unified buffer cache (UBC)
    // via fcntl(F_NOCACHE). This must be done after opening.
    // F_NOCACHE = 48 on macOS — not exposed in std, use the raw constant.
    let file = fs::File::open(path)?;
    let ret = unsafe { libc::fcntl(file.as_raw_fd(), 48, 1) };
    if ret == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[cfg(target_os = "windows")]
fn open_direct(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_NO_BUFFERING (0x20000000): bypasses the Windows cache manager,
    // ensuring Phase 2 reads physical disk data — true end-to-end verification.
    // Requires buffer alignment and read sizes to be multiples of the sector size.
    // The reader thread handles the last partial chunk via sector-padded reads:
    // it pre-reads file size, pads the final request to the next 4096-byte
    // boundary, and discards the padding after ReadFile returns the actual count.
    const FILE_FLAG_NO_BUFFERING:   u32 = 0x20000000;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x08000000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
}

// Fallback for any other OS (BSDs, etc.) — standard buffered open
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn open_direct(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

// ── Note on buffer alignment ─────────────────────────────────────────────────
// The reader thread allocates per-chunk Vec<u8> via vec![0u8; HASH_CHUNK].
// On Linux, O_DIRECT requires 512-byte aligned buffers. The global allocator
// typically provides 8–16 byte alignment — marginal. If alignment errors occur
// the fallback to buffered I/O handles them. Future: use std::alloc with Layout.
// ── Core hash functions — pipelined read/hash ────────────────────────────────
//
// ## Why pipeline?
//
// The naive approach (read chunk → hash chunk → read next chunk) is sequential:
// the CPU sits idle while the disk reads, and the disk sits idle while the CPU
// hashes. This wastes half the available time.
//
// GTKHash solves this with an asynchronous state machine:
//   g_input_stream_read_async() → callback → g_thread_pool_push() → hash
// The next chunk is being read from disk while the previous chunk is being hashed.
//
// We implement the same principle using two OS threads and an mpsc channel:
//
//   Reader thread                    Hasher thread (caller)
//   ─────────────────────            ──────────────────────────
//   read chunk 1 from disk  ──────►  hash chunk 1
//   read chunk 2 from disk  ──────►  hash chunk 2
//   read chunk 3 from disk  ──────►  hash chunk 3
//   EOF → drop sender               finalize → return FileHashes
//
// The channel provides backpressure: if hashing is slower than reading,
// the reader blocks until the hasher consumes the previous chunk.
// If reading is slower than hashing (typical for NVMe), the hasher
// immediately processes each chunk as it arrives.
//
// ## Memory usage
//
// Two buffers of HASH_CHUNK bytes are in flight simultaneously:
//   - The reader thread fills buffer N+1
//   - The hasher thread processes buffer N
// Total extra RAM: 2 × HASH_CHUNK = 2 × 4 MiB = 8 MiB per file being hashed.
// Since multiple files are hashed in parallel (rayon), this multiplies by
// the number of concurrent hash operations. Acceptable for DIT workstations.
//
// ## Error handling
//
// If the reader thread encounters an I/O error, it sends Err(e) through the
// channel. The hasher thread receives it and propagates it as the function
// return value. The reader thread terminates cleanly (drop closes the sender,
// which causes the hasher's recv() to return Err, exiting its loop).

/// Page-aligned (4096 bytes), zero-initialised heap buffer. Direct I/O
/// (O_DIRECT, FILE_FLAG_NO_BUFFERING) needs sector-aligned memory; zeroing
/// it means no slice ever points at uninitialised bytes.
struct AlignedBuf {
    ptr:    *mut u8,
    layout: std::alloc::Layout,
}
// SAFETY: the buffer is plain owned memory; it is used by one thread at a
// time (moved through the channels, never shared).
unsafe impl Send for AlignedBuf {}
impl AlignedBuf {
    fn new(len: usize) -> io::Result<Self> {
        let layout = std::alloc::Layout::from_size_align(len, 4096)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        // SAFETY: layout has a non-zero size (HASH_CHUNK).
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err(io::Error::new(io::ErrorKind::OutOfMemory, "aligned buffer allocation failed"));
        }
        Ok(Self { ptr, layout })
    }
    fn as_slice(&self) -> &[u8] {
        // SAFETY: ptr is valid for layout.size() initialised bytes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.layout.size()) }
    }
    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: as above, and &mut self guarantees exclusive access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}
impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this exact layout.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) }
    }
}

/// Message of the read → hash pipeline. `Eof` is explicit so a reader that
/// dies mid-file can never be mistaken for a complete read.
enum Chunk {
    Data(AlignedBuf, usize),
    Eof,
}

/// Hashes a file using a read/hash pipeline with native platform MD5.
///
/// ## Architecture — pipelined read/hash
///
/// A reader thread reads chunks via direct I/O (O_DIRECT/F_NOCACHE/NO_BUFFERING)
/// and sends them through an mpsc channel. The calling thread hashes each chunk
/// as it arrives — I/O and CPU overlap, matching GTKHash's async architecture.
///
/// ## MD5 implementation — native platform APIs
///
/// Instead of the pure-Rust `md-5` crate (~1 GB/s), we use the system crypto
/// library which uses hand-optimised assembly (SHA-NI, AVX2, NEON):
///
/// - Linux   : OpenSSL EVP (libcrypto) — 3–5 GB/s on modern x86_64
/// - macOS   : CommonCrypto CC_MD5     — 3–4 GB/s, Apple native
/// - Windows : CNG BCryptHashData      — 2–4 GB/s, Windows native
/// - Other   : md-5 RustCrypto fallback
///
/// ## XXH3
/// No native platform API supports XXH3 — we keep `xxhash-rust` which is
/// already heavily SIMD-optimised and reaches ~10 GB/s on modern CPUs.
fn hash_buffered_file(
    file:      fs::File,
    algo:      HashAlgo,
    pc:        Arc<PauseCancel>,
    bytes_out: &ByteTally,
) -> io::Result<FileHashes> {
    use twox_hash::xxhash3_128::Hasher as Xxh128Hasher;
    use twox_hash::xxhash3_64::Hasher  as Xxh3Hasher;
    use twox_hash::xxhash64::Hasher    as Xxh64Hasher;
    use std::sync::mpsc;

    // Pipeline: the reader thread fills page-aligned buffers and sends them;
    // the hasher hashes each one and hands it back for reuse. Three buffers
    // allocated once per file: one being read, one queued, one being hashed.
    // No per-chunk allocation and no copy of the data.
    let (tx, rx) = mpsc::sync_channel::<io::Result<Chunk>>(2);
    let (free_tx, free_rx) = mpsc::channel::<AlignedBuf>();
    for _ in 0..3 { let _ = free_tx.send(AlignedBuf::new(HASH_CHUNK)?); }

    std::thread::spawn(move || {
        let mut file = file;
        // FILE_FLAG_NO_BUFFERING requires every ReadFile call to request a
        // multiple of the sector size. Intermediate chunks already are
        // (HASH_CHUNK = 4 MiB); the last one is padded up to the next 4096-byte
        // boundary and ReadFile returns the actual byte count.
        #[cfg(target_os = "windows")]
        let win_file_size: u64 = match file.metadata() {
            Ok(m) => m.len(),
            Err(e) => { tx.send(Err(e)).ok(); return; }
        };
        #[cfg(target_os = "windows")]
        let mut win_bytes_read: u64 = 0;
        loop {
            // A closed free list means the hasher stopped (error): just exit.
            let Ok(mut buf) = free_rx.recv() else { break };

            #[cfg(target_os = "windows")]
            let req = {
                let wanted = win_file_size.saturating_sub(win_bytes_read).min(HASH_CHUNK as u64) as usize;
                if wanted == 0 { tx.send(Ok(Chunk::Eof)).ok(); break; }
                (wanted + 4095) & !4095
            };
            #[cfg(not(target_os = "windows"))]
            let req = HASH_CHUNK;

            // Retry reads interrupted by a signal (EINTR): not an error.
            let read_result = loop {
                match io::Read::read(&mut file, &mut buf.as_mut_slice()[..req]) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    r => break r,
                }
            };
            match read_result {
                Ok(0) => { tx.send(Ok(Chunk::Eof)).ok(); break; }
                Ok(n) => {
                    #[cfg(target_os = "windows")]
                    { win_bytes_read += n as u64; }
                    if tx.send(Ok(Chunk::Data(buf, n))).is_err() { break; }
                    if pc.wait_if_paused().is_err() {
                        tx.send(Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))).ok();
                        break;
                    }
                }
                Err(e) => { tx.send(Err(e)).ok(); break; }
            }
        }
    });

    // ── Hasher loop — dispatch by algorithm ──────────────────────────────────

    let mut md5_h:    Option<NativeMd5>    = None;
    let mut sha1_h:   Option<sha1::Sha1>   = None;
    let mut xxh64_h:  Option<Xxh64Hasher>  = None;
    let mut xxh3_h:   Option<Xxh3Hasher>   = None;
    let mut xxh128_h: Option<Xxh128Hasher> = None;
    let mut sha512_h: Option<sha2::Sha512> = None;

    match algo {
        HashAlgo::Md5     => { md5_h    = Some(NativeMd5::new()?); }
        HashAlgo::Sha1    => { sha1_h   = Some(<sha1::Sha1 as sha1::Digest>::new()); }
        HashAlgo::Xxh64   => { xxh64_h  = Some(Xxh64Hasher::with_seed(0)); }
        HashAlgo::Xxh3_64 => { xxh3_h   = Some(Xxh3Hasher::with_seed(0)); }
        HashAlgo::Xxh128  => { xxh128_h = Some(Xxh128Hasher::with_seed(0)); }
        HashAlgo::C4      => { sha512_h = Some(<sha2::Sha512 as sha2::Digest>::new()); }
        _                 => {}
    }

    loop {
        match rx.recv() {
            Ok(Ok(Chunk::Data(buf, n))) => {
                let chunk = &buf.as_slice()[..n];
                if let Some(ref mut h) = md5_h    { h.update(chunk)?; }
                if let Some(ref mut h) = sha1_h   { sha1::Digest::update(h, chunk); }
                if let Some(ref mut h) = xxh64_h  { std::hash::Hasher::write(h, chunk); }
                if let Some(ref mut h) = xxh3_h   { std::hash::Hasher::write(h, chunk); }
                if let Some(ref mut h) = xxh128_h { h.write(chunk); }
                if let Some(ref mut h) = sha512_h { sha2::Digest::update(h, chunk); }
                bytes_out.add(n as u64);
                let _ = free_tx.send(buf); // back to the reader
            }
            Ok(Ok(Chunk::Eof)) => break,
            Ok(Err(e)) => return Err(e),
            // The reader ended without an explicit end-of-file (it panicked):
            // the digest would cover only part of the file — fail.
            Err(_) => return Err(io::Error::new(io::ErrorKind::Other,
                "read pipeline stopped before the end of the file")),
        }
    }

    let hash = match algo {
        HashAlgo::Md5     => md5_h.map(|h| h.finish()).transpose()?,
        HashAlgo::Sha1    => sha1_h.map(|h| format!("{:x}", sha1::Digest::finalize(h))),
        HashAlgo::Xxh64   => xxh64_h.map(|h| format!("{:016x}", std::hash::Hasher::finish(&h))),
        HashAlgo::Xxh3_64 => xxh3_h.map(|h| format!("{:016x}", std::hash::Hasher::finish(&h))),
        HashAlgo::Xxh128  => xxh128_h.map(|h| format!("{:032x}", h.finish_128())),
        HashAlgo::C4      => sha512_h.map(|h| {
            use sha2::Digest;
            let digest = h.finalize();
            let b58 = bs58::encode(&digest[..]).into_string();
            let pad = 88usize.saturating_sub(b58.len());
            format!("c4{}{}", "1".repeat(pad), b58)
        }),
        _ => None,
    };

    Ok(FileHashes { hash })
}

/// Hashes a file using standard buffered I/O (fallback when direct I/O fails).
fn hash_buffered(path: &Path, algo: HashAlgo, pc: &Arc<PauseCancel>, bytes_out: &ByteTally) -> io::Result<FileHashes> {
    let file = fs::File::open(path)?;
    hash_buffered_file(file, algo, pc.clone(), bytes_out)
}

// ── Native MD5 implementations ────────────────────────────────────────────────
//
// Each platform has its own struct that wraps the native crypto context.
// All implement the same three methods: new(), update(&[u8]), finish() -> String.
// This uniform interface allows hash_buffered_file() to be platform-agnostic.

/// Linux — OpenSSL EVP API
///
/// OpenSSL's EVP (Envelope) API is the high-level interface to libcrypto.
/// It automatically selects the fastest available implementation at runtime:
///   - SHA-NI instructions (Intel/AMD since 2013)  → ~5 GB/s
///   - AVX2 vectorised implementation               → ~3 GB/s
///   - SSE2 fallback                                → ~1.5 GB/s
///
/// `libcrypto.so` is always present on Linux (it's a dependency of OpenSSH,
/// curl, git, and virtually every networked application). No installation needed.
/// `libssl-dev` (the headers) is required only at compile time, not at runtime.
///
/// EVP_MD_CTX_new() allocates the context on the heap (opaque C struct).
/// EVP_DigestInit_ex() initialises it with the MD5 algorithm.
/// EVP_DigestUpdate() feeds data chunks.
/// EVP_DigestFinal_ex() produces the 16-byte digest.
/// EVP_MD_CTX_free() releases the heap allocation.
#[cfg(target_os = "linux")]
struct NativeMd5 {
    ctx: openssl::hash::Hasher,
}

#[cfg(target_os = "linux")]
impl NativeMd5 {
    fn new() -> io::Result<Self> {
        openssl::hash::Hasher::new(openssl::hash::MessageDigest::md5())
            .map(|ctx| NativeMd5 { ctx })
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))
    }
    fn update(&mut self, data: &[u8]) -> io::Result<()> {
        self.ctx.update(data)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))
    }
    fn finish(mut self) -> io::Result<String> {
        self.ctx.finish()
            .map(|d| d.iter().map(|b| format!("{:02x}", b)).collect())
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))
    }
}

/// macOS — CommonCrypto CC_MD5
///
/// CommonCrypto is Apple's native cryptographic library, available on all
/// macOS versions. It is part of the Security framework and does not require
/// any installation or Cargo dependency — we call it directly via FFI.
///
/// CC_MD5_Init / CC_MD5_Update / CC_MD5_Final are the standard C functions.
/// They are declared in <CommonCrypto/CommonDigest.h> which we replicate here
/// via `extern "C"` declarations. The linker finds them in libSystem.dylib
/// (always linked on macOS) via the `-lSystem` flag from the Rust toolchain.
///
/// CC_MD5_CTX_SIZE: the size of the CC_MD5_CTX struct (92 bytes on all macOS).
/// We allocate it as a Vec<u8> to avoid a fixed-size array on the stack.
/// `unsafe` is required because we call C functions that take raw pointers.
#[cfg(target_os = "macos")]
struct NativeMd5 {
    /// Opaque CC_MD5_CTX context, allocated as bytes.
    ctx: Vec<u8>,
}

#[cfg(target_os = "macos")]
impl NativeMd5 {
    // Size of CC_MD5_CTX in bytes (defined in CommonCrypto/CommonDigest.h).
    // This is stable across all macOS versions and architectures.
    const CTX_SIZE: usize = 92;
    const DIGEST_LEN: usize = 16; // MD5 produces 128 bits = 16 bytes

    fn new() -> io::Result<Self> {
        extern "C" {
            // int CC_MD5_Init(CC_MD5_CTX *c);
            fn CC_MD5_Init(c: *mut u8) -> i32;
        }
        let mut ctx = vec![0u8; Self::CTX_SIZE];
        let ret = unsafe { CC_MD5_Init(ctx.as_mut_ptr()) };
        if ret != 1 {
            return Err(io::Error::new(io::ErrorKind::Other, "CC_MD5_Init failed"));
        }
        Ok(NativeMd5 { ctx })
    }

    fn update(&mut self, data: &[u8]) -> io::Result<()> {
        extern "C" {
            // int CC_MD5_Update(CC_MD5_CTX *c, const void *data, CC_LONG len);
            fn CC_MD5_Update(c: *mut u8, data: *const u8, len: u32) -> i32;
        }
        let ret = unsafe {
            CC_MD5_Update(self.ctx.as_mut_ptr(), data.as_ptr(), data.len() as u32)
        };
        if ret != 1 {
            Err(io::Error::new(io::ErrorKind::Other, "CC_MD5_Update failed"))
        } else {
            Ok(())
        }
    }

    fn finish(mut self) -> io::Result<String> {
        extern "C" {
            // unsigned char *CC_MD5_Final(unsigned char *md, CC_MD5_CTX *c);
            fn CC_MD5_Final(md: *mut u8, c: *mut u8) -> *mut u8;
        }
        let mut digest = vec![0u8; Self::DIGEST_LEN];
        unsafe { CC_MD5_Final(digest.as_mut_ptr(), self.ctx.as_mut_ptr()) };
        Ok(digest.iter().map(|b| format!("{:02x}", b)).collect())
    }
}

/// Windows — CNG (Cryptography Next Generation) BCrypt API
///
/// CNG is the modern Windows cryptographic API, available since Windows Vista.
/// It is always present — no installation required. We use `windows-sys` which
/// provides safe Rust bindings to the Win32 API without requiring OpenSSL.
///
/// BCryptOpenAlgorithmProvider → opens a handle to the MD5 algorithm provider
/// BCryptCreateHash           → creates a hash object
/// BCryptHashData             → feeds data to the hash
/// BCryptFinishHash           → produces the final digest
/// BCryptDestroyHash          → releases the hash object
/// BCryptCloseAlgorithmProvider → releases the algorithm handle
///
/// All these functions are in bcrypt.dll which is always loaded on Windows.
/// `windows-sys` generates the correct calling convention and type bindings.
#[cfg(target_os = "windows")]
struct NativeMd5 {
    alg:  windows_sys::Win32::Security::Cryptography::BCRYPT_ALG_HANDLE,
    hash: windows_sys::Win32::Security::Cryptography::BCRYPT_HASH_HANDLE,
}

#[cfg(target_os = "windows")]
impl NativeMd5 {
    fn new() -> io::Result<Self> {
        use windows_sys::Win32::Security::Cryptography::*;
        let mut alg  = 0usize as BCRYPT_ALG_HANDLE;
        let mut hash = 0usize as BCRYPT_HASH_HANDLE;
        unsafe {
            // BCRYPT_MD5_ALGORITHM = "MD5" (wide string)
            let status = BCryptOpenAlgorithmProvider(
                &mut alg,
                windows_sys::w!("MD5"),
                std::ptr::null(),
                0,
            );
            if status != 0 {
                return Err(io::Error::new(io::ErrorKind::Other,
                    format!("BCryptOpenAlgorithmProvider failed: {}", status)));
            }
            let status = BCryptCreateHash(alg, &mut hash,
                std::ptr::null_mut(), 0,
                std::ptr::null_mut(), 0, 0);
            if status != 0 {
                BCryptCloseAlgorithmProvider(alg, 0);
                return Err(io::Error::new(io::ErrorKind::Other,
                    format!("BCryptCreateHash failed: {}", status)));
            }
        }
        Ok(NativeMd5 { alg, hash })
    }

    fn update(&mut self, data: &[u8]) -> io::Result<()> {
        use windows_sys::Win32::Security::Cryptography::BCryptHashData;
        let status = unsafe {
            BCryptHashData(self.hash, data.as_ptr() as *mut u8, data.len() as u32, 0)
        };
        if status != 0 {
            Err(io::Error::new(io::ErrorKind::Other,
                format!("BCryptHashData failed: {}", status)))
        } else {
            Ok(())
        }
    }

    fn finish(self) -> io::Result<String> {
        use windows_sys::Win32::Security::Cryptography::*;
        let mut digest = vec![0u8; 16]; // MD5 = 128 bits = 16 bytes
        let status = unsafe {
            BCryptFinishHash(self.hash, digest.as_mut_ptr(), digest.len() as u32, 0)
        };
        unsafe {
            BCryptDestroyHash(self.hash);
            BCryptCloseAlgorithmProvider(self.alg, 0);
        }
        if status != 0 {
            return Err(io::Error::new(io::ErrorKind::Other,
                format!("BCryptFinishHash failed: {}", status)));
        }
        Ok(digest.iter().map(|b| format!("{:02x}", b)).collect())
    }
}

#[cfg(target_os = "windows")]
impl Drop for NativeMd5 {
    fn drop(&mut self) {
        // Safety: handles are valid if new() succeeded.
        // Drop is called even if finish() panics, so we clean up here too.
        use windows_sys::Win32::Security::Cryptography::*;
        unsafe {
            if self.hash != 0 as _ { BCryptDestroyHash(self.hash); }
            if self.alg  != 0 as _ { BCryptCloseAlgorithmProvider(self.alg, 0); }
        }
    }
}

/// Other platforms (BSDs, etc.) — RustCrypto md-5 fallback
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
struct NativeMd5 {
    ctx: md5::Md5,
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
impl NativeMd5 {
    fn new() -> io::Result<Self> {
        use md5::Digest;
        Ok(NativeMd5 { ctx: md5::Md5::new() })
    }
    fn update(&mut self, data: &[u8]) -> io::Result<()> {
        use md5::Digest;
        self.ctx.update(data);
        Ok(())
    }
    fn finish(self) -> io::Result<String> {
        use md5::Digest;
        Ok(format!("{:x}", self.ctx.finalize()))
    }
}

// ── Report generation ─────────────────────────────────────────────────────────

/// Generates all requested output files (.md5, .xxh3, .csv, .pdf) for each destination.
///
/// Extracted as a separate function to avoid duplicating the report-writing
/// logic between the "copy-only" path and the "copy + verify" path in `run()`.
///
/// ## Parameters
/// - `has_verify` : if `true`, entries carry a verification status (OK/ERROR).
///                  If `false` (copy-only mode), the Status column is omitted.
///
/// ## `#[allow(clippy::too_many_arguments)]`
/// Clippy (Rust's linter) warns when a function has more than 7 parameters.
/// We suppress this warning here because the parameters are all distinct and
/// necessary — grouping them into a struct would add complexity without clarity.
/// Alternative: pass a `ReportConfig` struct. Trade-off: more code, no real benefit.
#[allow(clippy::too_many_arguments)]
/// Hash a small file (e.g. an MHL file) for the `<references>` chain entry.
/// Delegates to `hash_file_path` — defined below, after `generate_reports`.
/// Hash a file at `path` in streaming 4 MiB chunks using buffered I/O.
/// On Linux, evicts the page cache before reading so the hash covers disk data.
/// Used by `verify_engine` and `mhl_report` (source MHL reference hash).
pub(crate) fn hash_file_path(path: &Path, algo: HashAlgo) -> io::Result<String> {
    use twox_hash::xxhash3_128::Hasher as Xxh128Hasher;
    use twox_hash::xxhash3_64::Hasher  as Xxh3Hasher;
    use twox_hash::xxhash64::Hasher    as Xxh64Hasher;
    use std::io::Read;

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        if let Ok(f) = fs::File::open(path) {
            unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED); }
        }
    }

    let mut file = fs::File::open(path)?;
    let mut buf  = vec![0u8; HASH_CHUNK];

    enum State {
        Md5(NativeMd5),
        Sha1(sha1::Sha1),
        Xxh64(Xxh64Hasher),
        Xxh3_64(Xxh3Hasher),
        Xxh128(Xxh128Hasher),
        Sha512(sha2::Sha512),
    }

    let mut state = match algo {
        HashAlgo::Md5     => State::Md5(NativeMd5::new()?),
        HashAlgo::Sha1    => State::Sha1(<sha1::Sha1 as sha1::Digest>::new()),
        HashAlgo::Xxh64   => State::Xxh64(Xxh64Hasher::with_seed(0)),
        HashAlgo::Xxh3_64 => State::Xxh3_64(Xxh3Hasher::with_seed(0)),
        HashAlgo::Xxh128  => State::Xxh128(Xxh128Hasher::with_seed(0)),
        HashAlgo::C4      => State::Sha512(<sha2::Sha512 as sha2::Digest>::new()),
        _ => return Ok(String::new()),
    };

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        let chunk = &buf[..n];
        match &mut state {
            State::Md5(h)     => h.update(chunk)?,
            State::Sha1(h)    => sha1::Digest::update(h, chunk),
            State::Xxh64(h)   => { use std::hash::Hasher; h.write(chunk); }
            State::Xxh3_64(h) => { use std::hash::Hasher; h.write(chunk); }
            State::Xxh128(h)  => h.write(chunk),
            State::Sha512(h)  => sha2::Digest::update(h, chunk),
        }
    }

    Ok(match state {
        State::Md5(h)     => h.finish()?,
        State::Sha1(h)    => format!("{:x}", sha1::Digest::finalize(h)),
        State::Xxh64(h)   => { use std::hash::Hasher; format!("{:016x}", h.finish()) }
        State::Xxh3_64(h) => { use std::hash::Hasher; format!("{:016x}", h.finish()) }
        State::Xxh128(h)  => format!("{:032x}", h.finish_128()),
        State::Sha512(h)  => {
            let digest = sha2::Digest::finalize(h);
            let b58 = bs58::encode(&digest[..]).into_string();
            let pad = 88usize.saturating_sub(b58.len());
            format!("c4{}{}", "1".repeat(pad), b58)
        }
    })
}

fn generate_reports(
    tx:           &Sender<Msg>,
    destinations: &[PathBuf],
    src_name:     &str,
    copy_as_subfolder: bool,
    src:          &Path,
    total_bytes:  u64,
    meta_entries: &[(String, metadata::FileMeta)],
    hashes:       &[(FileHashes, Vec<bool>)],
    hash_algo:    HashAlgo,
    gen_csv:      bool,
    gen_pdf:      bool,
    gen_html:     bool,
    gen_mhl:      bool,
    has_verify:   bool,
    comment:      &str,
    mhl_comment:  &str,
    location:     &str,
    checksum_name_override: &str,
    report_name_override:   &str,
    report_subfolder:       &str,
    settings:     &Settings,
) -> Vec<PathBuf> {
    let _ = tx.send(Msg::Progress(0.98, "Generating reports…".into(), None));
    // Checksum file and reports written, per destination (email attachments).
    let mut written: Vec<(usize, PathBuf)> = Vec::new();
    let col_label = hash_algo.col_label();

    // Timestamp shared across all report files generated in this operation (UTC).
    let now_utc   = chrono::Utc::now();
    let timestamp = format!("{}_{}", now_utc.format("%Y-%m-%d"), now_utc.format("%H%M%SZ"));

    // Reports already written in this job: (kind, title, per-file statuses, path).
    let mut generated: Vec<(&str, String, Vec<bool>, PathBuf)> = Vec::new();

    for (dst_idx, dst) in destinations.iter().enumerate() {
        // This destination's view: source hash + whether the file is complete
        // (and, when verified, matching) HERE. A file that failed on this
        // destination is never recorded with a hash in its checksum file or MHL.
        let hashes: Vec<(FileHashes, bool)> = hashes.iter()
            .map(|(h, ok)| (h.clone(), ok[dst_idx]))
            .collect();
        let hashes = &hashes[..];
        // Report status column: verified → Some(ok); not verified → None,
        // except a failure on this destination, which is always shown.
        let status = |ok: bool| if has_verify || !ok { Some(ok) } else { None };
        let n_failed_here = hashes.iter().filter(|(_, ok)| !ok).count();
        if n_failed_here > 0 {
            log(tx, &format!("△  {}: {} file(s) failed here — listed as FAILED, without checksum\n",
                dst.display(), n_failed_here));
        }

        // report_name = structural name driving path_prefix inside checksums.
        //   copy_as_subfolder=true  → src_name  (the subfolder created inside dst)
        //   copy_as_subfolder=false → dst folder name (files sit directly in dst)
        let report_name: String = if copy_as_subfolder {
            src_name.to_string()
        } else {
            dst.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| src_name.to_string())
        };

        // Checksum files (.md5, .xxh3, MHL) always land directly in dst.
        // Report files (CSV, PDF, HTML) go into an optional subfolder.
        // The report subfolder must stay inside the destination.
        let subfolder_ok = Path::new(report_subfolder).components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !report_subfolder.is_empty() && !subfolder_ok {
            log(tx, &format!("△  report subfolder {:?} ignored (must be a plain relative folder)\n",
                report_subfolder));
        }
        let report_dir_buf: PathBuf = if report_subfolder.is_empty() || !subfolder_ok {
            dst.to_path_buf()
        } else {
            let sub = dst.join(report_subfolder);
            if let Err(e) = fs::create_dir_all(&sub) {
                log(tx, &format!("△  could not create report subfolder {}: {}\n", sub.display(), e));
            }
            sub
        };
        let checksum_dir: &Path = dst;
        let report_dir:   &Path = &report_dir_buf;

        // Path prefix recorded inside checksum / MHL entries, relative to dst:
        //   copy_as_subfolder=true  → "src_name/"   files are at dst/src_name/rel
        //   copy_as_subfolder=false → ""            files are at dst/rel
        let path_prefix: String = if copy_as_subfolder {
            format!("{}/", report_name)
        } else {
            String::new()
        };

        // Filename labels — may be overridden by the user via settings.
        // path_prefix (structural) is always derived from report_name, never overridden.
        // When an override is active the timestamp is omitted from the filename.
        let checksum_label: &str = if checksum_name_override.is_empty() { &report_name } else { checksum_name_override };
        let report_label:   &str = if report_name_override.is_empty()   { &report_name } else { report_name_override   };
        let cs_ts:          &str = if checksum_name_override.is_empty() { &timestamp   } else { "" };
        let rpt_ts:         &str = if report_name_override.is_empty()   { &timestamp   } else { "" };

        // Checksum sidecar file (.md5 / .sha1 / .xxh64 / .xxh3 / .xxh128 / .c4)
        if let Some(ext) = hash_algo.checksum_ext() {
            let p = if cs_ts.is_empty() {
                checksum_dir.join(format!("{}.{}", checksum_label, ext))
            } else {
                checksum_dir.join(format!("{}_{}.{}", checksum_label, cs_ts, ext))
            };
            match write_checksum(&p, meta_entries, hashes, &path_prefix, hash_algo) {
                Ok(_)  => { log(tx, &format!("◈  {} : {}\n", col_label, p.display())); written.push((dst_idx, p.clone())); }
                Err(e) => log(tx, &format!("✖  {} sidecar error: {}\n", col_label, e)),
            }
        }
        // Checksum and MHL first: they are the integrity records. A slow or
        // failing PDF/HTML report must never prevent them from being written.
        if gen_mhl {
            if let Some(mhl_elem) = hash_algo.mhl_element() {
                // ASC MHL root: the copied card folder (history travels with the
                // card), or the destination itself when copying without subfolder.
                let mhl_root: PathBuf = if copy_as_subfolder { dst.join(src_name) } else { dst.to_path_buf() };
                // Earlier generations (e.g. the card's own history, copied in
                // Phase 1) decide each file's action: original / verified / failed.
                let recorded = mhl_report::recorded_hashes(&mhl_root);
                let mhl_entries: Vec<mhl_report::MhlEntry> =
                    meta_entries.iter().zip(hashes.iter())
                        .filter(|((rel, _), (fh, ok))| *ok && fh.hash.is_some()
                                && !mhl_report::is_history_path(rel))
                        .map(|((rel, _), (fh, _))| {
                            let hash = fh.hash.clone().unwrap_or_default();
                            let action = mhl_report::action_for(&recorded, rel, mhl_elem, &hash);
                            mhl_report::MhlEntry { rel: rel.clone(), hash, action }
                        })
                        .collect();
                let n_failed = mhl_entries.iter().filter(|e| e.action == "failed").count();
                if n_failed > 0 {
                    log(tx, &format!(
                        "⚠  {} file(s) differ from the hash recorded in the existing MHL history ({})\n",
                        n_failed, mhl_root.display()));
                }
                match mhl_report::write_generation(&mhl_root, mhl_elem, "transfer", &mhl_entries,
                                                   mhl_comment, location, settings, now_utc) {
                    Ok(p)  => log(tx, &format!("◈  MHL : {}\n", p.display())),
                    Err(e) => log(tx, &format!("✖  MHL error ({}): {}\n", mhl_root.display(), e)),
                }
            }
        }

        if gen_csv {
            let csv_entries: Vec<(metadata::FileMeta, String, Option<bool>)> =
                meta_entries.iter().zip(hashes.iter())
                    .map(|((_, meta), (fh, ok))| {
                        (meta.clone(), fh.hash.clone().unwrap_or_default(), status(*ok))
                    })
                    .collect();
            match metadata::write_csv(report_dir, report_label, rpt_ts, src, total_bytes, destinations,
                                      &csv_entries, settings, col_label, comment, location) {
                Ok(_)  => {
                    let p = report_dir.join(if rpt_ts.is_empty() { format!("{}.csv", report_label) } else { format!("{}_{}.csv", report_label, rpt_ts) });
                    log(tx, &format!("◈  CSV : {}\n", p.display()));
                    written.push((dst_idx, p));
                }
                Err(e) => log(tx, &format!("✖  CSV error: {}\n", e)),
            }
        }
        // PDF / HTML: the heavy part (thumbnails, waveforms) does not depend on
        // the destination. A report already generated for an earlier
        // destination with the same title and the same per-file statuses has
        // identical content: it is copied instead of being generated again.
        let status_key: Vec<bool> = hashes.iter().map(|(_, ok)| *ok).collect();
        let report_path = |ext: &str| report_dir.join(if rpt_ts.is_empty() {
            format!("{}.{}", report_label, ext)
        } else {
            format!("{}_{}.{}", report_label, rpt_ts, ext)
        });
        for (kind, enabled) in [("pdf", gen_pdf), ("html", gen_html)] {
            if !enabled { continue; }
            let target = report_path(kind);
            let label = if kind == "pdf" { "PDF " } else { "HTML" };
            if let Some((_, _, _, prev)) = generated.iter()
                .find(|(k, l, st, _)| *k == kind && l == report_label && *st == status_key)
            {
                match fs::copy(prev, &target) {
                    Ok(_) => {
                        log(tx, &format!("◈  {}: {} (same report as {})\n", label, target.display(), prev.display()));
                        written.push((dst_idx, target));
                        continue;
                    }
                    Err(e) => log(tx, &format!("△  could not copy {} ({}), generating it again\n", prev.display(), e)),
                }
            }
            let entries: Vec<(metadata::FileMeta, String, String, Option<bool>)> =
                meta_entries.iter().zip(hashes.iter())
                    .map(|((rel, meta), (fh, ok))| {
                        (meta.clone(), fh.hash.clone().unwrap_or_default(), rel.clone(), status(*ok))
                    })
                    .collect();
            log(tx, &format!("◎  Generating {} report…\n", label.trim()));
            let res = if kind == "pdf" {
                pdf_report::write_pdf(report_dir, report_label, rpt_ts, src, total_bytes, destinations,
                                      &entries, settings, col_label, comment, location)
            } else {
                html_report::write_html(report_dir, report_label, rpt_ts, src, total_bytes, destinations,
                                        &entries, settings, col_label, comment, location)
            };
            match res {
                Ok(_)  => {
                    log(tx, &format!("◈  {}: {}\n", label, target.display()));
                    written.push((dst_idx, target.clone()));
                    generated.push((kind, report_label.to_string(), status_key.clone(), target));
                }
                Err(e) => log(tx, &format!("✖  {} error: {}\n", label.trim(), e)),
            }
        }
    }
    // The files of the first destination that has any (they are the same
    // reports on every destination).
    let first = written.iter().map(|(i, _)| *i).min();
    written.into_iter().filter(|(i, _)| Some(*i) == first).map(|(_, p)| p).collect()
}

// ── Conflict rename helper ────────────────────────────────────────────────────

/// Returns the first non-existing path of the form `stem_conflict_01.ext`, `_02`, …
/// Used by the "skip and keep" mode to preserve the existing destination file before
/// overwriting it with the source copy.
fn find_conflict_rename(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or(Path::new("."));
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext   = path.extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 1u32..=99 {
        let candidate = parent.join(format!("{}_conflict_{:02}{}", stem, n, ext));
        if !candidate.exists() { return candidate; }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    parent.join(format!("{}_conflict_{}{}", stem, ts, ext))
}

// ── Checksum file writer ──────────────────────────────────────────────────────

fn write_checksum(
    path:    &Path,
    entries: &[(String, metadata::FileMeta)],
    hashes:  &[(FileHashes, bool)],
    prefix:  &str,
    algo:    HashAlgo,
) -> io::Result<()> {
    use std::io::Write;
    // xxhsum (0.8) marks XXH3-64 digests with "XXH3_" — without it, a 16-digit
    // digest is read as XXH64 and `xxhsum -c` fails every line. The Verifier
    // accepts both forms, so older .xxh3 files keep verifying.
    let tag = if algo == HashAlgo::Xxh3_64 { "XXH3_" } else { "" };
    let mut f = fs::File::create(path)?;
    for ((rel, _), (fh, ok)) in entries.iter().zip(hashes.iter()) {
        // The card's own ascmhl/ history is not media; its chain file changes
        // when the new generation is written, so a hash of it would go stale.
        if mhl_report::is_history_path(rel) { continue; }
        if !ok {
            // Copy or verification failed on this destination: recording the
            // source hash here would vouch for a file that is missing or wrong.
            writeln!(f, "# FAILED (copy or verification failed on this destination): {}{}", prefix, rel)?;
            continue;
        }
        match &fh.hash {
            Some(hash) => writeln!(f, "{}{}  {}{}", tag, hash, prefix, rel)?,
            // No digest could be computed (read error during verification).
            // Emit a commented marker rather than omitting the file entirely, so
            // the sidecar is not silently incomplete. Lines starting with '#' are
            // ignored by the re-verifier (see verify_engine::parse_checksum_file)
            // and by standard checksum tools, so this never breaks a later check.
            None => writeln!(f, "# FAILED (no checksum computed): {}{}", prefix, rel)?,
        }
    }
    // Phase 3 files are written after the Phase 1 syncfs: flush explicitly.
    f.sync_all()
}

// ── Filesystem helpers ────────────────────────────────────────────────────────

/// Returns `true` for OS-managed system entries that appear on drive roots
/// regardless of user content: Windows system folders (`System Volume Information`,
/// `$RECYCLE.BIN`, …) and macOS volume metadata (`.Spotlight-V100`, …).
///
/// Used to ignore these entries when deciding whether a destination is "occupied"
/// and whether to prompt the user — Windows creates them automatically the moment
/// a writable volume is mounted, even on a freshly formatted drive.
fn is_os_system_entry(name: &str) -> bool {
    const SYSTEM_NAMES: &[&str] = &[
        "System Volume Information",
        "$RECYCLE.BIN",
        "$Recycle.Bin",
        "RECYCLER",
        ".Spotlight-V100",
        ".fseventsd",
        ".Trashes",
        ".TemporaryItems",
    ];
    SYSTEM_NAMES.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// Recursively collects all **files** (not directories) under `dir`.
///
/// Returns a flat `Vec<PathBuf>` containing the absolute path of every file
/// found in `dir` and all its subdirectories, in filesystem traversal order.
///
/// Directories are traversed but not included in the result — only files.
/// Hidden files and dotfiles are included (no filtering by name).
///
/// ## Why split into two functions?
/// `collect_files` is the public entry point that initialises the accumulator.
/// `collect_recursive` is the private recursive helper that does the actual work.
/// This avoids exposing `out: &mut Vec<PathBuf>` in the public API.
fn collect_files(dir: &Path, skipped: &mut Vec<String>) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    collect_recursive(dir, dir, &mut out, skipped)?;
    Ok(out)
}

/// What the scan does with one directory entry.
enum ScanKind { File, Dir, Skip(&'static str) }

/// Classifies an entry of the source tree. OS system folders (`.Trashes`,
/// `System Volume Information`…) are skipped only at the source root, where
/// the OS creates them: deeper down, a folder with such a name is user data.
/// Symlinks are skipped (cycles, data outside the source tree) and so are
/// FIFOs, sockets and devices (reading a FIFO would block the copy forever).
fn scan_kind(root: &Path, dir: &Path, entry: &fs::DirEntry) -> ScanKind {
    if dir == root && is_os_system_entry(&entry.file_name().to_string_lossy()) {
        return ScanKind::Skip("system folder");
    }
    match entry.file_type() {
        Ok(ft) if ft.is_symlink() => ScanKind::Skip("symbolic link"),
        Ok(ft) if ft.is_dir()     => ScanKind::Dir,
        Ok(ft) if ft.is_file()    => ScanKind::File,
        Ok(_)                     => ScanKind::Skip("special file (FIFO, socket or device)"),
        Err(_)                    => ScanKind::Skip("unreadable entry"),
    }
}

/// Recursive implementation of `collect_files`. Every entry that is not
/// copied is reported in `skipped` ("path — reason"), so the log says what
/// was left out instead of calling the copy complete.
fn collect_recursive(root: &Path, dir: &Path, out: &mut Vec<PathBuf>, skipped: &mut Vec<String>)
    -> io::Result<()>
{
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        match scan_kind(root, dir, &entry) {
            ScanKind::File => out.push(path),
            ScanKind::Dir  => collect_recursive(root, &path, out, skipped)?,
            ScanKind::Skip(why) => {
                let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                skipped.push(format!("{} — {}", rel, why));
            }
        }
    }
    Ok(())
}

/// Collects all subdirectories under `dir` recursively (not including `dir` itself).
fn collect_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    collect_dirs_recursive(dir, dir, &mut out)?;
    Ok(out)
}

fn collect_dirs_recursive(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let ScanKind::Dir = scan_kind(root, dir, &entry) {
            let path = entry.path();
            out.push(path.clone());
            collect_dirs_recursive(root, &path, out)?;
        }
    }
    Ok(())
}

// ── Log and ETA ──────────────────────────────────────────────────────────────

/// Sends a log line to the UI via the `Msg::Log` channel message.
///
/// `let _ = …` : the `send()` return value (`Result<(), SendError>`) is
/// intentionally discarded. A send failure only happens if the receiver
/// (the Tauri forwarding thread) has been dropped — which means the window
/// is closing. In that case, silently dropping the log is correct behaviour.
/// Without `let _ = …`, the compiler would emit an "unused Result" warning.
fn log(tx: &Sender<Msg>, msg: &str) {
    let _ = tx.send(Msg::Log(msg.to_string()));
}

/// Copy a file with pause/cancel support, using chunked copy_file_range on Linux
/// (64 MiB per call) or a 4 MiB buffered read/write loop on other platforms.
/// `wait_if_paused()` is checked between each chunk.
fn copy_file(src: &Path, dst: &Path, pc: &PauseCancel, bytes_out: &ByteTally) -> io::Result<u64> {
    // Last line of defence: opening the destination truncates it, which would
    // destroy the source if both paths are the same file (hard link, bind
    // mount, or a path the up-front check did not catch).
    if is_same_file(src, dst) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "destination is the source file itself — not overwritten"));
    }
    let expected = fs::metadata(src)?.len();
    // State of an existing destination file before we touch it, to know
    // afterwards whether a failed attempt modified it.
    let before = fs::metadata(dst).ok().map(|m| (m.len(), m.modified().ok()));
    let result = match copy_file_inner(src, dst, pc, bytes_out) {
        // The byte count must match the source size seen before the copy: a
        // short copy or a source that changed meanwhile is an error, not a
        // file left to be caught (or not) by verification.
        Ok(n) if n != expected => Err(io::Error::new(io::ErrorKind::Other, format!(
            "copied {} bytes but the source has {} (source changed during the copy?)", n, expected))),
        other => other,
    };
    if result.is_err() {
        // Never leave a partial file behind (error or cancel): it would look
        // like a complete copy to anyone browsing the drive. But only remove
        // what this attempt created or rewrote: an existing file the copy
        // never opened (unreadable source, no write permission) is kept.
        let after = fs::metadata(dst).ok().map(|m| (m.len(), m.modified().ok()));
        if after.is_some() && (before.is_none() || after != before) {
            let _ = fs::remove_file(dst);
        }
    }
    result
}

fn copy_file_inner(src: &Path, dst: &Path, pc: &PauseCancel, bytes_out: &ByteTally) -> io::Result<u64> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let src_file = fs::File::open(src)?;
        unsafe { libc::posix_fadvise(src_file.as_raw_fd(), 0, 0, libc::POSIX_FADV_SEQUENTIAL); }
        let src_mtime = src_file.metadata().ok().and_then(|m| m.modified().ok());
        let dst_file = fs::OpenOptions::new()
            .write(true).create(true).truncate(true)
            .open(dst)?;
        const CHUNK: usize = 64 * 1024 * 1024;
        let src_fd = src_file.as_raw_fd();
        let dst_fd = dst_file.as_raw_fd();
        let mut total = 0u64;
        let mut use_cfr = true;
        'cfr: loop {
            pc.wait_if_paused()
                .map_err(|_| io::Error::new(io::ErrorKind::Interrupted, "cancelled"))?;
            let ret = unsafe {
                libc::copy_file_range(src_fd, std::ptr::null_mut(), dst_fd, std::ptr::null_mut(), CHUNK, 0)
            };
            match ret.cmp(&0) {
                std::cmp::Ordering::Equal   => break,
                std::cmp::Ordering::Greater => { total += ret as u64; bytes_out.add(ret as u64); }
                std::cmp::Ordering::Less    => {
                    let err = io::Error::last_os_error();
                    let raw = err.raw_os_error().unwrap_or(0);
                    if raw == libc::EXDEV || raw == libc::ENOSYS || raw == libc::EOPNOTSUPP {
                        use_cfr = false;
                        break 'cfr;
                    }
                    return Err(err);
                }
            }
        }
        if !use_cfr {
            drop(src_file);
            drop(dst_file);
            return copy_file_buffered_chunked(src, dst, pc, bytes_out);
        }
        drop(dst_file);
        if let Some(mtime) = src_mtime { set_mtime_via_path(dst, mtime); }
        return Ok(total);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let src_mtime = fs::metadata(src).ok().and_then(|m| m.modified().ok());
        let total = copy_file_buffered_chunked(src, dst, pc, bytes_out)?;
        if let Some(mtime) = src_mtime {
            if let Ok(f) = fs::OpenOptions::new().write(true).open(dst) {
                let _ = f.set_modified(mtime);
            }
        }
        Ok(total)
    }
}

/// Buffered chunked copy fallback — 4 MiB chunks with pause/cancel checks.
fn copy_file_buffered_chunked(src: &Path, dst: &Path, pc: &PauseCancel, bytes_out: &ByteTally) -> io::Result<u64> {
    use std::io::{Read, Write};
    let mut src_file = fs::File::open(src)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        unsafe { libc::posix_fadvise(src_file.as_raw_fd(), 0, 0, libc::POSIX_FADV_SEQUENTIAL); }
    }
    let src_mtime = src_file.metadata().ok().and_then(|m| m.modified().ok());
    let mut dst_file = fs::OpenOptions::new()
        .write(true).create(true).truncate(true)
        .open(dst)?;
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    let mut total = 0u64;
    loop {
        pc.wait_if_paused()
            .map_err(|_| io::Error::new(io::ErrorKind::Interrupted, "cancelled"))?;
        let n = src_file.read(&mut buf)?;
        if n == 0 { break; }
        dst_file.write_all(&buf[..n])?;
        total += n as u64;
        bytes_out.add(n as u64);
    }
    // On non-Linux: set mtime on the open fd — macOS/Windows don't override on close.
    // On Linux:     close first, then utimensat via path — FUSE drivers (ntfs-3g,
    //               fuse-exfat) reset mtime to "now" when the write fd is closed,
    //               so any fd-based set_modified call would be silently overridden.
    #[cfg(not(target_os = "linux"))]
    if let Some(mtime) = src_mtime { let _ = dst_file.set_modified(mtime); }
    drop(dst_file);
    #[cfg(target_os = "linux")]
    if let Some(mtime) = src_mtime { set_mtime_via_path(dst, mtime); }
    Ok(total)
}

/// Formats a byte-per-second value as a human-readable speed string.
/// Returns "…" during the initial warmup before a measurement is available.
fn fmt_speed(bps: f64) -> String {
    if bps < 100.0 { return "…".to_string(); }
    if bps >= 1_073_741_824.0 {
        format!("{:.1} GB/s", bps / 1_073_741_824.0)
    } else if bps >= 1_048_576.0 {
        format!("{:.0} MB/s", bps / 1_048_576.0)
    } else {
        format!("{:.0} KB/s", bps / 1_024.0)
    }
}

// ── Linux-only helpers: FUSE detection, page-cache eviction, filesystem sync ──

/// Returns `true` if `path` lives on a FUSE-mounted filesystem.
///
/// ## How it works
///
/// Calls `statfs(2)` on the path and checks `statfs.f_type` against
/// `FUSE_SUPER_MAGIC` (0x65735546, defined in `<linux/magic.h>`). Every FUSE
/// filesystem — ntfs-3g, fuse-exfat, sshfs, encfs, s3fs … — reports this magic
/// number, regardless of what actual filesystem the FUSE driver implements.
///
/// ## Why we detect FUSE
///
/// FUSE filesystems have two properties that affect copy correctness/performance:
///
/// 1. **O_DIRECT fails** (EINVAL): `hash_direct()` falls back to buffered I/O,
///    which reads from the kernel page cache instead of the physical disk.
///    Without mitigation, Phase 2 hashes cached RAM, not actual disk data.
///
/// 2. **fsync is expensive**: ntfs-3g serialises every `fsync()` call through
///    the FUSE daemon. The per-file `sync_all()` pattern in Phase 1 makes N×M
///    fsync round-trips (N files × M destinations), each triggering a full
///    cache flush on the FUSE side. On ntfs-3g, this can be 10–100× slower
///    than on a native kernel filesystem.
///
/// ## Return value
///
/// Returns `false` on any error (path not found, stat fails, etc.) — the caller
/// treats a detection failure conservatively as "not FUSE" and uses the standard
/// code path.
#[cfg(target_os = "linux")]
fn is_fuse_path(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // Build a NUL-terminated C string from the path bytes for the statfs() call.
    // CString::new() fails if the path contains a NUL byte, which is illegal on
    // Linux anyway — treat that as "not FUSE".
    let c_path = match std::ffi::CString::new(path.as_os_str().as_bytes()) {
        Ok(p)  => p,
        Err(_) => return false,
    };
    // SAFETY: `buf` is fully initialised by statfs() on success. We check the
    // return value before reading any field.
    let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statfs(c_path.as_ptr(), &mut buf) };
    if ret != 0 { return false; }
    // FUSE_SUPER_MAGIC = 0x65735546 (little-endian ASCII "UFse").
    // Cast to u64 for cross-architecture safety: f_type is i32 on 32-bit Linux
    // and i64 on 64-bit Linux; the constant 0x65735546 fits in both.
    (buf.f_type as u64) == 0x6573_5546_u64
}

/// Sets a file's modification time via `utimensat(2)` using the file path.
///
/// Unlike `File::set_modified()` (which calls `futimens` on an open fd),
/// this function works on a path and must be called **after** the file is closed.
/// This is critical on FUSE filesystems (ntfs-3g, fuse-exfat): those drivers
/// update mtime when a file fd is closed after writing, overriding any mtime
/// set on the still-open fd. By closing first and then issuing a separate
/// `utimensat` syscall, the FUSE driver processes it as a standalone `FUSE_SETATTR`
/// that is not silently overridden.
///
/// Only the mtime is changed; atime is left untouched via `UTIME_OMIT`.
/// Errors are silently ignored — a wrong mtime is logged at the conflict-check
/// step on the next run, which is the user-visible signal.
#[cfg(target_os = "linux")]
fn set_mtime_via_path(path: &Path, mtime: std::time::SystemTime) {
    use std::os::unix::ffi::OsStrExt;
    use std::ffi::CString;
    if let Ok(path_c) = CString::new(path.as_os_str().as_bytes()) {
        let dur = mtime.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let times = [
            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
            libc::timespec {
                tv_sec:  dur.as_secs() as libc::time_t,
                tv_nsec: dur.subsec_nanos() as libc::c_long,
            },
        ];
        unsafe { libc::utimensat(libc::AT_FDCWD, path_c.as_ptr(), times.as_ptr(), 0); }
    }
}

/// Evicts a file's pages from the OS page cache via `posix_fadvise(FADV_DONTNEED)`.
///
/// ## Purpose
///
/// After Phase 1 copy, the destination file's data lives in the kernel page cache
/// (it was just written there). On FUSE filesystems, `O_DIRECT` fails, so
/// `hash_direct()` falls back to standard buffered I/O. Without eviction, that
/// buffered read would return the in-RAM cached copy — hashing RAM, not disk.
///
/// Calling `fadvise_dontneed` before Phase 2 hashing tells the kernel to release
/// those pages. The next `read()` on the file goes to the FUSE driver → physical
/// disk, restoring the disk-to-disk integrity guarantee.
///
/// ## Prerequisite: all dirty pages must be flushed first
///
/// `FADV_DONTNEED` can only evict **clean** (already-flushed) pages. If dirty
/// pages still exist, the kernel ignores the hint for those pages.
/// This is why `syncfs()` is called at the end of Phase 1, before this function:
/// syncfs flushes all dirty pages to disk, leaving them clean and evictable.
///
/// ## Advisory nature
///
/// `posix_fadvise` is a hint — the kernel is free to ignore it. In practice on
/// Linux with a clean page cache, it reliably drops the pages. If eviction fails
/// silently, the subsequent hash may read from cache instead of disk, but the
/// hash result is still bit-accurate (cache == disk after syncfs). The only risk
/// is a false pass if the disk has a hardware write error not reflected in the
/// cache — that risk is the same as without O_DIRECT.
///
/// Errors are silently ignored: this is a best-effort optimisation.
#[cfg(target_os = "linux")]
fn fadvise_dontneed(path: &Path) {
    use std::os::unix::io::AsRawFd;
    // Open the file read-only to obtain a file descriptor.
    // The file must exist at this point (it was just copied in Phase 1).
    if let Ok(f) = fs::File::open(path) {
        // POSIX_FADV_DONTNEED = 4 (linux/fadvise.h):
        //   "The specified data will not be accessed in the near future."
        //   The kernel releases the cached pages for this range.
        //   Offset 0 + length 0 = the entire file.
        unsafe {
            libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
        // The fd is dropped here. The eviction is not synchronous: the kernel
        // processes the hint asynchronously, but in practice pages are evicted
        // before the next read() on a different fd (which hash_direct opens).
    }
}

/// Calls `syncfs(2)` on the filesystem containing `path`, flushing all buffered
/// dirty pages on that filesystem to physical storage.
///
/// ## Why syncfs instead of per-file fsync?
///
/// `sync_all()` (fsync) flushes one specific file. After N files copied to M
/// destinations, the traditional approach makes N×M fsync syscalls. On FUSE
/// filesystems (ntfs-3g), each fsync is forwarded to the FUSE daemon, which
/// serialises it and writes it through — this is extremely slow.
///
/// `syncfs(2)` flushes the **entire filesystem** in one call. The kernel batches
/// all dirty pages for that mount and writes them in one pass, regardless of how
/// many files are involved. For a complete transfer of N files to one FUSE
/// destination, this reduces the number of expensive FUSE daemon round-trips from
/// N to 1.
///
/// ## Durability guarantee
///
/// `syncfs()` provides the same physical-disk durability as `fsync()` for all
/// files currently buffered on the filesystem. After it returns, all data written
/// during Phase 1 is guaranteed to be on physical storage.
///
/// ## Available since Linux 2.6.39 (2011)
///
/// All supported Ubuntu/Debian/Fedora/Arch distributions include this syscall.
/// The `libc` crate exposes it as `libc::syncfs(fd: c_int) -> c_int`.
#[cfg(target_os = "linux")]
fn syncfs_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // Open the directory to obtain a file descriptor for syncfs().
    // `open(path, O_RDONLY)` on a directory is valid on Linux and does not
    // require write permission — we only need the fd to identify the filesystem.
    let dir = fs::File::open(path)?;
    // SAFETY: dir.as_raw_fd() is a valid, open file descriptor.
    let ret = unsafe { libc::syncfs(dir.as_raw_fd()) };
    if ret != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// ── Integration tests: run() end to end on temporary directories ─────────────
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Fresh, empty directory under the system temp dir.
    fn tmp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::AtomicUsize;
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "bartleby_test_{}_{}_{}", tag, std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Source tree: files of distinct sizes at the root, plus `sub/x.bin`.
    fn make_source(root: &Path) -> PathBuf {
        let src = root.join("A001");
        fs::create_dir_all(src.join("sub")).unwrap();
        for (i, name) in ["a.bin", "b.bin", "c.bin", "d.bin"].iter().enumerate() {
            fs::write(src.join(name), vec![i as u8 + 1; 1000 * (i + 1) + 7]).unwrap();
        }
        fs::write(src.join("sub").join("x.bin"), vec![9u8; 4321]).unwrap();
        src
    }

    /// Runs the engine to completion, answering every prompt with Continue.
    /// Returns (success, summary, full log).
    fn run_job(src: &Path, dsts: Vec<PathBuf>, algo: HashAlgo) -> (bool, String, String) {
        run_job_with(src, dsts, algo, false, || Reply::Continue)
    }

    fn run_job_with(src: &Path, dsts: Vec<PathBuf>, algo: HashAlgo, subfolder: bool,
                    conflict_reply: fn() -> Reply) -> (bool, String, String) {
        run_job_full(src, dsts, algo, subfolder, false, conflict_reply)
    }

    /// Same, with the copy-as-subfolder option and the reply given to the
    /// file-conflict prompt.
    fn run_job_full(src: &Path, dsts: Vec<PathBuf>, algo: HashAlgo, subfolder: bool, mhl: bool,
                    conflict_reply: fn() -> Reply) -> (bool, String, String) {
        let (tx, rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let pc = PauseCancel::new();
        let src = src.to_path_buf();
        let h = std::thread::spawn(move || {
            run(src, dsts, algo, false, false, false, mhl, subfolder,
                String::new(), String::new(), String::new(),
                String::new(), String::new(), String::new(),
                Settings::default(), false, tx, reply_rx, pc)
        });
        let mut logs = String::new();
        let result = loop {
            match rx.recv_timeout(Duration::from_secs(60)).expect("engine timed out") {
                Msg::Log(l) => logs.push_str(&l),
                Msg::Done(ok, s) => break (ok, s),
                Msg::Conflicts(_) => reply_tx.send(conflict_reply()).unwrap(),
                Msg::NonEmptyDest(_) => {
                    reply_tx.send(Reply::Continue).unwrap();
                }
                Msg::Progress(..) | Msg::Stats(_) => {}
            }
        };
        h.join().unwrap();
        (result.0, result.1, logs)
    }

    /// Destination where `sub` is a regular file, so `sub/x.bin` cannot be copied.
    fn broken_dest(root: &Path) -> PathBuf {
        let dst = root.join("dst_broken");
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("sub"), b"not a directory").unwrap();
        dst
    }

    #[test]
    fn hashed_copy_succeeds_and_files_match() {
        let root = tmp_dir("ok");
        let src = make_source(&root);
        let dst = root.join("dst");
        let (ok, summary, logs) = run_job(&src, vec![dst.clone()], HashAlgo::Xxh64);
        assert!(ok, "summary: {summary}\n{logs}");
        for rel in ["a.bin", "b.bin", "c.bin", "d.bin", "sub/x.bin"] {
            assert_eq!(fs::read(src.join(rel)).unwrap(), fs::read(dst.join(rel)).unwrap(), "{rel}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    // C1: copy-only mode must not report success when a file failed to copy.
    #[test]
    fn copy_only_reports_failure_on_copy_error() {
        let root = tmp_dir("c1");
        let src = make_source(&root);
        let dst = broken_dest(&root);
        let (ok, summary, logs) = run_job(&src, vec![dst], HashAlgo::None);
        assert!(!ok, "expected failure, got: {summary}\n{logs}");
        assert!(logs.contains("could not be copied"), "{logs}");
        assert!(logs.contains("sub/x.bin"), "{logs}");
        let _ = fs::remove_dir_all(&root);
    }

    // M3: in size mode, a failed copy must not shift the size comparison of
    // the following files (no false SIZE MISMATCH). Half of the files fail
    // (a directory blocks their destination path), interleaved, so whatever
    // the read_dir order a failure almost surely precedes a success.
    #[test]
    fn size_mode_after_copy_error_has_no_false_mismatch() {
        let root = tmp_dir("m3");
        let src = root.join("A002");
        let dst = root.join("dst");
        fs::create_dir_all(&src).unwrap();
        for i in 0..20usize {
            let name = format!("f{:02}.bin", i);
            fs::write(src.join(&name), vec![i as u8; 100 * (i + 1) + 3]).unwrap();
            if i % 2 == 0 { fs::create_dir_all(dst.join(&name)).unwrap(); }
        }
        let (ok, summary, logs) = run_job(&src, vec![dst], HashAlgo::Size);
        assert!(!ok, "expected failure, got: {summary}\n{logs}");
        assert!(!logs.contains("SIZE MISMATCH"), "{logs}");
        assert!(summary.contains("10/20"), "summary: {summary}");
        let _ = fs::remove_dir_all(&root);
    }

    // Hashed mode with a copy error: the job fails and lists the file.
    #[test]
    fn hashed_mode_reports_copy_error() {
        let root = tmp_dir("hash_err");
        let src = make_source(&root);
        let dst = broken_dest(&root);
        let (ok, summary, logs) = run_job(&src, vec![dst], HashAlgo::Xxh64);
        assert!(!ok, "expected failure, got: {summary}\n{logs}");
        assert!(!logs.contains("MISMATCH"), "{logs}");
        assert!(logs.contains("could not be copied"), "{logs}");
        let _ = fs::remove_dir_all(&root);
    }

    // M1: copying a card "as subfolder" into its own parent folder targets the
    // source itself; it must be refused before anything is truncated.
    #[test]
    fn destination_equal_to_source_is_refused() {
        let root = tmp_dir("m1");
        let src = make_source(&root);
        let before = fs::read(src.join("c.bin")).unwrap();
        let (ok, summary, logs) = run_job_with(&src, vec![root.clone()], HashAlgo::Xxh64, true,
                                               || Reply::Continue);
        assert!(!ok, "expected refusal, got: {summary}\n{logs}");
        assert!(summary.contains("refused"), "summary: {summary}");
        assert_eq!(fs::read(src.join("c.bin")).unwrap(), before, "source was modified");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn destination_inside_source_or_duplicated_is_refused() {
        let root = tmp_dir("m1b");
        let src = make_source(&root);
        let (ok, summary, _) = run_job(&src, vec![src.join("sub")], HashAlgo::None);
        assert!(!ok && summary.contains("refused"), "inside source: {summary}");
        let dst = root.join("dst");
        let (ok, summary, _) = run_job(&src, vec![dst.clone(), root.join("x").join("..").join("dst")],
                                       HashAlgo::None);
        assert!(!ok && summary.contains("twice"), "duplicate: {summary}");
        let _ = fs::remove_dir_all(&root);
    }

    // M2: "skip and keep" must never overwrite the existing file, even when it
    // cannot be renamed out of the way (read-only destination folder).
    #[cfg(unix)]
    #[test]
    fn skip_keep_never_overwrites_when_rename_fails() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 { return; } // root ignores permissions
        let root = tmp_dir("m2");
        let src = make_source(&root);
        let dst = root.join("dst");
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("a.bin"), b"precious existing file").unwrap();
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o555)).unwrap();
        let (ok, summary, logs) = run_job_with(&src, vec![dst.clone()], HashAlgo::None, false,
                                               || Reply::SkipKeep);
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(fs::read(dst.join("a.bin")).unwrap(), b"precious existing file",
                   "existing file was overwritten\n{logs}");
        assert!(!ok, "expected failure, got: {summary}\n{logs}");
        let _ = fs::remove_dir_all(&root);
    }

    /// Content of the single checksum file with extension `ext` in `dir`.
    fn read_checksum(dir: &Path, ext: &str) -> String {
        let f = fs::read_dir(dir).unwrap().flatten()
            .find(|e| e.path().extension().map_or(false, |x| x == ext))
            .unwrap_or_else(|| panic!("no .{ext} in {}", dir.display()));
        fs::read_to_string(f.path()).unwrap()
    }

    // M4 / M5: a failure on one destination must not remove the file from the
    // other destination's records, and the failed destination must not record
    // a hash for a file it does not hold.
    #[test]
    fn failure_on_one_destination_keeps_others_complete() {
        let root = tmp_dir("m4");
        let src = make_source(&root);
        let good = root.join("dst_good");
        let bad = broken_dest(&root);
        let (ok, summary, logs) = run_job(&src, vec![good.clone(), bad.clone()], HashAlgo::Xxh64);
        assert!(!ok, "expected failure, got: {summary}\n{logs}");
        assert!(summary.contains("4/5"), "summary: {summary}");
        assert_eq!(fs::read(src.join("sub/x.bin")).unwrap(),
                   fs::read(good.join("sub/x.bin")).unwrap());

        let good_sums = read_checksum(&good, "xxh64");
        assert_eq!(good_sums.lines().filter(|l| !l.starts_with('#')).count(), 5, "{good_sums}");
        assert!(good_sums.contains("  sub/x.bin"), "{good_sums}");

        let bad_sums = read_checksum(&bad, "xxh64");
        assert_eq!(bad_sums.lines().filter(|l| !l.starts_with('#')).count(), 4, "{bad_sums}");
        assert!(bad_sums.contains("# FAILED") && bad_sums.contains("sub/x.bin"), "{bad_sums}");
        let _ = fs::remove_dir_all(&root);
    }

    // M6: the MHL history lives in the copied card folder and continues the
    // card's own history; ascmhl/ files are never listed as media.
    #[test]
    fn mhl_history_travels_with_the_card() {
        let root = tmp_dir("mhl");
        let src = make_source(&root);
        // The card already carries one generation (e.g. written by the camera
        // or an earlier offload), recording a.bin with its real XXH64.
        let a_hash = hash_file_path(&src.join("a.bin"), HashAlgo::Xxh64).unwrap();
        mhl_report::write_generation(&src, "xxh64", "in-place",
            &[mhl_report::MhlEntry { rel: "a.bin".into(), hash: a_hash, action: "original" }],
            "", "", &Settings::default(), chrono::Utc::now() - chrono::Duration::hours(1)).unwrap();

        let dst = root.join("dst");
        let (ok, summary, logs) = run_job_full(&src, vec![dst.clone()], HashAlgo::Xxh64, true, true,
                                               || Reply::Continue);
        assert!(ok, "summary: {summary}\n{logs}");

        let hist = dst.join("A001").join("ascmhl");
        assert!(!dst.join("ascmhl").exists(), "history must not be at the drive root");
        let (gen2, n) = mhl_report::scan_ascmhl_dir(&hist).expect("no generation");
        assert_eq!(n, 2, "should continue the card history");
        let xml = fs::read_to_string(&gen2).unwrap();
        assert!(xml.contains(">a.bin</path>"), "{xml}");
        assert!(xml.contains("action=\"verified\""), "a.bin was already recorded:\n{xml}");
        assert!(xml.contains("action=\"original\""), "{xml}");
        assert!(!xml.contains("\">ascmhl"), "history files listed as media:\n{xml}");
        let chain = fs::read_to_string(hist.join("ascmhl_chain.xml")).unwrap();
        assert!(chain.contains("sequencenr=\"2\""), "{chain}");

        let sums = read_checksum(&dst, "xxh64");
        assert!(!sums.contains("ascmhl"), "{sums}");
        assert!(sums.contains("A001/sub/x.bin"), "{sums}");
        let _ = fs::remove_dir_all(&root);
    }

    // The journal gets the job's figures just before Done.
    #[test]
    fn stats_are_sent_before_done() {
        let root = tmp_dir("stats");
        let src = make_source(&root);
        let dst = root.join("dst");
        let (tx, rx) = mpsc::channel();
        let (_reply_tx, reply_rx) = mpsc::channel();
        let h = std::thread::spawn(move || run(src, vec![dst], HashAlgo::Xxh64,
            false, false, false, false, false,
            String::new(), String::new(), String::new(), String::new(), String::new(), String::new(),
            Settings::default(), true, tx, reply_rx, PauseCancel::new()));
        let mut stats = None;
        let ok = loop {
            match rx.recv_timeout(Duration::from_secs(60)).expect("engine timed out") {
                Msg::Stats(st) => stats = Some(st),
                Msg::Done(ok, _) => break ok,
                _ => {}
            }
        };
        h.join().unwrap();
        assert!(ok);
        let st = stats.expect("no Stats before Done");
        assert_eq!(st.errors, 0);
        assert!(st.files >= 2 && st.bytes > 0, "{st:?}");
        // Metadata was read (collect_meta) but these files are not clips.
        assert_eq!(st.clips, Some(0));
        let _ = fs::remove_dir_all(&root);
    }

    /// Real media → journal → Excel, to look at by hand:
    /// `BARTLEBY_JOURNAL_SRC=… BARTLEBY_JOURNAL_DST=… cargo test journal_fixture -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn journal_fixture() {
        let src = PathBuf::from(std::env::var("BARTLEBY_JOURNAL_SRC").expect("BARTLEBY_JOURNAL_SRC"));
        let dst = PathBuf::from(std::env::var("BARTLEBY_JOURNAL_DST").expect("BARTLEBY_JOURNAL_DST"));
        let (tx, rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let (s, d) = (src.clone(), dst.clone());
        let h = std::thread::spawn(move || run(s, vec![d], HashAlgo::Xxh64,
            false, false, false, false, true,
            String::new(), String::new(), String::new(), String::new(), String::new(), String::new(),
            Settings::default(), true, tx, reply_rx, PauseCancel::new()));
        let mut stats = None;
        let (ok, summary) = loop {
            match rx.recv_timeout(Duration::from_secs(600)).expect("engine timed out") {
                Msg::Stats(st) => stats = Some(st),
                Msg::Done(ok, s) => break (ok, s),
                Msg::NonEmptyDest(_) | Msg::Conflicts(_) => reply_tx.send(Reply::Continue).unwrap(),
                _ => {}
            }
        };
        h.join().unwrap();
        let st = stats.expect("no stats");
        println!("{ok} {summary}\n{st:?}");
        let rec = crate::project::JobRecord {
            day: "J01".into(), started_at: crate::project::now_local(), finished_at: crate::project::now_local(),
            label: src.file_name().unwrap().to_string_lossy().into(), source: src.display().to_string(),
            destinations: vec![dst.display().to_string()], camera: st.cameras.join(", "),
            reel: st.reels.join(", "),
            files: st.files, bytes: st.bytes, clips: st.clips, footage_secs: st.footage_secs,
            hash_algo: "xxh64".into(), status: if ok { "ok" } else { "errors" }.into(),
            summary, ..Default::default()
        };
        crate::project::export_xlsx(&dst.join("journal.xlsx"), "Fixture", &[rec], &[]).unwrap();
        println!("{}", dst.join("journal.xlsx").display());
    }

    #[test]
    fn durations_parse() {
        assert_eq!(duration_secs("01:32:07"), Some(5527));
        assert_eq!(duration_secs("03:45"), Some(225));
        assert_eq!(duration_secs(""), None);
    }

    // A reply sent when no prompt was waiting (double click, late answer)
    // must not be taken as the answer to the next prompt.
    #[test]
    fn stale_reply_is_not_used_for_the_next_prompt() {
        let root = tmp_dir("stale");
        let src = make_source(&root);
        let dst = root.join("dst");
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("other.txt"), b"x").unwrap(); // non-empty -> prompt
        let (tx, rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        reply_tx.send(Reply::Cancel).unwrap(); // stale
        let pc = PauseCancel::new();
        let h = std::thread::spawn(move || {
            run(src, vec![dst], HashAlgo::None, false, false, false, false, false,
                String::new(), String::new(), String::new(),
                String::new(), String::new(), String::new(),
                Settings::default(), false, tx, reply_rx, pc)
        });
        let ok = loop {
            match rx.recv_timeout(Duration::from_secs(60)).unwrap() {
                Msg::Done(ok, _) => break ok,
                Msg::NonEmptyDest(_) | Msg::Conflicts(_) => reply_tx.send(Reply::Continue).unwrap(),
                _ => {}
            }
        };
        h.join().unwrap();
        assert!(ok, "the stale Cancel was used as the answer");
        let _ = fs::remove_dir_all(&root);
    }

    // Entries that are not copied are reported, and a FIFO in the source
    // does not block the copy.
    #[cfg(unix)]
    #[test]
    fn skipped_entries_are_reported() {
        let root = tmp_dir("skip");
        let src = make_source(&root);
        std::os::unix::fs::symlink(src.join("a.bin"), src.join("link.bin")).unwrap();
        let fifo = std::ffi::CString::new(src.join("pipe").to_string_lossy().as_bytes()).unwrap();
        unsafe { libc::mkfifo(fifo.as_ptr(), 0o644); }
        fs::create_dir_all(src.join("sub").join(".Trashes")).unwrap(); // user data, not root
        fs::write(src.join("sub").join(".Trashes").join("keep.txt"), b"k").unwrap();
        let dst = root.join("dst");
        let (ok, summary, logs) = run_job(&src, vec![dst.clone()], HashAlgo::Xxh64);
        assert!(ok, "{summary}\n{logs}");
        assert!(logs.contains("link.bin — symbolic link"), "{logs}");
        assert!(logs.contains("pipe — special file"), "{logs}");
        assert!(dst.join("sub/.Trashes/keep.txt").exists(), "nested system-like folder must be copied");
        let _ = fs::remove_dir_all(&root);
    }

    // A failed copy must not delete an existing destination file it never opened.
    #[cfg(unix)]
    #[test]
    fn unreadable_source_keeps_existing_destination() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 { return; }
        let root = tmp_dir("unread");
        let src = make_source(&root);
        let dst = root.join("dst");
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("a.bin"), b"older good copy").unwrap();
        fs::set_permissions(src.join("a.bin"), fs::Permissions::from_mode(0o000)).unwrap();
        let (ok, _, logs) = run_job(&src, vec![dst.clone()], HashAlgo::None);
        fs::set_permissions(src.join("a.bin"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!ok, "{logs}");
        assert_eq!(fs::read(dst.join("a.bin")).unwrap(), b"older good copy");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_dates_are_preserved() {
        let root = tmp_dir("dirtime");
        let src = make_source(&root);
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        set_dir_mtime(&src.join("sub"), old);
        set_dir_mtime(&src, old + std::time::Duration::from_secs(60));
        let dst = root.join("dst");
        let (ok, summary, _) = run_job_full(&src, vec![dst.clone()], HashAlgo::Xxh64, true, true,
                                            || Reply::Continue);
        assert!(ok, "{summary}");
        let mt = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
        assert_eq!(mt(&dst.join("A001").join("sub")), old);
        // The card folder holds the new ascmhl/ generation, yet keeps its date.
        assert_eq!(mt(&dst.join("A001")), old + std::time::Duration::from_secs(60));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn identical_reports_are_generated_once() {
        let root = tmp_dir("rep");
        let src = make_source(&root);
        let (d1, d2) = (root.join("d1"), root.join("d2"));
        let (tx, rx) = mpsc::channel();
        let (_reply_tx, reply_rx) = mpsc::channel();
        let (s, a, b) = (src.clone(), d1.clone(), d2.clone());
        let h = std::thread::spawn(move || run(s, vec![a, b], HashAlgo::Xxh64,
            false, true, true, false, true,
            String::new(), String::new(), String::new(), String::new(), String::new(), String::new(),
            Settings::default(), false, tx, reply_rx, PauseCancel::new()));
        let mut logs = String::new();
        let ok = loop {
            match rx.recv_timeout(Duration::from_secs(120)).unwrap() {
                Msg::Log(l) => logs.push_str(&l),
                Msg::Done(ok, _) => break ok,
                _ => {}
            }
        };
        h.join().unwrap();
        assert!(ok, "{logs}");
        assert_eq!(logs.matches("Generating PDF report").count(), 1, "{logs}");
        assert_eq!(logs.matches("Generating HTML report").count(), 1, "{logs}");
        let find = |d: &Path, ext: &str| fs::read_dir(d).unwrap().flatten()
            .find(|e| e.path().extension().map_or(false, |x| x == ext)).unwrap().path();
        assert_eq!(fs::read(find(&d1, "pdf")).unwrap(), fs::read(find(&d2, "pdf")).unwrap());
        assert!(find(&d2, "html").exists());
        let _ = fs::remove_dir_all(&root);
    }

    // .xxh3 files must be readable by `xxhsum -c` (XXH3_ prefix) and by the
    // Verifier.
    #[test]
    fn xxh3_checksum_file_uses_xxhsum_prefix() {
        let root = tmp_dir("xxh3");
        let src = make_source(&root);
        let dst = root.join("dst");
        let (ok, summary, _) = run_job(&src, vec![dst.clone()], HashAlgo::Xxh3_64);
        assert!(ok, "{summary}");
        let sums = read_checksum(&dst, "xxh3");
        assert!(sums.lines().filter(|l| !l.starts_with('#')).all(|l| l.starts_with("XXH3_")), "{sums}");
        let _ = fs::remove_dir_all(&root);
    }

    /// Manual fixture for checking MHL output with the reference `ascmhl`
    /// tool: copies $BARTLEBY_MHL_SRC into $BARTLEBY_MHL_DST as a subfolder,
    /// with an MHL in $BARTLEBY_MHL_ALGO (default xxh64).
    /// `cargo test mhl_fixture -- --ignored`
    #[test]
    #[ignore]
    fn mhl_fixture() {
        let src = PathBuf::from(std::env::var("BARTLEBY_MHL_SRC").expect("BARTLEBY_MHL_SRC"));
        let dst = PathBuf::from(std::env::var("BARTLEBY_MHL_DST").expect("BARTLEBY_MHL_DST"));
        let algo = HashAlgo::from_str(&std::env::var("BARTLEBY_MHL_ALGO").unwrap_or("xxh64".into()));
        // BARTLEBY_FIXTURE_REPORTS=1 also writes the CSV / PDF / HTML reports
        // (to check their layout by eye).
        let reports = std::env::var("BARTLEBY_FIXTURE_REPORTS").is_ok();
        let (tx, rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let h = std::thread::spawn(move || run(src, vec![dst], algo, reports, reports, reports, true, true,
            String::new(), String::new(), String::new(), String::new(), String::new(), String::new(),
            Settings::default(), false, tx, reply_rx, PauseCancel::new()));
        let (ok, summary) = loop {
            match rx.recv_timeout(Duration::from_secs(600)).expect("engine timed out") {
                Msg::Log(l) => print!("{l}"),
                Msg::Done(ok, s) => break (ok, s),
                Msg::NonEmptyDest(_) | Msg::Conflicts(_) => reply_tx.send(Reply::Continue).unwrap(),
                Msg::Progress(..) | Msg::Stats(_) => {}
            }
        };
        h.join().unwrap();
        assert!(ok, "{summary}");
    }
}
