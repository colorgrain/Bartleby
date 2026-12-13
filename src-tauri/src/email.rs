// email.rs — email at the end of a job.
//
// Which jobs send an email is chosen in the main window with paper planes: one
// on a job card (an email when that job ends) or the one beside Copy (a single
// email when the whole queue is done, `send_jobs` with every job). Each email
// is a plain-text summary plus, as attachments, the checksum files and the
// reports the jobs wrote (one destination's copies), within `email_max_mb`.
// Recipients and attachments are project-scoped.
//
// The SMTP server (host, port, security, user, sender) is global; the password
// lives in the system keyring (`keyring` crate), never in settings.json.
//
// A message that cannot be sent (offline on set, server down) is kept in
// `{config dir}/outbox/` — the raw message (`.eml`) and its envelope
// (`.json`) — and sent again by `flush_outbox`: at startup, after each email
// sent, and from Settings → Email.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lettre::message::{header::{ContentTransferEncoding, ContentType}, Attachment, Body, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Address, Message, SmtpTransport, Transport};
use serde::{Deserialize, Serialize};

use crate::project::JobRecord;
use crate::settings::Settings;

const KEYRING_SERVICE: &str = "bartleby-smtp";

// ── Password (system keyring) ─────────────────────────────────────────────────

fn keyring_entry(s: &Settings) -> Result<keyring::Entry, String> {
    if s.smtp_host.trim().is_empty() { return Err("No SMTP server set.".into()); }
    let account = format!("{}@{}", s.smtp_user.trim(), s.smtp_host.trim());
    keyring::Entry::new(KEYRING_SERVICE, &account).map_err(|e| format!("System keyring: {}", e))
}

/// Stores the SMTP password for the current server and user ("" deletes it).
pub fn set_password(s: &Settings, password: &str) -> Result<(), String> {
    let entry = keyring_entry(s)?;
    if password.is_empty() {
        return match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("System keyring: {}", e)),
        };
    }
    entry.set_password(password).map_err(|e| format!("System keyring: {}", e))
}

fn password(s: &Settings) -> Result<Option<String>, String> {
    match keyring_entry(s)?.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("System keyring: {}", e)),
    }
}

pub fn has_password(s: &Settings) -> bool {
    matches!(password(s), Ok(Some(_)))
}

// ── Building the message ──────────────────────────────────────────────────────

/// Recipients: one string, addresses separated by commas, semicolons or
/// spaces. Returns the valid ones and the rejected ones.
pub fn parse_recipients(list: &str) -> (Vec<Mailbox>, Vec<String>) {
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    for part in list.split(|c: char| c == ',' || c == ';' || c == '\n').map(str::trim).filter(|p| !p.is_empty()) {
        // "Name <a@b>" or a bare address; several bare ones may be space-separated.
        if part.contains('<') {
            match part.parse::<Mailbox>() { Ok(m) => ok.push(m), Err(_) => bad.push(part.to_string()) }
        } else {
            for a in part.split_whitespace() {
                match a.parse::<Mailbox>() { Ok(m) => ok.push(m), Err(_) => bad.push(a.to_string()) }
            }
        }
    }
    (ok, bad)
}

fn sender(s: &Settings) -> Result<Mailbox, String> {
    let from = if s.email_from.trim().is_empty() { s.smtp_user.trim() } else { s.email_from.trim() };
    from.parse::<Mailbox>().map_err(|_| format!("Invalid sender address: {:?}", from))
}

/// Which written files to attach, in order of importance (the checksum file
/// is the smallest and the most useful). Each comes with its kind.
fn attachments_wanted(s: &Settings, reports: &[PathBuf]) -> Vec<PathBuf> {
    let ext = |p: &PathBuf| p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let kinds: [(bool, &[&str]); 4] = [
        (s.email_attach_checksum, &["md5", "sha1", "xxh64", "xxh3", "xxh128", "c4"]),
        (s.email_attach_pdf, &["pdf"]),
        (s.email_attach_csv, &["csv"]),
        (s.email_attach_html, &["html"]),
    ];
    let mut out = Vec::new();
    for (on, exts) in kinds {
        if !on { continue; }
        out.extend(reports.iter().filter(|p| exts.contains(&ext(p).as_str())).cloned());
    }
    out
}

fn mime_of(p: &Path) -> ContentType {
    let t = match p.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("pdf")  => "application/pdf",
        Some("html") => "text/html; charset=utf-8",
        Some("csv")  => "text/csv; charset=utf-8",
        _            => "text/plain; charset=utf-8",
    };
    ContentType::parse(t).unwrap_or(ContentType::TEXT_PLAIN)
}

fn fmt_bytes(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1000.0 { format!("{:.2} TB", gb / 1000.0) }
    else if gb >= 1.0 { format!("{:.2} GB", gb) }
    else { format!("{:.1} MB", b as f64 / 1e6) }
}

fn fmt_span(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn status_word(status: &str) -> &'static str {
    match status { "ok" => "OK", "errors" => "ERRORS", "cancelled" => "CANCELLED", _ => "FAILED" }
}

/// One finished job and the files it wrote.
pub type Job = (JobRecord, Vec<PathBuf>);

fn distinct<'a>(items: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut v: Vec<&str> = Vec::new();
    for x in items.filter(|x| !x.is_empty()) { if !v.contains(&x) { v.push(x); } }
    v
}

/// One job: "[Bartleby] Film · J03 · A001 — OK". Several: "… · J03 · 4 jobs —
/// OK" (or "— 1 WITH ERRORS").
pub fn subject(project: &str, recs: &[&JobRecord]) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !project.is_empty() { parts.push(project.to_string()); }
    let days = distinct(recs.iter().map(|r| r.day.as_str()));
    if !days.is_empty() { parts.push(days.join(", ")); }
    let bad = recs.iter().filter(|r| r.status != "ok").count();
    if let [rec] = recs {
        parts.push(rec.label.clone());
        return format!("[Bartleby] {} — {}", parts.join(" · "), status_word(&rec.status));
    }
    parts.push(format!("{} jobs", recs.len()));
    let state = if bad == 0 { "OK".to_string() } else { format!("{} WITH ERRORS", bad) };
    format!("[Bartleby] {} — {}", parts.join(" · "), state)
}

fn row(lines: &mut Vec<String>, k: &str, v: String) {
    if !v.trim().is_empty() { lines.push(format!("{:<14}{}", k, v)); }
}

/// The figures of one job (without project and day when they head the email).
fn job_lines(rec: &JobRecord, head: bool) -> Vec<String> {
    let mut l = Vec::new();
    if head { row(&mut l, "Job", rec.label.clone()); }
    if head { row(&mut l, "Status", status_word(&rec.status).to_string()); }
    row(&mut l, "Result", rec.summary.clone());
    if !rec.started_at.is_empty() {
        row(&mut l, "Copied", format!("{} → {}", rec.started_at.replace('T', " "),
            rec.finished_at.get(11..).unwrap_or(&rec.finished_at)));
    }
    row(&mut l, "Camera", rec.camera.clone());
    row(&mut l, "Reel", rec.reel.clone());
    row(&mut l, "Files", rec.files.to_string());
    row(&mut l, "Size", fmt_bytes(rec.bytes));
    row(&mut l, "Clips", rec.clips.map(|c| c.to_string()).unwrap_or_default());
    row(&mut l, "Footage", rec.footage_secs.map(fmt_span).unwrap_or_default());
    row(&mut l, "Check", if rec.hash_algo.is_empty() || rec.hash_algo == "none" { String::new() }
                         else { rec.hash_algo.to_uppercase() });
    row(&mut l, "Location", rec.location.clone());
    row(&mut l, "Note", rec.note.clone());
    row(&mut l, "Source", rec.source.clone());
    for (i, d) in rec.destinations.iter().enumerate() {
        row(&mut l, if i == 0 { "Destinations" } else { "" }, d.clone());
    }
    l
}

/// Plain-text body: one job's figures, or the totals then each job; then
/// the attachments.
pub fn body(project: &str, recs: &[&JobRecord], attached: &[String], skipped: &[String]) -> String {
    let mut l: Vec<String> = Vec::new();
    row(&mut l, "Project", project.to_string());
    row(&mut l, "Shooting day", distinct(recs.iter().map(|r| r.day.as_str())).join(", "));
    if let [rec] = recs {
        l.extend(job_lines(rec, true));
    } else {
        let bad = recs.iter().filter(|r| r.status != "ok").count();
        row(&mut l, "Jobs", if bad == 0 { format!("{} — all OK", recs.len()) }
                            else { format!("{} — {} with errors", recs.len(), bad) });
        row(&mut l, "Files", recs.iter().map(|r| r.files).sum::<u64>().to_string());
        row(&mut l, "Size", fmt_bytes(recs.iter().map(|r| r.bytes).sum()));
        if recs.iter().any(|r| r.clips.is_some()) {
            row(&mut l, "Clips", recs.iter().filter_map(|r| r.clips).sum::<u64>().to_string());
            row(&mut l, "Footage", fmt_span(recs.iter().filter_map(|r| r.footage_secs).sum()));
        }
        row(&mut l, "Cameras", distinct(recs.iter().flat_map(|r| r.camera.split(", "))).join(", "));
        for (i, rec) in recs.iter().enumerate() {
            l.push(String::new());
            let title = format!("── {}. {} — {} ", i + 1, rec.label, status_word(&rec.status));
            let pad = 60usize.saturating_sub(title.chars().count());
            l.push(format!("{}{}", title, "─".repeat(pad)));
            l.extend(job_lines(rec, false));
        }
    }
    let mut out = l.join("\n");
    if !attached.is_empty() {
        out.push_str("\n\nAttached:\n");
        for a in attached { out.push_str(&format!("  {}\n", a)); }
    }
    if !skipped.is_empty() {
        out.push_str("\nNot attached (over the size limit), on the destinations:\n");
        for a in skipped { out.push_str(&format!("  {}\n", a)); }
    }
    out.push_str("\n— Sent by Bartleby\n");
    out
}

fn build(s: &Settings, subject: &str, body: String, files: &[PathBuf]) -> Result<Message, String> {
    let (to, bad) = parse_recipients(&s.email_to);
    if !bad.is_empty() { return Err(format!("Invalid recipient(s): {}", bad.join(", "))); }
    if to.is_empty() { return Err("No recipient.".into()); }
    let from = sender(s)?;
    // A Message-ID on the sender's domain: many filters drop a message without
    // one (lettre adds none by itself), more readily when it has attachments.
    let id = format!("<{}.{}@{}>", chrono::Utc::now().format("%Y%m%d%H%M%S%f"), std::process::id(),
                     from.email.domain());
    let mut b = Message::builder().from(from).subject(subject).message_id(Some(id))
        .user_agent(format!("Bartleby {}", env!("CARGO_PKG_VERSION")));
    for m in to { b = b.to(m); }
    let text = SinglePart::plain(body);
    let msg = if files.is_empty() {
        b.singlepart(text)
    } else {
        let mut mp = MultiPart::mixed().singlepart(text);
        for f in files {
            let bytes = std::fs::read(f).map_err(|e| format!("{}: {}", f.display(), e))?;
            let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            // Base64 for every file: quoted-printable turned each line break
            // of a checksum or CSV file into "=0A".
            let body = Body::new_with_encoding(bytes, ContentTransferEncoding::Base64)
                .map_err(|_| format!("{}: cannot encode", f.display()))?;
            mp = mp.singlepart(Attachment::new(name).body(body, mime_of(f)));
        }
        b.multipart(mp)
    };
    msg.map_err(|e| e.to_string())
}

// ── Sending ───────────────────────────────────────────────────────────────────

fn transport(s: &Settings, typed_password: Option<&str>) -> Result<SmtpTransport, String> {
    let host = s.smtp_host.trim();
    if host.is_empty() { return Err("No SMTP server set (Settings → Email).".into()); }
    let builder = match s.smtp_security.as_str() {
        "tls"  => SmtpTransport::relay(host),
        "none" => Ok(SmtpTransport::builder_dangerous(host)),
        _      => SmtpTransport::starttls_relay(host),
    }.map_err(|e| e.to_string())?;
    let mut builder = builder.port(s.smtp_port).timeout(Some(Duration::from_secs(30)));
    if !s.smtp_user.trim().is_empty() {
        let pass = match typed_password.filter(|p| !p.is_empty()) {
            Some(p) => p.to_string(),
            None => password(s)?.ok_or("No SMTP password saved (Settings → Email).")?,
        };
        builder = builder.credentials(Credentials::new(s.smtp_user.trim().to_string(), pass));
    }
    Ok(builder.build())
}

/// Readable SMTP errors: the server's own text when it gave one.
fn smtp_error(e: lettre::transport::smtp::Error) -> String {
    let text = e.to_string();
    if e.is_permanent() { format!("refused by the server: {}", text) } else { text }
}

/// Envelope of a message waiting in the outbox.
#[derive(Serialize, Deserialize)]
struct Queued {
    from: String,
    to: Vec<String>,
    subject: String,
    queued_at: String,
    #[serde(default)]
    last_error: String,
}

fn outbox_dir() -> PathBuf {
    Settings::config_dir().join("outbox")
}

fn queue(msg: &Message, subject: &str, err: &str) -> Result<(), String> {
    let dir = outbox_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let env = msg.envelope();
    let q = Queued {
        from: env.from().map(|a| a.to_string()).unwrap_or_default(),
        to: env.to().iter().map(|a| a.to_string()).collect(),
        subject: subject.to_string(),
        queued_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        last_error: err.to_string(),
    };
    let stem = chrono::Local::now().format("%Y%m%d-%H%M%S-%f").to_string();
    std::fs::write(dir.join(format!("{}.eml", stem)), msg.formatted()).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(format!("{}.json", stem)),
                   serde_json::to_vec_pretty(&q).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// What happened to one email.
pub enum Outcome {
    Sent,
    /// Not sent now; kept in the outbox, sent again later.
    Queued(String),
}

/// Sends the email of one job, or one email for several (the end of a run
/// of jobs), with the files they wrote. Errors that a retry cannot fix (no
/// recipient, invalid address, missing password) are returned as `Err`;
/// network and server errors put the message in the outbox.
pub fn send_jobs(s: &Settings, project: &str, jobs: &[Job]) -> Result<Outcome, String> {
    let recs: Vec<&JobRecord> = jobs.iter().map(|(r, _)| r).collect();
    if recs.is_empty() { return Err("No job to report.".into()); }
    let reports: Vec<PathBuf> = jobs.iter().flat_map(|(_, f)| f.iter().cloned()).collect();
    let max = s.email_max_mb.max(1) as u64 * 1_000_000;
    let mut total = 0u64;
    let (mut files, mut attached, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    for f in attachments_wanted(s, &reports) {
        let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let Ok(size) = std::fs::metadata(&f).map(|m| m.len()) else { continue };
        // Base64 grows attachments by a third.
        let cost = size / 3 * 4 + 4;
        if total + cost <= max { total += cost; files.push(f); attached.push(name); }
        else { skipped.push(f.display().to_string()); }
    }
    let subject = subject(project, &recs);
    let msg = build(s, &subject, body(project, &recs, &attached, &skipped), &files)?;
    let mailer = transport(s, None)?;
    match mailer.send(&msg) {
        Ok(_) => Ok(Outcome::Sent),
        Err(e) => {
            let err = smtp_error(e);
            queue(&msg, &subject, &err).map_err(|q| format!("{} (and could not keep it to retry: {})", err, q))?;
            Ok(Outcome::Queued(err))
        }
    }
}

/// A short test message to the recipients. `typed_password`: the one being
/// edited, not saved yet (else the keyring's).
pub fn send_test(s: &Settings, typed_password: Option<&str>) -> Result<(), String> {
    let msg = build(s, "[Bartleby] Test email",
        "This is a test from Bartleby: the email settings work.\n\n— Sent by Bartleby\n".into(), &[])?;
    transport(s, typed_password)?.send(&msg).map(|_| ()).map_err(smtp_error)
}

pub fn outbox_len() -> usize {
    std::fs::read_dir(outbox_dir()).map(|rd| rd.filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "eml")).count()).unwrap_or(0)
}

/// Sends what waits in the outbox, oldest first; stops at the first network
/// error. Returns (sent, still waiting, last error).
pub fn flush_outbox(s: &Settings) -> (usize, usize, String) {
    let dir = outbox_dir();
    let mut emls: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "eml")).collect(),
        Err(_) => return (0, 0, String::new()),
    };
    if emls.is_empty() { return (0, 0, String::new()); }
    emls.sort();
    let mailer = match transport(s, None) {
        Ok(m) => m,
        Err(e) => return (0, emls.len(), e),
    };
    let mut sent = 0;
    let mut last_err = String::new();
    for eml in &emls {
        let meta = eml.with_extension("json");
        let q: Option<Queued> = std::fs::read(&meta).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let (Some(mut q), Ok(raw)) = (q, std::fs::read(eml)) else {
            // Half-written entry: nothing sensible to send.
            let _ = std::fs::remove_file(eml);
            let _ = std::fs::remove_file(&meta);
            continue;
        };
        let env = lettre::address::Envelope::new(
            q.from.parse::<Address>().ok(),
            q.to.iter().filter_map(|a| a.parse::<Address>().ok()).collect(),
        );
        let env = match env { Ok(e) => e, Err(_) => {
            let _ = std::fs::remove_file(eml);
            let _ = std::fs::remove_file(&meta);
            continue;
        }};
        match mailer.send_raw(&env, &raw) {
            Ok(_) => {
                sent += 1;
                let _ = std::fs::remove_file(eml);
                let _ = std::fs::remove_file(&meta);
            }
            Err(e) => {
                last_err = smtp_error(e);
                q.last_error = last_err.clone();
                if let Ok(b) = serde_json::to_vec_pretty(&q) { let _ = std::fs::write(&meta, b); }
                break;
            }
        }
    }
    (sent, emls.len() - sent, last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients_are_split_and_checked() {
        let (ok, bad) = parse_recipients("a@b.fr, Prod <prod@film.com>; c@d.org e@f.net\nnope");
        let got: Vec<String> = ok.iter().map(|m| m.email.to_string()).collect();
        assert_eq!(got, vec!["a@b.fr", "prod@film.com", "c@d.org", "e@f.net"]);
        assert_eq!(bad, vec!["nope"]);
        assert!(parse_recipients("  ").0.is_empty());
    }

    #[test]
    fn attachments_follow_the_toggles_and_order() {
        let mut s = Settings::default();
        s.email_attach_html = true;
        let reports: Vec<PathBuf> = ["r.html", "r.csv", "r.pdf", "A001.xxh64", "x.txt"].iter().map(PathBuf::from).collect();
        let names = |v: Vec<PathBuf>| v.iter().map(|p| p.display().to_string()).collect::<Vec<_>>();
        assert_eq!(names(attachments_wanted(&s, &reports)), vec!["A001.xxh64", "r.pdf", "r.csv", "r.html"]);
        s.email_attach_html = false;
        s.email_attach_checksum = false;
        assert_eq!(names(attachments_wanted(&s, &reports)), vec!["r.pdf", "r.csv"]);
    }

    #[test]
    fn message_has_subject_body_and_attachments() {
        let dir = std::env::temp_dir().join(format!("bartleby-mail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sum = dir.join("A001.md5");
        std::fs::write(&sum, "d41d8cd98f00b204e9800998ecf8427e  A001/clip.mov\n").unwrap();
        let mut s = Settings::default();
        s.email_to = "prod@film.com".into();
        s.email_from = "dit@film.com".into();
        let rec = JobRecord { day: "J03".into(), label: "A001".into(), status: "ok".into(),
                              files: 12, bytes: 412_000_000_000, clips: Some(8), footage_secs: Some(2400),
                              destinations: vec!["/mnt/RAID/A001".into(), "/mnt/SHUTTLE/A001".into()],
                              ..Default::default() };
        let subj = subject("Le Grand Film", &[&rec]);
        assert_eq!(subj, "[Bartleby] Le Grand Film · J03 · A001 — OK");
        let text = body("Le Grand Film", &[&rec], &["A001.md5".into()], &["/mnt/RAID/big.html".into()]);
        assert!(text.contains("Size          412.00 GB") && text.contains("Footage       0:40:00"));
        assert!(text.contains("\n              /mnt/SHUTTLE/A001") && text.contains("big.html"));
        let raw = String::from_utf8(build(&s, &subj, text, &[sum]).unwrap().formatted()).unwrap();
        assert!(raw.contains("filename=\"A001.md5\"") && raw.contains("To: prod@film.com"));
        s.email_to = "nope".into();
        assert!(build(&s, "x", String::new(), &[]).is_err());
        // Several jobs: totals, then each job.
        let b = JobRecord { label: "B002".into(), status: "errors".into(), day: "J03".into(), files: 3,
                            bytes: 1_000_000_000, clips: Some(2), footage_secs: Some(60),
                            camera: "RED V-RAPTOR".into(), ..Default::default() };
        let mut a = rec.clone();
        a.camera = "ARRI ALEXA 35".into();
        assert_eq!(subject("Film", &[&a, &b]), "[Bartleby] Film · J03 · 2 jobs — 1 WITH ERRORS");
        let text = body("Film", &[&a, &b], &[], &[]);
        assert!(text.contains("Jobs          2 — 1 with errors") && text.contains("Files         15"));
        assert!(text.contains("Footage       0:41:00") && text.contains("ARRI ALEXA 35, RED V-RAPTOR"));
        assert!(text.contains("── 2. B002 — ERRORS ─"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Against a real server, no TLS, no password (e.g. a local sink), with a
    /// temporary config dir for the outbox:
    /// `XDG_CONFIG_HOME=/tmp/cfg BARTLEBY_SMTP_PORT=2525 cargo test email_live -- --ignored --nocapture`
    /// Sends one job email, then (port closed) queues one, then sends it from
    /// the outbox once `BARTLEBY_SMTP_PORT2` (a running server) is used.
    #[test]
    #[ignore]
    fn email_live() {
        let port: u16 = std::env::var("BARTLEBY_SMTP_PORT").expect("BARTLEBY_SMTP_PORT").parse().unwrap();
        let dir = std::env::temp_dir().join(format!("bartleby-mail-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sum = dir.join("A001.xxh64");
        std::fs::write(&sum, "0123456789abcdef  A001/clip.mov\n").unwrap();
        let pdf = dir.join("A001.pdf");
        std::fs::write(&pdf, vec![b'%'; 300_000]).unwrap();
        let mut s = Settings::default();
        s.smtp_host = "127.0.0.1".into();
        s.smtp_port = port;
        s.smtp_security = "none".into();
        s.email_from = "dit@film.com".into();
        s.email_to = "prod@film.com, lab@post.com".into();
        s.email_max_mb = 1;
        let rec = JobRecord { day: "J03".into(), label: "A001".into(), status: "ok".into(), files: 2,
                              bytes: 300_000, ..Default::default() };
        assert!(matches!(send_jobs(&s, "Film", &[(rec.clone(), vec![sum.clone(), pdf.clone()])]), Ok(Outcome::Sent)));
        // A run of two jobs: one email, both jobs' files.
        let mut rec2 = rec.clone();
        rec2.label = "B002".into();
        assert!(matches!(send_jobs(&s, "Film", &[(rec.clone(), vec![sum.clone()]), (rec2, vec![pdf.clone()])]),
                         Ok(Outcome::Sent)));
        // Server unreachable: kept in the outbox.
        s.smtp_port = 1;
        match send_jobs(&s, "Film", &[(rec, vec![sum])]) {
            Ok(Outcome::Queued(e)) => println!("queued: {}", e),
            _ => panic!("expected the email to be queued"),
        }
        assert_eq!(outbox_len(), 1);
        s.smtp_port = port;
        let (sent, waiting, err) = flush_outbox(&s);
        assert_eq!((sent, waiting, err.as_str()), (1, 0, ""));
        std::fs::remove_dir_all(&dir).ok();
    }


    /// Writes, reads and deletes a dummy entry in the system keyring.
    #[test]
    #[ignore]
    fn keyring_live() {
        let mut s = Settings::default();
        s.smtp_host = "bartleby-test.invalid".into();
        s.smtp_user = "nobody".into();
        set_password(&s, "secret-é").unwrap();
        assert_eq!(password(&s).unwrap().as_deref(), Some("secret-é"));
        set_password(&s, "").unwrap();
        assert_eq!(password(&s).unwrap(), None);
        assert!(!has_password(&s));
    }

}

