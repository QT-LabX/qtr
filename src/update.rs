use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli::CliArgs;
use crate::error::{RunnerError, StopKind};
use crate::platform::{config_base_dir, open_private_write, set_private_dir_permissions};
use crate::sanitize::sanitize_and_truncate;
use crate::ui::{Tone, Ui};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_API_URL: &str = "https://api.github.com/repos/QT-LabX/qtr/releases/latest";
pub const RELEASES_PAGE_URL: &str = "https://github.com/QT-LabX/qtr/releases";
pub const REPO_GIT_URL: &str = "https://github.com/QT-LabX/qtr.git";
pub const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const MAX_API_BYTES: usize = 256 * 1024;
const CACHE_FILE_NAME: &str = "update-check.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCache {
    pub checked_epoch_secs: u64,
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
    pub release_name: Option<String>,
    pub asset_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub url: String,
    pub name: String,
    pub published_at: Option<String>,
    pub notes_snippet: String,
    pub asset_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpdateCheckResult {
    pub current: String,
    pub latest_tag: Option<String>,
    pub release_url: String,
    pub asset_url: Option<String>,
    pub update_available: bool,
    pub notes_snippet: Option<String>,
}

/// Returns true when background update checks should be skipped (user opt-out or CI).
pub fn update_check_disabled() -> bool {
    let env_truthy = |key: &str| {
        std::env::var(key)
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false)
    };
    env_truthy("QTR_NO_UPDATE_CHECK") || env_truthy("CI")
}

/// Location of the per-user update-check cache (`~/.config/qtr/update-check.json` on Unix,
/// `%APPDATA%\qtr\update-check.json` on Windows). Never written inside target repositories.
pub fn default_cache_dir() -> Option<PathBuf> {
    config_base_dir().map(|base| base.join("qtr"))
}

pub fn load_cache(cache_dir: &Path) -> Option<UpdateCache> {
    let raw = fs::read_to_string(cache_dir.join(CACHE_FILE_NAME)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_cache(cache_dir: &Path, cache: &UpdateCache) -> Result<(), RunnerError> {
    fs::create_dir_all(cache_dir).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("create update cache dir {}: {e}", cache_dir.display()),
        )
    })?;
    set_private_dir_permissions(cache_dir);
    let path = cache_dir.join(CACHE_FILE_NAME);
    let tmp = cache_dir.join(format!(".{CACHE_FILE_NAME}.tmp.{}", std::process::id()));
    let json = serde_json::to_string_pretty(cache)
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("serialize update cache: {e}")))?;
    let mut file = open_private_write(&tmp, true)
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("open update cache tmp: {e}")))?;
    file.write_all(json.as_bytes())
        .map_err(|e| RunnerError::new(StopKind::IoError, format!("write update cache tmp: {e}")))?;
    let _ = file.sync_all();
    drop(file);
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        RunnerError::new(
            StopKind::IoError,
            format!("commit update cache {}: {e}", path.display()),
        )
    })?;
    Ok(())
}

/// Parses `v1.2.3`, `1.2.3`, or `v1.2.3-beta.1` into `(major, minor, patch)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = stripped.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns true strictly when `latest` parses as a higher `(major, minor, patch)` than `current`.
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn cache_is_fresh(cache: &UpdateCache, now_secs: u64, ttl_secs: u64) -> bool {
    now_secs >= cache.checked_epoch_secs && (now_secs - cache.checked_epoch_secs) < ttl_secs
}

fn result_from_cache(cache: &UpdateCache) -> UpdateCheckResult {
    let latest = cache.latest_version.clone();
    let update_available = latest
        .as_deref()
        .is_some_and(|v| is_newer_version(v, CURRENT_VERSION));
    UpdateCheckResult {
        current: CURRENT_VERSION.to_string(),
        latest_tag: latest.map(|v| format!("v{}", v.trim_start_matches('v'))),
        release_url: cache
            .release_url
            .clone()
            .unwrap_or_else(|| RELEASES_PAGE_URL.to_string()),
        asset_url: cache.asset_url.clone(),
        update_available,
        notes_snippet: None,
    }
}

/// Instant non-network lookup: returns a cached result only if it is within `CACHE_TTL_SECS`.
pub fn check_cached_only(cache_dir: &Path) -> Option<UpdateCheckResult> {
    if update_check_disabled() {
        return None;
    }
    let cache = load_cache(cache_dir)?;
    if !cache_is_fresh(&cache, now_epoch_secs(), CACHE_TTL_SECS) {
        return None;
    }
    Some(result_from_cache(&cache))
}

/// Background-safe update check: reads 24h cache first, otherwise performs a quiet 2s HTTPS GET.
/// Returns `None` on opt-out, offline, timeout, or before the first GitHub Release exists.
pub fn check_background_cached(cache_dir: &Path) -> Option<UpdateCheckResult> {
    if let Some(cached) = check_cached_only(cache_dir) {
        return Some(cached);
    }
    if update_check_disabled() {
        return None;
    }
    match fetch_latest_release(2) {
        Ok(rel) => {
            let cache = UpdateCache {
                checked_epoch_secs: now_epoch_secs(),
                latest_version: Some(rel.version.clone()),
                release_url: Some(rel.url.clone()),
                release_name: Some(rel.name.clone()),
                asset_url: rel.asset_url.clone(),
            };
            let _ = save_cache(cache_dir, &cache);
            let update_available = is_newer_version(&rel.version, CURRENT_VERSION);
            Some(UpdateCheckResult {
                current: CURRENT_VERSION.to_string(),
                latest_tag: Some(rel.tag),
                release_url: rel.url,
                asset_url: rel.asset_url,
                update_available,
                notes_snippet: Some(rel.notes_snippet),
            })
        }
        Err(_) => None,
    }
}

/// Explicit live check triggered by `/update` or `qtr update`.
/// Bypasses cache TTL so the user always sees the latest published GitHub Release.
pub fn check_for_update_live(cache_dir: Option<&Path>) -> Result<UpdateCheckResult, RunnerError> {
    let rel = fetch_latest_release(6)?;
    if let Some(dir) = cache_dir {
        let cache = UpdateCache {
            checked_epoch_secs: now_epoch_secs(),
            latest_version: Some(rel.version.clone()),
            release_url: Some(rel.url.clone()),
            release_name: Some(rel.name.clone()),
            asset_url: rel.asset_url.clone(),
        };
        let _ = save_cache(dir, &cache);
    }
    let update_available = is_newer_version(&rel.version, CURRENT_VERSION);
    Ok(UpdateCheckResult {
        current: CURRENT_VERSION.to_string(),
        latest_tag: Some(rel.tag),
        release_url: rel.url,
        asset_url: rel.asset_url,
        update_available,
        notes_snippet: Some(rel.notes_snippet),
    })
}

/// Queries the public GitHub Releases API via `curl` argv array (strict HTTPS, zero shell).
pub fn fetch_latest_release(timeout_secs: u64) -> Result<ReleaseInfo, RunnerError> {
    let timeout = timeout_secs.clamp(1, 15).to_string();
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            &timeout,
            "--proto",
            "=https",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: qtr",
            RELEASES_API_URL,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            RunnerError::new(
                StopKind::IoError,
                format!("failed to run curl for update check: {e}"),
            )
        })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let detail = sanitize_and_truncate(err.trim(), 160);
        if detail.contains("404") {
            return Err(RunnerError::new(
                StopKind::IoError,
                "no published GitHub Releases yet for QT-LabX/qtr",
            ));
        }
        return Err(RunnerError::new(
            StopKind::IoError,
            format!("could not check GitHub Releases: {detail}"),
        ));
    }
    if out.stdout.len() > MAX_API_BYTES {
        return Err(RunnerError::new(
            StopKind::IoError,
            "GitHub Releases response exceeded size cap",
        ));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    parse_latest_release_json(&body, current_asset_keywords())
}

fn current_asset_keywords() -> &'static [&'static str] {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        &["linux", "x86_64"]
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        &["apple-darwin", "aarch64"]
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        &["apple-darwin", "x86_64"]
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        &["windows", "x86_64"]
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        &[]
    }
}

pub fn parse_latest_release_json(
    raw: &str,
    asset_keywords: &[&str],
) -> Result<ReleaseInfo, RunnerError> {
    let val: Value = serde_json::from_str(raw).map_err(|e| {
        RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("invalid GitHub Releases JSON: {e}"),
        )
    })?;
    let tag = val
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RunnerError::new(
                StopKind::InvalidModelOutput,
                "GitHub Releases response missing tag_name",
            )
        })?
        .to_string();
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if parse_semver(&version).is_none() {
        return Err(RunnerError::new(
            StopKind::InvalidModelOutput,
            format!("unrecognized release tag format: {tag}"),
        ));
    }
    let url = val
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://"))
        .unwrap_or(RELEASES_PAGE_URL)
        .to_string();
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&tag)
        .to_string();
    let published_at = val
        .get("published_at")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    let body = val.get("body").and_then(Value::as_str).unwrap_or("");
    let notes_snippet = sanitize_and_truncate(
        body.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(3)
            .collect::<Vec<_>>()
            .join(" · ")
            .trim(),
        220,
    );

    let asset_url = if asset_keywords.is_empty() {
        None
    } else {
        val.get("assets").and_then(Value::as_array).and_then(|arr| {
            arr.iter().find_map(|item| {
                let asset_name = item
                    .get("name")
                    .and_then(Value::as_str)?
                    .to_ascii_lowercase();
                if asset_name.ends_with(".sha256") || asset_name.contains("checksum") {
                    return None;
                }
                let matched = asset_keywords
                    .iter()
                    .all(|kw| asset_name.contains(&kw.to_ascii_lowercase()));
                if matched {
                    item.get("browser_download_url")
                        .and_then(Value::as_str)
                        .filter(|u| u.starts_with("https://"))
                        .map(ToString::to_string)
                } else {
                    None
                }
            })
        })
    };

    Ok(ReleaseInfo {
        version,
        tag,
        url,
        name: sanitize_and_truncate(&name, 80),
        published_at,
        notes_snippet,
        asset_url,
    })
}

/// Prints the calm one-line update notice under the startup hero card.
pub fn print_update_banner(res: &UpdateCheckResult, ui: Ui) {
    if !res.update_available {
        return;
    }
    let Some(latest) = res.latest_tag.as_deref() else {
        return;
    };
    println!(
        "  {} {}  {}",
        ui.amber("↑"),
        ui.white(&format!(
            "Update available: v{} → {latest}",
            res.current.trim_start_matches('v')
        )),
        ui.dim(&format!("run /update or {}", res.release_url))
    );
}

/// Prints a detailed update check card with safe copy-paste commands (never auto-replaces binary).
pub fn print_update_card(res: &UpdateCheckResult, ui: Ui) {
    let mut lines = vec![format!("Current version:  v{}", res.current)];
    if let Some(ref latest) = res.latest_tag {
        lines.push(format!("Latest release:   {latest}"));
    }
    lines.push(format!("Releases page:    {}", res.release_url));
    if let Some(ref notes) = res.notes_snippet
        && !notes.is_empty()
    {
        lines.push(format!("Notes:            {notes}"));
    }

    if res.update_available {
        let tag = res.latest_tag.as_deref().unwrap_or("latest");
        lines.push(String::new());
        if let Some(ref asset) = res.asset_url {
            lines.push(format!("Download binary:  {asset}"));
            lines.push(
                "Verify checksum:  compare with SHA256SUMS.txt on the release page.".to_string(),
            );
        }
        lines.push(format!(
            "Via Cargo (git):  cargo install --git {REPO_GIT_URL} --tag {tag} --force"
        ));
        lines.push("From local repo:  git pull && cargo build --release".to_string());
        lines.push(
            "Note:             QTR never auto-overwrites its binary without you.".to_string(),
        );
        ui.notice_card("UPDATE AVAILABLE", &lines, Tone::Warn);
    } else {
        lines.push("Status:           You are up to date.".to_string());
        ui.notice_card("QTR VERSION & UPDATES", &lines, Tone::Ok);
    }
}

/// Entry point for headless `qtr update` and interactive `/update`.
pub fn run_update_command(_args: &CliArgs, ui: Ui) -> Result<(), RunnerError> {
    let cache_dir = default_cache_dir();
    match check_for_update_live(cache_dir.as_deref()) {
        Ok(res) => {
            print_update_card(&res, ui);
            Ok(())
        }
        Err(e) => {
            let lines = vec![
                format!("Current version:  v{CURRENT_VERSION}"),
                format!("Releases page:    {RELEASES_PAGE_URL}"),
                format!("Check status:     {}", e.message),
                "Opt out banner:   set QTR_NO_UPDATE_CHECK=1".to_string(),
                "From local repo:  git pull && cargo build --release".to_string(),
            ];
            ui.notice_card("QTR VERSION & UPDATES", &lines, Tone::Info);
            Ok(())
        }
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_semver_safely() {
        assert_eq!(parse_semver("v0.5.0"), Some((0, 5, 0)));
        assert_eq!(parse_semver("1.2.3-rc.1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("bad-tag"), None);
        assert!(is_newer_version("v0.6.0", "0.5.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("v0.5.0", "0.5.0"));
        assert!(!is_newer_version("v0.4.9", "0.5.0"));
        assert!(!is_newer_version("nightly", "0.5.0"));
    }

    #[test]
    fn parses_github_latest_release_json_and_picks_matching_asset() {
        let sample = r#"{
            "tag_name": "v0.7.0",
            "name": "QTR v0.7.0 — Release",
            "html_url": "https://github.com/QT-LabX/qtr/releases/tag/v0.7.0",
            "published_at": "2026-12-20T12:00:00Z",
            "body": "Faster startup\nCross-platform fixes\nNew skill routing\nExtra line",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/QT-LabX/qtr/releases/download/v0.7.0/SHA256SUMS.txt"
                },
                {
                    "name": "qtr-v0.7.0-x86_64-unknown-linux-gnu.tar.gz",
                    "browser_download_url": "https://github.com/QT-LabX/qtr/releases/download/v0.7.0/qtr-v0.7.0-x86_64-unknown-linux-gnu.tar.gz"
                },
                {
                    "name": "qtr-v0.7.0-x86_64-pc-windows-msvc.zip",
                    "browser_download_url": "https://github.com/QT-LabX/qtr/releases/download/v0.7.0/qtr-v0.7.0-x86_64-pc-windows-msvc.zip"
                }
            ]
        }"#;

        let rel = parse_latest_release_json(sample, &["linux", "x86_64"]).unwrap();
        assert_eq!(rel.version, "0.7.0");
        assert_eq!(rel.tag, "v0.7.0");
        assert!(
            rel.asset_url
                .as_deref()
                .unwrap()
                .ends_with("x86_64-unknown-linux-gnu.tar.gz")
        );
        assert!(rel.notes_snippet.contains("Faster startup"));
    }

    #[test]
    fn cache_round_trips_and_respects_ttl() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-update-cache-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let fresh = UpdateCache {
            checked_epoch_secs: now_epoch_secs(),
            latest_version: Some("9.9.9".to_string()),
            release_url: Some(RELEASES_PAGE_URL.to_string()),
            release_name: Some("v9.9.9".to_string()),
            asset_url: None,
        };
        save_cache(&dir, &fresh).unwrap();
        let loaded = load_cache(&dir).unwrap();
        assert!(cache_is_fresh(&loaded, now_epoch_secs(), CACHE_TTL_SECS));
        assert!(!cache_is_fresh(
            &loaded,
            now_epoch_secs() + CACHE_TTL_SECS + 10,
            CACHE_TTL_SECS
        ));
        let res = result_from_cache(&loaded);
        assert!(res.update_available);
        assert_eq!(res.latest_tag.as_deref(), Some("v9.9.9"));
        let _ = fs::remove_dir_all(&dir);
    }
}
