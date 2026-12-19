//! Non-blocking crates.io update check with a 24-hour local cache.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::kernel_build::default_hubris_cache_dir;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const SPARSE_INDEX_URL: &str = "https://index.crates.io/ca/rg/cargo-hubris-monolith";
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const CACHE_FILE_NAME: &str = "version-check.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VersionCache {
    checked_at: u64,
    latest: String,
}

#[derive(Deserialize)]
struct SparseIndexEntry {
    vers: String,
    #[serde(default)]
    yanked: bool,
}

pub enum UpdateCheck {
    Disabled,
    Ready(Option<String>),
    Pending(Receiver<Option<String>>),
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn parse_stable_semver(v: &str) -> Option<(u64, u64, u64)> {
    // Skip pre-release / build metadata versions (e.g. `0.2.0-alpha.1`)
    if v.contains('-') || v.contains('+') {
        return None;
    }
    let mut parts = v.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_stable_semver(latest), parse_stable_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn latest_from_sparse_index(body: &str) -> Option<String> {
    let mut best: Option<((u64, u64, u64), String)> = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<SparseIndexEntry>(trimmed) else {
            continue;
        };
        if entry.yanked {
            continue;
        }
        let Some(parsed) = parse_stable_semver(&entry.vers) else {
            continue;
        };
        if best.as_ref().is_none_or(|(b, _)| parsed > *b) {
            best = Some((parsed, entry.vers));
        }
    }
    best.map(|(_, s)| s)
}

fn is_disabled_by_env() -> bool {
    if let Ok(v) = std::env::var("HUBRIS_MONOLITH_NO_UPDATE_CHECK") {
        let lower = v.trim().to_ascii_lowercase();
        if !lower.is_empty() && lower != "0" && lower != "false" {
            return true;
        }
    }
    if let Ok(ci) = std::env::var("CI") {
        let lower = ci.trim().to_ascii_lowercase();
        if !lower.is_empty() && lower != "0" && lower != "false" {
            return true;
        }
    }
    false
}

fn load_fresh_cache(cache_path: &Path, now_secs: u64) -> Option<String> {
    let raw = std::fs::read_to_string(cache_path).ok()?;
    let cached: VersionCache = serde_json::from_str(&raw).ok()?;
    if now_secs.saturating_sub(cached.checked_at) < CACHE_TTL_SECS {
        Some(cached.latest)
    } else {
        None
    }
}

fn save_cache(cache_path: &Path, latest: &str, now_secs: u64) {
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let cache = VersionCache {
        checked_at: now_secs,
        latest: latest.to_string(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&cache) {
        let _ = std::fs::write(cache_path, json);
    }
}

fn fetch_latest_version() -> Option<String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(3)))
        .user_agent(format!("cargo-hubris-monolith/{CURRENT_VERSION}"))
        .build();
    let agent: ureq::Agent = config.into();
    let mut resp = agent.get(SPARSE_INDEX_URL).call().ok()?;
    let body = resp.body_mut().read_to_string().ok()?;
    latest_from_sparse_index(&body)
}

/// Starts a background version check (or reads a fresh cached result).
/// Never fails or blocks the caller on startup.
pub fn start(offline: bool) -> UpdateCheck {
    if offline || is_disabled_by_env() {
        return UpdateCheck::Disabled;
    }

    let cache_path: PathBuf = default_hubris_cache_dir().join(CACHE_FILE_NAME);
    let now = unix_now_secs();
    if let Some(cached_latest) = load_fresh_cache(&cache_path, now) {
        return UpdateCheck::Ready(Some(cached_latest));
    }

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let latest = fetch_latest_version();
        if let Some(ref v) = latest {
            save_cache(&cache_path, v, unix_now_secs());
        }
        let _ = tx.send(latest);
    });
    UpdateCheck::Pending(rx)
}

impl UpdateCheck {
    /// Checks for a completed update result (waiting briefly if still in flight)
    /// and prints an upgrade notice to stderr if a newer release is on crates.io.
    pub fn finish_and_notify(self) {
        let latest = match self {
            UpdateCheck::Disabled => None,
            UpdateCheck::Ready(v) => v,
            UpdateCheck::Pending(rx) => rx
                .recv_timeout(Duration::from_millis(150))
                .ok()
                .flatten(),
        };

        if let Some(latest) = latest {
            if is_newer(&latest, CURRENT_VERSION) {
                eprintln!(
                    "\nnotice: a new version of cargo-hubris-monolith is available ({CURRENT_VERSION} -> {latest})\n  run `cargo install cargo-hubris-monolith` to upgrade"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_stable_semvers_correctly() {
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("1.0.0", "0.9.9"));

        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("0.2.0-alpha.1", "0.1.0"));
        assert!(!is_newer("not-a-version", "0.1.0"));
    }

    #[test]
    fn parses_sparse_index_skipping_yanked_and_prereleases() {
        let body = r#"
{"name":"cargo-hubris-monolith","vers":"0.1.0","yanked":false}
{"name":"cargo-hubris-monolith","vers":"0.1.2","yanked":false}
{"name":"cargo-hubris-monolith","vers":"0.1.3","yanked":true}
{"name":"cargo-hubris-monolith","vers":"0.2.0-rc.1","yanked":false}
{"name":"cargo-hubris-monolith","vers":"0.1.1","yanked":false}
"#;
        assert_eq!(latest_from_sparse_index(body).as_deref(), Some("0.1.2"));
    }

    #[test]
    fn respects_cache_ttl() {
        let tmp = std::env::temp_dir().join(format!(
            "hubris-monolith-update-test-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);

        save_cache(&tmp, "0.1.5", 1_000_000);
        assert_eq!(
            load_fresh_cache(&tmp, 1_000_000 + 3600).as_deref(),
            Some("0.1.5")
        );
        assert_eq!(
            load_fresh_cache(&tmp, 1_000_000 + CACHE_TTL_SECS),
            None
        );

        let _ = std::fs::remove_file(&tmp);
    }
}
