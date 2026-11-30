//! Update check: asks GitHub for the latest published release and compares it
//! with the running version. Notification only — nothing is downloaded.
//!
//! `/releases/latest` returns the newest release that is neither a draft nor a
//! pre-release, so the drafts created by the release workflow stay invisible
//! until they are published, and the sidecar release (`latest=false`) is never
//! returned.

use serde::Serialize;
use std::time::Duration;

const API_URL: &str = "https://api.github.com/repos/colorgrain/Bartleby/releases/latest";
const RELEASES_URL: &str = "https://github.com/colorgrain/Bartleby/releases/";

/// A newer release than the running one.
#[derive(Serialize)]
pub struct UpdateInfo {
    /// Version without the leading `v`, e.g. `0.1.0-13`.
    pub version: String,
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
    let tag = json["tag_name"].as_str().ok_or("no tag_name in the answer")?;
    let latest = tag.trim_start_matches('v');
    if !is_newer(latest, current) {
        return Ok(None);
    }
    // Only a link inside the project's releases is opened.
    let url = json["html_url"].as_str()
        .filter(|u| u.starts_with(RELEASES_URL))
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}tag/{}", RELEASES_URL, tag));
    Ok(Some(UpdateInfo { version: latest.to_string(), url }))
}

/// Splits `0.1.0-12` into `([0, 1, 0], 12)`. The number after the dash is a
/// build number, not a semver pre-release: `0.1.0-12` comes after `0.1.0-9`,
/// and a version without one counts as build 0. `None` if not of that form.
fn parse(v: &str) -> Option<(Vec<u64>, u64)> {
    let (base, build) = match v.split_once('-') {
        Some((b, n)) => (b, n.parse().ok()?),
        None => (v, 0),
    };
    let nums = base.split('.').map(|p| p.parse().ok()).collect::<Option<Vec<u64>>>()?;
    if nums.is_empty() { return None; }
    Some((nums, build))
}

/// True if `latest` is a strictly later version than `current`. A version that
/// cannot be parsed is never newer (no notification rather than a wrong one).
fn is_newer(latest: &str, current: &str) -> bool {
    match (parse(latest), parse(current)) {
        (Some((lb, ln)), Some((cb, cn))) => {
            let len = lb.len().max(cb.len());
            let pad = |v: &Vec<u64>| { let mut v = v.clone(); v.resize(len, 0); v };
            (pad(&lb), ln) > (pad(&cb), cn)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn build_numbers_compare_as_numbers() {
        assert!(is_newer("0.1.0-13", "0.1.0-12"));
        assert!(is_newer("0.1.0-12", "0.1.0-9"));   // text order would say no
        assert!(!is_newer("0.1.0-9", "0.1.0-12"));
        assert!(!is_newer("0.1.0-12", "0.1.0-12"));
    }

    #[test]
    fn base_version_first() {
        assert!(is_newer("0.2.0-1", "0.1.0-40"));
        assert!(is_newer("1.0.0", "0.1.0-12"));
        assert!(!is_newer("0.1.0-99", "0.2.0-1"));
        assert!(is_newer("0.1.1", "0.1"));
    }

    #[test]
    fn unparsable_is_never_newer() {
        assert!(!is_newer("nightly", "0.1.0-12"));
        assert!(!is_newer("0.1.0-rc1", "0.1.0-12"));
        assert!(!is_newer("0.1.0-13", "dev"));
    }

    /// Network: `cargo test update_check_live -- --ignored`.
    #[test]
    #[ignore]
    fn update_check_live() {
        let u = super::check("0.1.0-1").expect("request").expect("a newer release");
        println!("{} {}", u.version, u.url);
        assert!(super::check("99.0.0").expect("request").is_none());
    }
}
