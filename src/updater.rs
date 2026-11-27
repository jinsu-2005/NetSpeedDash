use crate::network::winhttp::{https_get_bytes, stream_download_with_progress};
use serde::Deserialize;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub const GITHUB_LATEST_URL: &str =
    "https://api.github.com/repos/jinsu-2005/NetSpeedDash/releases/latest";
pub const UPDATE_CHECK_INTERVAL_SECS: i64 = 7 * 24 * 3600;
pub const MIN_INSTALLER_BYTES: u64 = 1_048_576; // 1 MB minimum sanity check

pub fn is_msstore_build() -> bool {
    cfg!(feature = "msstore")
}

pub fn should_auto_check_updates(auto_enabled: bool, last_check_ts: i64, now_ts: i64) -> bool {
    !is_msstore_build()
        && auto_enabled
        && (last_check_ts <= 0 || now_ts.saturating_sub(last_check_ts) >= UPDATE_CHECK_INTERVAL_SECS)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub html_url: String,
    pub release_notes: String,
    pub installer_url: Option<String>,
    pub installer_name: Option<String>,
    pub installer_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate { current: String },
    UpdateAvailable { current: String, release: ReleaseInfo },
    CheckFailed(String),
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

fn parse_semver(s: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let (core, is_pre) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let mut parts = core.split('.');
    let maj = parts.next()?.parse::<u64>().ok()?;
    let min = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let pat = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((maj, min, pat, !is_pre))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => (l.0, l.1, l.2, l.3) > (c.0, c.1, c.2, c.3),
        _ => false,
    }
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Pure, unit-testable parser for GitHub `/releases/latest` responses.
/// Prefers assets matching `NetSpeedDash-Setup-*.exe`, falling back to any `.exe` asset.
pub fn parse_github_release_json(current: &str, body: &[u8]) -> UpdateCheckResult {
    let parsed: GhRelease = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(_) => {
            return UpdateCheckResult::CheckFailed(
                "Could not read update metadata — try again later".to_string(),
            );
        }
    };

    let clean_ver = parsed
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if !is_newer_version(current, &parsed.tag_name) {
        return UpdateCheckResult::UpToDate {
            current: current.to_string(),
        };
    }

    let preferred_asset = parsed
        .assets
        .iter()
        .find(|a| {
            let l = a.name.to_ascii_lowercase();
            l.starts_with("netspeeddash-setup-") && l.ends_with(".exe")
        })
        .or_else(|| {
            parsed
                .assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
        });

    let html_url = if parsed.html_url.trim().is_empty() {
        "https://github.com/jinsu-2005/NetSpeedDash/releases/latest".to_string()
    } else {
        parsed.html_url.trim().to_string()
    };

    let release = ReleaseInfo {
        tag_name: parsed.tag_name.clone(),
        version: clean_ver,
        html_url,
        release_notes: parsed
            .body
            .lines()
            .take(6)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string(),
        installer_url: preferred_asset.map(|a| a.browser_download_url.clone()),
        installer_name: preferred_asset.map(|a| a.name.clone()),
        installer_size: preferred_asset.and_then(|a| (a.size > 0).then_some(a.size)),
    };

    UpdateCheckResult::UpdateAvailable {
        current: current.to_string(),
        release,
    }
}

/// Validates that a downloaded installer exceeds 1 MB and begins with the Windows PE `MZ` magic.
pub fn validate_pe_installer_bytes(size: u64, header: &[u8]) -> Result<(), String> {
    if size <= MIN_INSTALLER_BYTES {
        return Err("Downloaded installer is incomplete (under 1 MB)".to_string());
    }
    if header.get(..2) != Some(b"MZ") {
        return Err("Downloaded file is not a valid Windows executable".to_string());
    }
    Ok(())
}

pub fn validate_pe_installer_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|_| "Downloaded installer could not be read".to_string())?;
    let mut f = File::open(path).map_err(|_| "Downloaded installer could not be opened".to_string())?;
    let mut magic = [0u8; 2];
    let n = f.read(&mut magic).unwrap_or(0);
    validate_pe_installer_bytes(meta.len(), &magic[..n])
}

pub fn check_latest_release() -> UpdateCheckResult {
    if is_msstore_build() {
        return UpdateCheckResult::UpToDate {
            current: current_version().to_string(),
        };
    }
    let current = current_version().to_string();
    let ua = format!("NetSpeedDash/{current}");
    let headers = "Accept: application/vnd.github+json\r\n";

    let (status, body) = match https_get_bytes(GITHUB_LATEST_URL, &ua, Some(headers), 6000) {
        Ok(res) => res,
        Err(_) => {
            return UpdateCheckResult::CheckFailed("Offline — try again later".to_string());
        }
    };

    match status {
        404 => UpdateCheckResult::CheckFailed("No releases published yet".to_string()),
        403 | 429 => {
            UpdateCheckResult::CheckFailed("GitHub rate limit reached — try again later".to_string())
        }
        200..=299 => parse_github_release_json(&current, &body),
        code => UpdateCheckResult::CheckFailed(format!("Update server unavailable (HTTP {code})")),
    }
}

/// Streams the GitHub release `.exe` into `%TEMP%\NetSpeedDash-Update.exe` (via `.part` temp file),
/// invokes `on_progress(0..=100)` as bytes arrive, and validates PE `MZ` magic + `> 1 MB` size.
pub fn download_installer_with_progress<F>(
    url: &str,
    expected_size: Option<u64>,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u8),
{
    let dst = std::env::temp_dir().join("NetSpeedDash-Update.exe");
    let tmp = std::env::temp_dir().join("NetSpeedDash-Update.part");

    let mut file = File::create(&tmp).map_err(|e| format!("Temp file error: {e}"))?;
    let ua = format!("NetSpeedDash/{}", current_version());
    let mut last_pct: u8 = 0;
    on_progress(0);

    let res = stream_download_with_progress(url, &ua, 30_000, cancel, |chunk, downloaded, hdr_len| {
        file.write_all(chunk).map_err(|e| e.to_string())?;
        let total = hdr_len.or(expected_size).unwrap_or(0);
        if total > 0 {
            let pct = ((downloaded.saturating_mul(100)) / total).min(100) as u8;
            if pct != last_pct {
                last_pct = pct;
                on_progress(pct);
            }
        }
        Ok(())
    });

    if let Err(e) = res {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        if e == "Cancelled" {
            return Err("Update download cancelled".to_string());
        }
        return Err("Download interrupted — check your connection and try again".to_string());
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);

    if let Err(e) = validate_pe_installer_file(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    on_progress(100);
    if dst.exists() {
        let _ = std::fs::remove_file(&dst);
    }
    std::fs::rename(&tmp, &dst).map_err(|e| format!("Could not finalize update file: {e}"))?;
    Ok(dst)
}

/// Launches the verified Inno Setup installer silently without overwriting local user data.
pub fn spawn_silent_installer(installer_path: &Path) -> Result<(), String> {
    if is_msstore_build() {
        return Err("Updates are managed by Microsoft Store".to_string());
    }
    std::process::Command::new(installer_path)
        .args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/CLOSEAPPLICATIONS",
            "/NORESTART",
        ])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch updater: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("1.0.0", "v1.1.0"));
        assert!(is_newer_version("1.0.0", "1.0.1"));
        assert!(is_newer_version("1.0.0", "v2.0.0"));
        assert!(is_newer_version("1.0.0-rc.1", "v1.0.0"));
        assert!(!is_newer_version("1.0.0", "v1.0.0"));
        assert!(!is_newer_version("1.0.1", "v1.0.0"));
        assert!(!is_newer_version("1.1.0", "v1.0.9"));
        assert!(!is_newer_version("1.0.0", "invalid"));
    }

    #[test]
    fn seven_day_auto_check_throttle_works() {
        if is_msstore_build() {
            return;
        }
        let base = 1_700_000_000i64;
        assert!(should_auto_check_updates(true, 0, base));
        assert!(!should_auto_check_updates(false, 0, base));
        assert!(!should_auto_check_updates(true, base, base + 3 * 24 * 3600));
        assert!(should_auto_check_updates(
            true,
            base,
            base + UPDATE_CHECK_INTERVAL_SECS
        ));
    }

    #[test]
    fn pe_header_and_size_validation_works() {
        // Valid >1 MB PE executable header
        assert!(validate_pe_installer_bytes(2_500_000, b"MZ\x90\x00").is_ok());
        // Reject exactly 1 MB or smaller
        assert!(validate_pe_installer_bytes(MIN_INSTALLER_BYTES, b"MZ").is_err());
        assert!(validate_pe_installer_bytes(512_000, b"MZ").is_err());
        // Reject HTML error page / non-PE magic even if large
        assert!(validate_pe_installer_bytes(5_000_000, b"<!DOCTYPE html>").is_err());
        assert!(validate_pe_installer_bytes(5_000_000, b"").is_err());
    }

    #[test]
    fn github_release_json_parsing_prefers_setup_exe_and_handles_fallback() {
        let payload = br#"{
            "tag_name": "v1.1.0",
            "html_url": "https://github.com/jinsu-2005/NetSpeedDash/releases/tag/v1.1.0",
            "body": "Line 1\nLine 2",
            "assets": [
                {
                    "name": "portable-tool.exe",
                    "browser_download_url": "https://example.com/portable.exe",
                    "size": 8000000
                },
                {
                    "name": "NetSpeedDash-Setup-1.1.0.exe",
                    "browser_download_url": "https://example.com/NetSpeedDash-Setup-1.1.0.exe",
                    "size": 12000000
                }
            ]
        }"#;
        match parse_github_release_json("1.0.0", payload) {
            UpdateCheckResult::UpdateAvailable { current, release } => {
                assert_eq!(current, "1.0.0");
                assert_eq!(release.version, "1.1.0");
                assert_eq!(
                    release.installer_name.as_deref(),
                    Some("NetSpeedDash-Setup-1.1.0.exe")
                );
                assert_eq!(
                    release.installer_url.as_deref(),
                    Some("https://example.com/NetSpeedDash-Setup-1.1.0.exe")
                );
                assert_eq!(release.installer_size, Some(12_000_000));
            }
            other => panic!("Expected UpdateAvailable, got {other:?}"),
        }

        // Fallback to any .exe if installer was renamed
        let fallback_payload = br#"{
            "tag_name": "v1.1.1",
            "assets": [
                { "name": "README.txt", "browser_download_url": "https://example.com/r.txt", "size": 100 },
                { "name": "CustomInstaller.exe", "browser_download_url": "https://example.com/CustomInstaller.exe", "size": 9500000 }
            ]
        }"#;
        match parse_github_release_json("1.0.0", fallback_payload) {
            UpdateCheckResult::UpdateAvailable { release, .. } => {
                assert_eq!(release.installer_name.as_deref(), Some("CustomInstaller.exe"));
            }
            other => panic!("Expected UpdateAvailable fallback, got {other:?}"),
        }

        // Same version -> UpToDate
        assert!(matches!(
            parse_github_release_json("1.1.0", payload),
            UpdateCheckResult::UpToDate { .. }
        ));

        // Corrupt JSON -> graceful CheckFailed, never panics
        assert!(matches!(
            parse_github_release_json("1.0.0", b"{not json"),
            UpdateCheckResult::CheckFailed(_)
        ));
    }
}
