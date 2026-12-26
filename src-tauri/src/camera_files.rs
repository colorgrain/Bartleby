// camera_files.rs — The camera files of a copied card: what a job sends to an
// application (DaVinci Resolve…), and what it leaves out, with why.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Image sequences: one clip per sequence (the first frame), not per frame.
pub const SEQ_EXTS: &[&str] = &["dpx", "exr", "ari", "dng", "tif", "tiff"];

/// A clip to send: its file (first frame of a sequence), its folder relative
/// to the media folder, its name (for the proxy file) and, for an image
/// sequence, its frames (printf pattern + first and last frame number).
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub file: PathBuf,
    pub rel: PathBuf,
    pub name: String,
    pub seq: Option<(PathBuf, u64, u64)>,
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// "A001C001_220101.0000123" → ("A001C001_220101", true).
pub fn split_frame(stem: &str) -> (&str, bool) {
    let digits = stem.bytes().rev().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 { return (stem, false); }
    let head = &stem[..stem.len() - digits];
    (head.trim_end_matches(['.', '_', '-']), true)
}

/// Folders of a card that hold the camera's own proxies or thumbnails.
const CAMERA_PROXY_DIRS: &[&str] = &["sub", "proxy", "proxies", "thmbnl", "thumbnail", "thumbnails"];

/// The card's camera files under `media`, sorted: video files (a RED clip
/// split into `_001.R3D`, `_002.R3D`… counts once) and image sequences (one
/// entry each), of one kind only — the extension with the most bytes. Hidden
/// entries, `ascmhl/`, the camera's proxy / thumbnail folders and `skip` (the
/// proxy folder) are left out.
pub fn media_clips(media: &Path, skip: Option<&Path>) -> Vec<Clip> {
    let mut out = Vec::new();
    walk(media, media, skip, &mut out);
    let mut bytes: HashMap<String, u64> = HashMap::new();
    for c in &out {
        let size = std::fs::metadata(&c.file).map(|m| m.len()).unwrap_or(0).max(1);
        *bytes.entry(ext_of(&c.file)).or_default() += size;
    }
    let Some(main) = bytes.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))).map(|(k, _)| k.clone()) else { return out };
    out.retain(|c| ext_of(&c.file) == main);
    out
}

fn walk(root: &Path, dir: &Path, skip: Option<&Path>, out: &mut Vec<Clip>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    let rel = dir.strip_prefix(root).unwrap_or(Path::new("")).to_path_buf();
    // Sequences of this folder: (name, ext) → (first frame, frame count, first / last number, pattern).
    let mut seqs: Vec<((String, String), PathBuf, usize, u64, u64, PathBuf)> = Vec::new();
    for p in &entries {
        let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname.starts_with('.') { continue; }
        if p.is_dir() {
            if fname.eq_ignore_ascii_case("ascmhl") || skip.is_some_and(|s| s == p.as_path())
                || CAMERA_PROXY_DIRS.iter().any(|d| fname.eq_ignore_ascii_case(d)) { continue; }
            walk(root, p, skip, out);
            continue;
        }
        let ext = ext_of(p);
        let stem = p.file_stem().and_then(|n| n.to_str()).unwrap_or("");
        if SEQ_EXTS.contains(&ext.as_str()) {
            let (head, numbered) = split_frame(stem);
            let key = (if numbered { head.to_string() } else { stem.to_string() }, ext.clone());
            let digits = stem.bytes().rev().take_while(|b| b.is_ascii_digit()).count();
            let n: u64 = stem[stem.len() - digits..].parse().unwrap_or(0);
            let ext_raw = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            let pattern = p.with_file_name(format!("{}%0{}d.{}", &stem[..stem.len() - digits], digits, ext_raw));
            match seqs.iter_mut().find(|s| s.0 == key) {
                Some(s) => { s.2 += 1; s.3 = s.3.min(n); s.4 = s.4.max(n); }
                None => seqs.push((key, p.clone(), 1, n, n, pattern)),
            }
        } else if crate::metadata::VIDEO_EXTS.contains(&ext.as_str()) {
            let mut name = stem.to_string();
            if ext == "r3d" {
                // A001_C001_0101AB_001.R3D, _002.R3D… : one clip.
                if let Some((head, part)) = stem.rsplit_once('_') {
                    if part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit()) {
                        if part != "001" { continue; }
                        name = head.to_string();
                    }
                }
            }
            out.push(Clip { file: p.clone(), rel: rel.clone(), name, seq: None });
        }
    }
    for ((head, ext), first, count, lo, hi, pattern) in seqs {
        // A lone TIFF is a still, not a clip.
        if count < 2 && (ext == "tif" || ext == "tiff") { continue; }
        let name = if head.is_empty() {
            dir.file_name().and_then(|n| n.to_str()).unwrap_or("clip").to_string()
        } else { head };
        let seq = (count > 1).then_some((pattern, lo, hi));
        out.push(Clip { file: first, rel: rel.clone(), name, seq });
    }
}

/// What a send would take from `media`, and what it leaves out (with why):
/// the window shows it before the copy (on the job's source) and after.
pub fn media_preview(media: &Path, skip: Option<&Path>) -> Value {
    let clips = media_clips(media, skip);
    // Every file a clip stands for: its file, a sequence's frames, a RED clip's spans.
    let covers = |f: &Path| clips.iter().any(|c| {
        if c.file == f { return true; }
        if c.file.parent() != f.parent() || ext_of(&c.file) != ext_of(f) { return false; }
        let (a, b) = (c.file.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
                      f.file_stem().and_then(|s| s.to_str()).unwrap_or(""));
        if c.seq.is_some() { return split_frame(a).0 == split_frame(b).0; }
        ext_of(f) == "r3d" && a.rsplit_once('_').map(|x| x.0) == b.rsplit_once('_').map(|x| x.0)
    });
    let main_ext = clips.first().map(|c| ext_of(&c.file)).unwrap_or_default();
    let mut excluded: Vec<(String, Vec<String>)> = Vec::new();
    let mut add = |why: String, rel: String| match excluded.iter_mut().find(|e| e.0 == why) {
        Some(e) => e.1.push(rel),
        None => excluded.push((why, vec![rel])),
    };
    fn files(dir: &Path, skip: Option<&Path>, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        v.sort();
        for p in v {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || name.eq_ignore_ascii_case("ascmhl") || skip.is_some_and(|s| s == p.as_path()) { continue; }
            if p.is_dir() { files(&p, skip, out) } else { out.push(p) }
        }
    }
    let mut all = Vec::new();
    files(media, skip, &mut all);
    for f in &all {
        if covers(f) { continue; }
        let rel = f.strip_prefix(media).unwrap_or(f).to_string_lossy().replace('\\', "/");
        let in_proxy_dir = Path::new(&rel).parent().is_some_and(|d| d.components().any(|c|
            CAMERA_PROXY_DIRS.iter().any(|x| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(x))));
        let ext = ext_of(f);
        let why = if in_proxy_dir {
            "camera proxies / thumbnails folder".to_string()
        } else if crate::metadata::VIDEO_EXTS.contains(&ext.as_str()) || SEQ_EXTS.contains(&ext.as_str()) {
            format!("other kind of video (.{}), the card's is .{}", ext, main_ext)
        } else {
            format!("not a video file (.{})", if ext.is_empty() { "?" } else { &ext })
        };
        add(why, rel);
    }
    json!({
        "included": clips.iter().map(|c| json!({
            "name": c.name, "rel": c.rel.to_string_lossy().replace('\\', "/"),
            "frames": c.seq.as_ref().map(|s| s.2 - s.1 + 1),
        })).collect::<Vec<_>>(),
        "kind": main_ext,
        "excluded": excluded.iter().map(|(why, f)| json!({ "why": why, "files": f })).collect::<Vec<_>>(),
    })
}

/// The files a Resolve import takes: plain files, and sequences as
/// {FilePath: printf pattern, StartIndex, EndIndex}.
pub fn import_items(media: &Path, skip: Option<&Path>) -> Vec<Value> {
    media_clips(media, skip).into_iter().map(|c| match c.seq {
        Some((pattern, lo, hi)) => json!({ "FilePath": pattern.to_string_lossy(), "StartIndex": lo, "EndIndex": hi }),
        None => json!(c.file.to_string_lossy()),
    }).collect()
}

/// The proxy root: absolute, or relative to the media folder ("Proxy").
pub fn proxy_folder(media: &Path, folder: &str) -> PathBuf {
    let f = folder.trim();
    let f = if f.is_empty() { "Proxy" } else { f };
    let p = Path::new(f);
    if p.is_absolute() { p.to_path_buf() } else { media.join(p) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: &Path) { std::fs::create_dir_all(p.parent().unwrap()).unwrap(); std::fs::write(p, b"x").unwrap(); }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bartleby-cards-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn clips_of_a_card() {
        let m = tmp("clips");
        for f in ["CLIP/C0001.MP4", "CLIP/C0001M01.XML", "CLIP/C0002.MP4",
                  "R/A001_C002_0101AB.RDC/A001_C002_0101AB_001.R3D", "R/A001_C002_0101AB.RDC/A001_C002_0101AB_002.R3D",
                  "A/A001C003/A001C003.0000001.ari", "A/A001C003/A001C003.0000002.ari",
                  "still.tif", ".hidden.mov", "ascmhl/0001.mhl", "Proxy/C0001.mov", "sound.wav",
                  "SUB/C0001S03.MP4", "THMBNL/C0001T01.MP4"] {
            touch(&m.join(f));
        }
        // One kind of camera file: the most bytes (here the MP4s, 2 bytes against 1).
        let clips = media_clips(&m, Some(&m.join("Proxy")));
        let got: Vec<(String, String)> = clips.iter()
            .map(|c| (c.rel.to_string_lossy().replace('\\', "/"), c.name.clone())).collect();
        assert_eq!(got, vec![("CLIP".to_string(), "C0001".to_string()), ("CLIP".into(), "C0002".into())]);
        // An ARRIRAW card: the sequence, as one clip.
        let a = tmp("ari");
        for f in ["A001C003/A001C003.0000001.ari", "A001C003/A001C003.0000002.ari", "A001C003/A001C003.0000003.ari", "A001.mov"] {
            touch(&a.join(f));
        }
        let clips = media_clips(&a, None);
        assert_eq!(clips.len(), 1);
        assert!(clips[0].file.ends_with("A001C003.0000001.ari"));
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&m);
    }

    #[test]
    fn preview_of_a_sony_card() {
        let m = tmp("preview");
        for f in ["PRIVATE/XDROOT/Clip/Clip0029.MXF", "PRIVATE/XDROOT/Clip/Clip0030.MXF",
                  "PRIVATE/XDROOT/Clip/Clip0029M01.XML", "PRIVATE/XDROOT/Thmbnl/Clip0029T01.JPG",
                  "PRIVATE/XDROOT/Sub/Clip0029S03.MP4", "PRIVATE/XDROOT/MEDIAPRO.XML", "PRIVATE/M4ROOT/CLIP/C0001.MP4",
                  "Proxy/Clip0029.mov"] {
            touch(&m.join(f));
        }
        let p = media_preview(&m, Some(&m.join("Proxy")));
        let names: Vec<&str> = p["included"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["Clip0029", "Clip0030"]);
        assert_eq!(p["kind"], "mxf");
        let why: Vec<(String, usize)> = p["excluded"].as_array().unwrap().iter()
            .map(|e| (e["why"].as_str().unwrap().to_string(), e["files"].as_array().unwrap().len())).collect();
        assert!(why.contains(&("camera proxies / thumbnails folder".into(), 2)), "{:?}", why);
        assert!(why.contains(&("not a video file (.xml)".into(), 2)), "{:?}", why);
        assert!(why.contains(&("other kind of video (.mp4), the card's is .mxf".into(), 1)), "{:?}", why);
        // Resolve imports these files only; a sequence as a pattern.
        assert_eq!(import_items(&m, Some(&m.join("Proxy"))).len(), 2);
        let a = tmp("seq");
        for f in ["A001C003/A001C003.0000100.ari", "A001C003/A001C003.0000101.ari", "A001C003/A001C003.0000102.ari"] {
            touch(&a.join(f));
        }
        let items = import_items(&a, None);
        assert_eq!(items[0]["StartIndex"], 100);
        assert_eq!(items[0]["EndIndex"], 102);
        assert!(items[0]["FilePath"].as_str().unwrap().ends_with("A001C003.%07d.ari"));
        assert!(media_preview(&a, None)["excluded"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&m);
        let _ = std::fs::remove_dir_all(&a);
    }
}
