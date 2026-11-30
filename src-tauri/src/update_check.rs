//! Update check: asks GitHub for the newest release and compares it with the
//! running version. Notification only — nothing is downloaded.
//!
//! ### Version scheme (semver)
//! A dash marks a pre-release: `0.1.0-12` is the 12th beta before 0.1.0,
//! `1.0.1-2` the 2nd release candidate before 1.0.1. Order:
//! `0.1.0-9 < 0.1.0-12 < 1.0.0 < 1.0.1-1 < 1.0.1-2 < 1.0.1`.
//! (Pre-release numbers are compared as numbers, so `-12` comes after `-9`.)
//!
//! ### Who is told about what
//! - Running a stable version (no dash): only stable releases are announced, so
//!   release candidates never reach regular users.
//! - Running a pre-release (beta or candidate): pre-releases are announced too,
//!   then the final version.
//!
//! The list comes from `/releases` (unauthenticated: never includes drafts, so
//! a draft from the release workflow is announced only once published). Tags
//! that are not of the form `X.Y.Z` or `X.Y.Z-N` are skipped: the sidecar
//! release, and the old `v0.1.0-beta.1`, which semver would place after
//! `0.1.0-12` (a word ranks above a number).

use semver::Version;
use serde::Serialize;
use std::time::Duration;

const API_URL: &str = "https://api.github.com/repos/colorgrain/Bartleby/releases?per_page=30";
const RELEASES_URL: &str = "https://github.com/colorgrain/Bartleby/releases/";

/// A newer release than the running one.
#[derive(Serialize)]
pub struct UpdateInfo {
    /// Version without the leading `v`, e.g. `1.0.1` or `1.0.1-2`.
    pub version: String,
    /// True for a beta / release candidate (version with a dash).
    pub prerelease: bool,
    /// Release page on GitHub (lists the installers of every platform).
    pub url: String,
}

/// `Ok(Some(..))` when GitHub has a newer release, `Ok(None)` when the running
/// version is the latest (or newer, e.g. a dev build). Errors (offline, rate
/// limit, unexpected answer) are returned as text and only logged by the caller.
pub fn check(current: &str) -> Result<Option<UpdateInfo>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .build()
        .into();
    let body = agent
        .get(API_URL)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", &format!("Bartleby/{}", current))
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    let json: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let list = json.as_array().ok_or("unexpected answer from GitHub")?;
    let tags = list.iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(false))
        .filter_map(|r| r["tag_name"].as_str());
    let current = Version::parse(current).map_err(|e| format!("version {}: {}", current, e))?;
    Ok(newest(&current, tags).map(|(tag, v)| UpdateInfo {
        version: v.to_string(),
        prerelease: !v.pre.is_empty(),
        url: format!("{}tag/{}", RELEASES_URL, tag),
    }))
}

/// The newest of `tags` (`v1.0.1`, `v1.0.1-2`…) that is later than `current`
/// and may be offered to it: a stable version only gets stable releases.
fn newest<'a>(current: &Version, tags: impl Iterator<Item = &'a str>) -> Option<(&'a str, Version)> {
    let wants_pre = !current.pre.is_empty();
    tags.filter_map(|t| Version::parse(t.trim_start_matches('v')).ok().map(|v| (t, v)))
        .filter(|(_, v)| v.build.is_empty()
            && (v.pre.is_empty() || v.pre.as_str().bytes().all(|b| b.is_ascii_digit())))
        .filter(|(_, v)| wants_pre || v.pre.is_empty())
        .filter(|(_, v)| v > current)
        .max_by(|a, b| a.1.cmp(&b.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(current: &str, tags: &[&str]) -> Option<String> {
        newest(&Version::parse(current).unwrap(), tags.iter().copied()).map(|(_, v)| v.to_string())
    }

    #[test]
    fn version_order() {
        let order = ["0.1.0-9", "0.1.0-12", "1.0.0", "1.0.1-1", "1.0.1-2", "1.0.1-10", "1.0.1", "1.1.0"];
        for w in order.windows(2) {
            assert!(Version::parse(w[0]).unwrap() < Version::parse(w[1]).unwrap(), "{} < {}", w[0], w[1]);
        }
    }

    #[test]
    fn betas_get_betas_then_stable() {
        assert_eq!(offer("0.1.0-12", &["v0.1.0-13", "v0.1.0-12"]).as_deref(), Some("0.1.0-13"));
        assert_eq!(offer("0.1.0-12", &["v1.0.0", "v0.1.0-13"]).as_deref(), Some("1.0.0"));
        assert_eq!(offer("0.1.0-12", &["v0.1.0-12", "v0.1.0-9"]), None);
    }

    #[test]
    fn candidates_get_candidates_then_stable() {
        assert_eq!(offer("1.0.1-1", &["v1.0.1-2", "v1.0.0"]).as_deref(), Some("1.0.1-2"));
        assert_eq!(offer("1.0.1-2", &["v1.0.1", "v1.0.1-2"]).as_deref(), Some("1.0.1"));
    }

    #[test]
    fn stable_never_gets_candidates() {
        assert_eq!(offer("1.0.0", &["v1.0.1-1", "v1.0.1-2"]), None);
        assert_eq!(offer("1.0.0", &["v1.0.2-1", "v1.0.1"]).as_deref(), Some("1.0.1"));
    }

    #[test]
    fn non_version_tags_skipped() {
        assert_eq!(offer("0.1.0-12", &["sidecars-ffmpeg-9.0.2-mediainfo-26.10", "nightly",
                                        "binaries-v1", "v0.1.0-beta.1", "v0.1.0-rc.2"]), None);
    }

    /// Network: `cargo test update_check_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn update_check_live() {
        let u = check("0.1.0-1").expect("request").expect("a newer release");
        println!("{} {}", u.version, u.url);
        assert!(!u.version.contains("beta"));
        assert!(check("99.0.0").expect("request").is_none());
    }
}
