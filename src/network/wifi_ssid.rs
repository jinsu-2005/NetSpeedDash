use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::Networking::Connectivity::{
    ConnectionProfile, NetworkConnectivityLevel, NetworkInformation,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::WiFi::{
    WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanGetProfileList, WlanOpenHandle,
    WLAN_INTERFACE_INFO_LIST, WLAN_PROFILE_INFO_LIST,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;

fn ensure_winrt_mta() {
    static MTA_INIT: std::sync::Once = std::sync::Once::new();
    MTA_INIT.call_once(|| {
        // Anchors the process-wide implicit WinRT MTA without touching any STA thread,
        // keeping windows-core's static FactoryCache valid in both binaries.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

fn connectivity_rank(level: NetworkConnectivityLevel) -> u8 {
    match level {
        NetworkConnectivityLevel::InternetAccess => 3,
        NetworkConnectivityLevel::ConstrainedInternetAccess => 2,
        NetworkConnectivityLevel::LocalAccess => 1,
        _ => 0,
    }
}

/// Extracts the real Wi-Fi SSID from a WinRT `ConnectionProfile` using Microsoft's officially
/// documented location-free `WlanConnectionProfileDetails::GetConnectedSsid()` API first,
/// falling back to `ProfileName()` when empty (e.g. disconnected historical profiles).
pub fn extract_wlan_profile_ssid(profile: &ConnectionProfile) -> Option<String> {
    if let Ok(details) = profile.WlanConnectionProfileDetails() {
        if let Ok(ssid) = details.GetConnectedSsid() {
            let clean = ssid.to_string_lossy().trim().to_string();
            if !clean.is_empty() && !is_junk_ssid(&clean) {
                return Some(clean);
            }
        }
    }
    if let Ok(name) = profile.ProfileName() {
        let clean = name.to_string_lossy().trim().to_string();
        if !clean.is_empty() && !is_junk_ssid(&clean) {
            return Some(clean);
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct UsageBucket {
    pub label: String,
    pub bytes_received: u64,
    pub bytes_sent: u64,
}

#[derive(Debug, Clone)]
pub struct WifiUsageSummary {
    pub profile_name: String,
    pub is_connected: bool,
    pub signal_bars: u8,
    pub link_speed_mbps: f64,
    pub bytes_received: u64,
    pub bytes_sent: u64,
}

pub struct WlanMemGuard(pub *const c_void);

impl Drop for WlanMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WlanFreeMemory(self.0) };
        }
    }
}

pub struct WlanHandleGuard(pub HANDLE);

impl Drop for WlanHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { WlanCloseHandle(self.0, None) };
        }
    }
}

pub fn wide_slice_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// Returns true when `raw` is a placeholder/adapter fallback name rather than a real Wi-Fi SSID.
pub fn is_generic_wifi_adapter_alias(raw: &str) -> bool {
    let t = raw.trim();
    t.eq_ignore_ascii_case("wi-fi")
        || t.eq_ignore_ascii_case("wifi")
        || t.eq_ignore_ascii_case("wlan")
        || t.eq_ignore_ascii_case("wireless")
        || t.eq_ignore_ascii_case("wireless network connection")
        || t.eq_ignore_ascii_case("no active adapter")
        || {
            let lower = t.to_ascii_lowercase();
            (lower.starts_with("wi-fi ") || lower.starts_with("wlan "))
                && lower[lower.find(' ').unwrap_or(0) + 1..]
                    .chars()
                    .all(|c| c.is_ascii_digit())
        }
}

pub fn is_junk_ssid(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed == "*"
        || trimmed.eq_ignore_ascii_case("unknown")
        || trimmed.eq_ignore_ascii_case("unidentified network")
        || trimmed.eq_ignore_ascii_case("unidentified wi-fi")
        || trimmed.eq_ignore_ascii_case("other wi-fi")
        || trimmed.eq_ignore_ascii_case("wi-fi network")
        || is_generic_wifi_adapter_alias(trimmed)
}

/// Enumerates all saved Wi-Fi SSIDs known to Windows WLAN AutoConfig (`wlanapi`) without elevation.
pub fn read_wlan_profile_names() -> Vec<String> {
    let mut neg_ver = 0u32;
    let mut raw_handle = HANDLE::default();
    let err = unsafe { WlanOpenHandle(2, None, &mut neg_ver, &mut raw_handle) };
    if err != ERROR_SUCCESS.0 || raw_handle.is_invalid() {
        return Vec::new();
    }
    let _handle = WlanHandleGuard(raw_handle);

    let mut if_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    let err = unsafe { WlanEnumInterfaces(raw_handle, None, &mut if_list_ptr) };
    if err != ERROR_SUCCESS.0 || if_list_ptr.is_null() {
        return Vec::new();
    }
    let _if_guard = WlanMemGuard(if_list_ptr as *const c_void);

    let mut names = Vec::new();
    let if_count = unsafe { (*if_list_ptr).dwNumberOfItems } as usize;
    let first_if = unsafe { &raw const (*if_list_ptr).InterfaceInfo[0] };

    for i in 0..if_count {
        let iface = unsafe { &*first_if.add(i) };
        let mut prof_list_ptr: *mut WLAN_PROFILE_INFO_LIST = std::ptr::null_mut();
        let p_err = unsafe {
            WlanGetProfileList(raw_handle, &iface.InterfaceGuid, None, &mut prof_list_ptr)
        };
        if p_err != ERROR_SUCCESS.0 || prof_list_ptr.is_null() {
            continue;
        }
        let _prof_guard = WlanMemGuard(prof_list_ptr as *const c_void);
        let p_count = unsafe { (*prof_list_ptr).dwNumberOfItems } as usize;
        let first_prof = unsafe { &raw const (*prof_list_ptr).ProfileInfo[0] };
        for j in 0..p_count {
            let prof = unsafe { &*first_prof.add(j) };
            let name = wide_slice_to_string(&prof.strProfileName);
            if !name.is_empty() && !is_junk_ssid(&name) {
                names.push(name);
            }
        }
    }

    names
}

/// Queries the currently connected Wi-Fi SSID without triggering Windows Location Services.
/// Uses Microsoft's officially recommended `WlanConnectionProfileDetails::GetConnectedSsid()`
/// API (zero BSSID exposure, zero Location consent prompts, zero Location tray icon/activity).
/// Never guesses from saved `WlanGetProfileList` entries so unconnected profiles cannot be
/// falsely attributed to live traffic.
pub fn query_connected_wifi_ssid_location_free() -> Option<String> {
    ensure_winrt_mta();

    // 1. Fast path: active internet connection profile
    if let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() {
        if profile.IsWlanConnectionProfile().unwrap_or(false) {
            if let Some(ssid) = extract_wlan_profile_ssid(&profile) {
                return Some(ssid);
            }
        }
    }

    // 2. Secondary path: connected WLAN profiles (captive portals, local LAN, or Ethernet + Wi-Fi)
    if let Ok(profiles) = NetworkInformation::GetConnectionProfiles() {
        let mut best: Option<(u8, String)> = None;
        for profile in &profiles {
            if !profile.IsWlanConnectionProfile().unwrap_or(false) {
                continue;
            }
            let rank = profile
                .GetNetworkConnectivityLevel()
                .map(connectivity_rank)
                .unwrap_or(0);
            if rank == 0 {
                continue;
            }
            if let Some(ssid) = extract_wlan_profile_ssid(&profile) {
                if best
                    .as_ref()
                    .map_or(true, |(best_rank, _)| rank > *best_rank)
                {
                    best = Some((rank, ssid));
                    if rank >= 3 {
                        break;
                    }
                }
            }
        }
        if let Some((_, ssid)) = best {
            return Some(ssid);
        }
    }

    None
}

/// Zero-thread, location-free Wi-Fi SSID resolver with sticky roam retention.
/// Uses `WlanConnectionProfileDetails::GetConnectedSsid()` so it works identically with
/// Windows Location Services OFF and never appears in Windows Location recent activity.
pub struct WlanSsidMonitor {
    cached_ssid: Option<String>,
    last_known_wifi_ssid: Option<String>,
    last_probe: Instant,
}

impl WlanSsidMonitor {
    pub fn new() -> Self {
        let mut m = Self {
            cached_ssid: None,
            last_known_wifi_ssid: None,
            last_probe: Instant::now() - Duration::from_secs(60),
        };
        m.refresh_now();
        m
    }

    pub fn refresh_now(&mut self) {
        self.last_probe = Instant::now();
        let found = query_connected_wifi_ssid_location_free();
        if let Some(ref s) = found {
            self.last_known_wifi_ssid = Some(s.clone());
        }
        self.cached_ssid = found;
    }

    /// Resolves the canonical network label for `active_adapter_name`:
    /// - Never returns `"Wi-Fi"`, `"WLAN"`, or `"No Active Adapter"`.
    /// - Re-probes immediately if `cached_ssid` is missing while a Wi-Fi adapter is active,
    ///   or every 4 seconds during steady traffic.
    pub fn resolve_network_name(&mut self, active_adapter_name: &str) -> Option<String> {
        let adapter_trim = active_adapter_name.trim();
        let looks_like_wifi = is_generic_wifi_adapter_alias(adapter_trim)
            || adapter_trim.to_ascii_lowercase().contains("wi-fi")
            || adapter_trim.to_ascii_lowercase().contains("wireless")
            || adapter_trim.to_ascii_lowercase().contains("wlan")
            || adapter_trim.to_ascii_lowercase().contains("802.11");

        let should_probe = if looks_like_wifi && self.cached_ssid.is_none() {
            true
        } else {
            self.last_probe.elapsed() >= Duration::from_secs(4)
        };
        if should_probe {
            self.refresh_now();
        }

        if let Some(ref ssid) = self.cached_ssid {
            return Some(ssid.clone());
        }

        if looks_like_wifi {
            // Sticky roam retention: attribute tail packets during brief roam/wake to last known SSID;
            // if none was ever seen, return None rather than polluting the DB with generic "Wi-Fi".
            return self.last_known_wifi_ssid.clone();
        }

        if adapter_trim.is_empty() || is_junk_ssid(adapter_trim) {
            self.last_known_wifi_ssid.clone()
        } else {
            // Real non-Wi-Fi adapter such as "Ethernet"
            Some(adapter_trim.to_string())
        }
    }

    pub fn active_wifi_label(&mut self) -> String {
        if self.last_probe.elapsed() >= Duration::from_secs(4) {
            self.refresh_now();
        }
        self.cached_ssid.clone().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_generic_wifi_aliases_and_no_active_adapter() {
        assert!(is_junk_ssid("Wi-Fi"));
        assert!(is_junk_ssid("Wi-Fi 2"));
        assert!(is_junk_ssid("WLAN"));
        assert!(is_junk_ssid("No Active Adapter"));
        assert!(is_junk_ssid("Unidentified network"));
        assert!(!is_junk_ssid("Nina son"));
        assert!(!is_junk_ssid("Jenifer3 5G"));
        assert!(!is_junk_ssid("Ethernet"));
    }

    #[test]
    fn connectivity_rank_prefers_internet_over_local_and_ignores_none() {
        assert_eq!(connectivity_rank(NetworkConnectivityLevel::None), 0);
        assert!(
            connectivity_rank(NetworkConnectivityLevel::InternetAccess)
                > connectivity_rank(NetworkConnectivityLevel::ConstrainedInternetAccess)
        );
        assert!(
            connectivity_rank(NetworkConnectivityLevel::ConstrainedInternetAccess)
                > connectivity_rank(NetworkConnectivityLevel::LocalAccess)
        );
        assert!(connectivity_rank(NetworkConnectivityLevel::LocalAccess) > 0);
    }

    #[test]
    fn location_free_ssid_monitor_smoke_runs_cleanly() {
        let mut monitor = WlanSsidMonitor::new();
        let label = monitor.active_wifi_label();
        if !label.is_empty() {
            assert!(!is_junk_ssid(&label));
        }
    }
}
