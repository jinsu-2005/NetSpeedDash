use crate::db::{DailyUsageRow, HourlyUsageRow, NetworkUsageDb, UsageViewResult, WindowsUsageDb};
use crate::format::format_bytes;
pub use crate::network::wifi_ssid::{
    extract_wlan_profile_ssid, is_junk_ssid, read_wlan_profile_names, wide_slice_to_string,
    UsageBucket, WifiUsageSummary,
};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, NaiveDate, TimeZone, Utc};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use windows::core::{w, HSTRING, PWSTR};
use windows::Foundation::DateTime as WinRtDateTime;
use windows::Networking::Connectivity::{
    ConnectionProfile, DataUsageGranularity, NetworkConnectivityLevel, NetworkInformation,
    NetworkUsageStates, TriStates,
};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_DWORD, REG_SZ, REG_VALUE_TYPE,
};

const UNIX_EPOCH_TICKS_1601: i64 = 116_444_736_000_000_000;

fn ensure_winrt_mta() {
    static MTA_INIT: std::sync::Once = std::sync::Once::new();
    MTA_INIT.call_once(|| {
        // Anchors the process-wide WinRT MTA so windows-core's static FactoryCache stays valid.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

fn utc_to_winrt_datetime(dt: DateTime<Utc>) -> WinRtDateTime {
    let ticks = dt.timestamp() * 10_000_000
        + UNIX_EPOCH_TICKS_1601
        + (dt.timestamp_subsec_nanos() as i64 / 100);
    WinRtDateTime {
        UniversalTime: ticks,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Timeframe {
    Today,
    SevenDays,
    ThisMonth,
    ThisYear,
    Custom { start: NaiveDate, end: NaiveDate },
}

impl Timeframe {
    pub fn cache_key(&self) -> String {
        match self {
            Self::Today => "today".to_string(),
            Self::SevenDays => "7d".to_string(),
            Self::ThisMonth => "month".to_string(),
            Self::ThisYear => "year".to_string(),
            Self::Custom { start, end } => format!("custom:{start}:{end}"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Today => "Today".to_string(),
            Self::SevenDays => "7 Days".to_string(),
            Self::ThisMonth => "This Month".to_string(),
            Self::ThisYear => "This Year".to_string(),
            Self::Custom { start, end } => format!("{start} to {end}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UsageReport {
    pub timeframe_label: String,
    pub buckets: Vec<UsageBucket>,
    pub profiles: Vec<WifiUsageSummary>,
    pub total_received: u64,
    pub total_sent: u64,
    pub srum_retention_notice: Option<String>,
}

/// Complete per-profile cached dataset for a single timeframe so switching SSID filters
/// is instantaneous (<1 ms in-memory aggregation) without re-querying SRUM.
#[derive(Debug, Clone)]
pub struct TimeframeUsageData {
    pub timeframe_label: String,
    pub bucket_labels: Vec<String>,
    pub profiles: Vec<WifiUsageSummary>,
    pub per_profile_buckets: HashMap<String, Vec<(u64, u64)>>,
    pub srum_retention_notice: Option<String>,
}

impl TimeframeUsageData {
    pub fn filtered_report(&self, filter_ssid: Option<&str>) -> UsageReport {
        let mut buckets: Vec<UsageBucket> = self
            .bucket_labels
            .iter()
            .map(|label| UsageBucket {
                label: label.clone(),
                bytes_received: 0,
                bytes_sent: 0,
            })
            .collect();

        let filter_clean = filter_ssid
            .map(str::trim)
            .filter(|s| !s.is_empty());

        for (ssid, series) in &self.per_profile_buckets {
            if let Some(target) = filter_clean {
                if !ssid.eq_ignore_ascii_case(target) {
                    continue;
                }
            }
            for (idx, &(rx, tx)) in series.iter().enumerate() {
                if let Some(b) = buckets.get_mut(idx) {
                    b.bytes_received = b.bytes_received.saturating_add(rx);
                    b.bytes_sent = b.bytes_sent.saturating_add(tx);
                }
            }
        }

        let (total_received, total_sent) = if let Some(target) = filter_clean {
            if let Some(p) = self
                .profiles
                .iter()
                .find(|p| p.profile_name.eq_ignore_ascii_case(target))
            {
                (p.bytes_received, p.bytes_sent)
            } else {
                (0, 0)
            }
        } else {
            buckets.iter().fold((0u64, 0u64), |(rx_acc, tx_acc), b| {
                (
                    rx_acc.saturating_add(b.bytes_received),
                    tx_acc.saturating_add(b.bytes_sent),
                )
            })
        };

        UsageReport {
            timeframe_label: self.timeframe_label.clone(),
            buckets,
            profiles: self.profiles.clone(),
            total_received,
            total_sent,
            srum_retention_notice: self.srum_retention_notice.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct QuickTooltipUsage {
    pub active_ssid: String,
    pub signal_bars: u8,
    pub is_wifi: bool,
    pub today_rx: u64,
    pub today_tx: u64,
    pub month_rx: u64,
    pub month_tx: u64,
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// Best-effort read of historical Wi-Fi profile names in `NetworkList\Profiles` (if readable).
pub fn read_registry_wifi_profiles() -> Vec<String> {
    let mut root = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\NetworkList\\Profiles"),
            None,
            KEY_READ,
            &mut root,
        )
    };
    if status != ERROR_SUCCESS || root.is_invalid() {
        return Vec::new();
    }
    let _root_guard = RegKeyGuard(root);

    let mut out = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut sub_buf = [0u16; 256];
        let mut sub_len = sub_buf.len() as u32;
        let res = unsafe {
            RegEnumKeyExW(
                root,
                idx,
                Some(PWSTR(sub_buf.as_mut_ptr())),
                &mut sub_len,
                None,
                None,
                None,
                None,
            )
        };
        if res != ERROR_SUCCESS {
            break;
        }
        idx += 1;

        let sub_name = wide_slice_to_string(&sub_buf[..sub_len as usize]);
        let sub_h = HSTRING::from(sub_name.as_str());
        let mut sub_key = HKEY::default();
        if unsafe { RegOpenKeyExW(root, &sub_h, None, KEY_READ, &mut sub_key) } != ERROR_SUCCESS
            || sub_key.is_invalid()
        {
            continue;
        }
        let _sub_guard = RegKeyGuard(sub_key);

        let mut name_type = 0u32;
        let mut nt_size = std::mem::size_of::<u32>() as u32;
        let mut val_type = REG_VALUE_TYPE::default();
        let nt_ok = unsafe {
            RegQueryValueExW(
                sub_key,
                w!("NameType"),
                None,
                Some(&mut val_type),
                Some(&mut name_type as *mut u32 as *mut u8),
                Some(&mut nt_size),
            )
        } == ERROR_SUCCESS
            && val_type == REG_DWORD;

        // 0x47 (71) = IEEE 802.11 Wireless
        if nt_ok && name_type != 0x47 {
            continue;
        }

        let mut prof_buf = [0u8; 512];
        let mut prof_size = prof_buf.len() as u32;
        let mut prof_type = REG_VALUE_TYPE::default();
        if unsafe {
            RegQueryValueExW(
                sub_key,
                w!("ProfileName"),
                None,
                Some(&mut prof_type),
                Some(prof_buf.as_mut_ptr()),
                Some(&mut prof_size),
            )
        } == ERROR_SUCCESS
            && prof_type == REG_SZ
            && prof_size >= 2
        {
            let u16_slice: &[u16] = unsafe {
                std::slice::from_raw_parts(
                    prof_buf.as_ptr() as *const u16,
                    (prof_size as usize) / 2,
                )
            };
            let prof_name = wide_slice_to_string(u16_slice);
            if !prof_name.is_empty() {
                out.push(prof_name);
            }
        }
    }

    out
}

/// Discovers ALL Wi-Fi SSIDs ever seen on this Windows PC across wlanapi, Registry,
/// WinRT connection profiles, `windows_usage.db`, and `network_usage.db`, sorted alphabetically.
pub fn discover_all_time_wifi_ssids(
    win_db: Option<&WindowsUsageDb>,
    net_db: Option<&NetworkUsageDb>,
) -> Vec<String> {
    ensure_winrt_mta();
    let mut by_lower: BTreeMap<String, String> = BTreeMap::new();
    let mut insert = |raw: String| {
        let trimmed = raw.trim();
        if is_junk_ssid(trimmed) {
            return;
        }
        by_lower
            .entry(trimmed.to_ascii_lowercase())
            .or_insert_with(|| trimmed.to_string());
    };

    for s in read_wlan_profile_names() {
        insert(s);
    }
    for s in read_registry_wifi_profiles() {
        insert(s);
    }
    if let Ok(profiles) = NetworkInformation::GetConnectionProfiles() {
        for p in &profiles {
            if !p.IsWlanConnectionProfile().unwrap_or(false) {
                continue;
            }
            if let Ok(h) = p.ProfileName() {
                insert(h.to_string_lossy());
            }
            if let Ok(net_names) = p.GetNetworkNames() {
                for n in &net_names {
                    insert(n.to_string_lossy());
                }
            }
        }
    }
    if let Some(db) = win_db {
        for s in db.all_recorded_ssids() {
            insert(s);
        }
    }
    if let Some(db) = net_db {
        for s in db.all_recorded_ssids() {
            insert(s);
        }
    }

    let mut list: Vec<String> = by_lower.into_values().collect();
    list.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    list
}

fn default_usage_states() -> NetworkUsageStates {
    NetworkUsageStates {
        Roaming: TriStates::DoNotCare,
        Shared: TriStates::DoNotCare,
    }
}

fn normalize_ssid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_junk_ssid(trimmed) {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn resolve_profile_ssid(profile: &ConnectionProfile) -> Option<String> {
    if profile.IsWlanConnectionProfile().unwrap_or(false) {
        if let Some(clean) = extract_wlan_profile_ssid(profile) {
            return Some(clean);
        }
    }
    if let Ok(name) = profile.ProfileName() {
        if let Some(clean) = normalize_ssid(&name.to_string_lossy()) {
            return Some(clean);
        }
    }
    if let Ok(net_names) = profile.GetNetworkNames() {
        for n in &net_names {
            if let Some(clean) = normalize_ssid(&n.to_string_lossy()) {
                return Some(clean);
            }
        }
    }
    None
}

fn query_profile_usage_range(
    profile: &ConnectionProfile,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
    granularity: DataUsageGranularity,
) -> Option<Vec<(u64, u64)>> {
    if end_utc <= start_utc {
        return Some(Vec::new());
    }
    let op = profile
        .GetNetworkUsageAsync(
            utc_to_winrt_datetime(start_utc),
            utc_to_winrt_datetime(end_utc),
            granularity,
            default_usage_states(),
        )
        .ok()?;
    let list = op.join().ok()?;
    let mut out = Vec::with_capacity(list.Size().unwrap_or(0) as usize);
    for item in &list {
        let rx = item.BytesReceived().unwrap_or(0);
        let tx = item.BytesSent().unwrap_or(0);
        out.push((rx, tx));
    }
    Some(out)
}

fn local_date_start_utc(date: NaiveDate) -> DateTime<Utc> {
    let naive = date.and_hms_opt(0, 0, 0).expect("valid midnight");
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
            dt.with_timezone(&Utc)
        }
        chrono::LocalResult::None => Utc.from_utc_datetime(&naive),
    }
}

struct ExtractedWlanProfile {
    profile: ConnectionProfile,
    name: String,
    is_unidentified: bool,
    connected: bool,
    signal: u8,
    link_mbps: f64,
}

fn extract_wlan_profiles() -> Vec<ExtractedWlanProfile> {
    let Ok(profiles) = NetworkInformation::GetConnectionProfiles() else {
        return Vec::new();
    };

    let mut dedup: BTreeMap<String, ExtractedWlanProfile> = BTreeMap::new();
    let mut anon_counter = 0usize;

    for p in &profiles {
        let is_wlan = p.IsWlanConnectionProfile().unwrap_or(false);
        if !is_wlan {
            continue;
        }
        let resolved = resolve_profile_ssid(&p);
        let is_unidentified = resolved.is_none();
        let name = resolved.unwrap_or_else(|| {
            match p.NetworkAdapter().ok().and_then(|a| a.IanaInterfaceType().ok()) {
                Some(6) => "Ethernet".to_string(),
                Some(71) => "Hidden Wi-Fi".to_string(),
                Some(243 | 244) => "Cellular".to_string(),
                _ => "Wired / Tethered".to_string(),
            }
        });

        let connected = p
            .GetNetworkConnectivityLevel()
            .map(|lvl| lvl != NetworkConnectivityLevel::None)
            .unwrap_or(false);
        let signal = p
            .GetSignalBars()
            .ok()
            .and_then(|r| r.Value().ok())
            .unwrap_or(0);
        let link_mbps = p
            .NetworkAdapter()
            .ok()
            .and_then(|a| a.InboundMaxBitsPerSecond().ok())
            .map(|bps| bps as f64 / 1_000_000.0)
            .unwrap_or(0.0);

        let key = if is_unidentified {
            anon_counter += 1;
            format!("__anon_{anon_counter}")
        } else {
            name.to_ascii_lowercase()
        };

        match dedup.get_mut(&key) {
            Some(existing) => {
                if connected && !existing.connected {
                    existing.profile = p;
                }
                existing.connected |= connected;
                existing.signal = existing.signal.max(signal);
                existing.link_speed_update(link_mbps);
            }
            None => {
                dedup.insert(
                    key,
                    ExtractedWlanProfile {
                        profile: p,
                        name,
                        is_unidentified,
                        connected,
                        signal,
                        link_mbps,
                    },
                );
            }
        }
    }

    dedup.into_values().collect()
}

impl ExtractedWlanProfile {
    fn link_speed_update(&mut self, mbps: f64) {
        self.link_mbps = self.link_mbps.max(mbps);
    }
}

pub fn get_active_wifi_snapshot() -> (Option<String>, u8, f64) {
    ensure_winrt_mta();
    if let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() {
        let is_wlan = profile.IsWlanConnectionProfile().unwrap_or(false);
        if is_wlan {
            let signal = profile
                .GetSignalBars()
                .ok()
                .and_then(|r| r.Value().ok())
                .unwrap_or(0);
            let link_mbps = profile
                .NetworkAdapter()
                .ok()
                .and_then(|a| a.InboundMaxBitsPerSecond().ok())
                .map(|bps| bps as f64 / 1_000_000.0)
                .unwrap_or(0.0);
            if let Some(ssid) = resolve_profile_ssid(&profile) {
                return (Some(ssid), signal, link_mbps);
            }
        }
    }
    (None, 0, 0.0)
}

#[allow(dead_code)]
pub fn query_quick_tooltip_usage() -> QuickTooltipUsage {
    ensure_winrt_mta();
    let now_local = Local::now();
    let now_utc = now_local.with_timezone(&Utc);
    let today_start = local_date_start_utc(now_local.date_naive());
    let month_start_date = NaiveDate::from_ymd_opt(now_local.year(), now_local.month(), 1)
        .unwrap_or_else(|| now_local.date_naive());
    let month_start = local_date_start_utc(month_start_date);

    let mut result = QuickTooltipUsage::default();

    if let Ok(active) = NetworkInformation::GetInternetConnectionProfile() {
        let is_wlan = active.IsWlanConnectionProfile().unwrap_or(false);
        result.is_wifi = is_wlan;
        result.active_ssid = resolve_profile_ssid(&active).unwrap_or_default();
        if is_wlan {
            result.signal_bars = active
                .GetSignalBars()
                .ok()
                .and_then(|r| r.Value().ok())
                .unwrap_or(0);
        }

        if let Some(today_vec) =
            query_profile_usage_range(&active, today_start, now_utc, DataUsageGranularity::Total)
        {
            for (rx, tx) in today_vec {
                result.today_rx = result.today_rx.saturating_add(rx);
                result.today_tx = result.today_tx.saturating_add(tx);
            }
        }
        if let Some(month_vec) =
            query_profile_usage_range(&active, month_start, now_utc, DataUsageGranularity::Total)
        {
            for (rx, tx) in month_vec {
                result.month_rx = result.month_rx.saturating_add(rx);
                result.month_tx = result.month_tx.saturating_add(tx);
            }
        }
        return result;
    }

    let profiles = extract_wlan_profiles();
    for p in &profiles {
        if p.connected && result.active_ssid.is_empty() && !p.is_unidentified {
            result.active_ssid = p.name.clone();
            result.signal_bars = p.signal;
            result.is_wifi = true;
        }
        if let Some(today_vec) =
            query_profile_usage_range(&p.profile, today_start, now_utc, DataUsageGranularity::Total)
        {
            for (rx, tx) in today_vec {
                result.today_rx = result.today_rx.saturating_add(rx);
                result.today_tx = result.today_tx.saturating_add(tx);
            }
        }
        if let Some(month_vec) =
            query_profile_usage_range(&p.profile, month_start, now_utc, DataUsageGranularity::Total)
        {
            for (rx, tx) in month_vec {
                result.month_rx = result.month_rx.saturating_add(rx);
                result.month_tx = result.month_tx.saturating_add(tx);
            }
        }
    }

    result
}

pub fn query_timeframe_data(timeframe: Timeframe) -> TimeframeUsageData {
    ensure_winrt_mta();
    let now_local = Local::now();
    let now_utc = now_local.with_timezone(&Utc);
    let today = now_local.date_naive();

    let extracted = extract_wlan_profiles();
    let mut srum_notice: Option<String> = None;

    let (bucket_labels, is_yearly, start_date, end_date) = match &timeframe {
        Timeframe::Today => {
            let current_hour = now_local
                .format("%H")
                .to_string()
                .parse::<usize>()
                .unwrap_or(23);
            let labels: Vec<String> = (0..=current_hour).map(|h| format!("{h:02}:00")).collect();
            (labels, false, today, today)
        }
        Timeframe::SevenDays => {
            let start = today - ChronoDuration::days(6);
            let labels: Vec<String> = (0..=6)
                .map(|d| (start + ChronoDuration::days(d)).format("%b %d").to_string())
                .collect();
            (labels, false, start, today)
        }
        Timeframe::ThisMonth => {
            let start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
            let days = (today - start).num_days().max(0);
            let labels: Vec<String> = (0..=days)
                .map(|d| (start + ChronoDuration::days(d)).format("%b %d").to_string())
                .collect();
            (labels, false, start, today)
        }
        Timeframe::ThisYear => {
            let labels: Vec<String> = (1..=now_local.month())
                .map(|m| {
                    NaiveDate::from_ymd_opt(today.year(), m, 1)
                        .map(|d| d.format("%b").to_string())
                        .unwrap_or_else(|| format!("M{m}"))
                })
                .collect();
            let start = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
            (labels, true, start, today)
        }
        Timeframe::Custom { start, end } => {
            let (s, e) = if start <= end {
                (*start, *end)
            } else {
                (*end, *start)
            };
            let days = (e - s).num_days().clamp(0, 365);
            let labels: Vec<String> = (0..=days)
                .map(|d| (s + ChronoDuration::days(d)).format("%m/%d").to_string())
                .collect();
            (labels, false, s, s + ChronoDuration::days(days))
        }
    };

    if (today - start_date).num_days() > 30 {
        srum_notice = Some(
            "Windows stores ~30 days of detailed network history; older intervals may appear empty."
                .to_string(),
        );
    }

    let bucket_count = bucket_labels.len();
    let range_start_utc = local_date_start_utc(start_date);
    let range_end_utc = if end_date >= today {
        now_utc
    } else {
        local_date_start_utc(end_date + ChronoDuration::days(1))
    };
    let gran = match timeframe {
        Timeframe::Today => DataUsageGranularity::PerHour,
        _ => DataUsageGranularity::PerDay,
    };

    // Query extracted WLAN profiles concurrently (capped at 6 workers)
    let mut per_profile_results: Vec<(WifiUsageSummary, Vec<(u64, u64)>, bool)> = Vec::new();
    for chunk in extracted.chunks(6) {
        std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|item| {
                    s.spawn(move || {
                        let mut series = vec![(0u64, 0u64); bucket_count];
                        let mut tot_rx = 0u64;
                        let mut tot_tx = 0u64;

                        if is_yearly {
                            let current_month = now_local.month();
                            for m_idx in 0..current_month {
                                let month_num = m_idx + 1;
                                let m_start =
                                    NaiveDate::from_ymd_opt(today.year(), month_num, 1)
                                        .unwrap_or(today);
                                let next_month_start = if month_num == 12 {
                                    NaiveDate::from_ymd_opt(today.year() + 1, 1, 1)
                                        .unwrap_or(today)
                                } else {
                                    NaiveDate::from_ymd_opt(today.year(), month_num + 1, 1)
                                        .unwrap_or(today)
                                };
                                let m_start_utc = local_date_start_utc(m_start);
                                let m_end_utc =
                                    local_date_start_utc(next_month_start).min(now_utc);
                                if let Some(items) = query_profile_usage_range(
                                    &item.profile,
                                    m_start_utc,
                                    m_end_utc,
                                    DataUsageGranularity::Total,
                                ) {
                                    let mut m_rx = 0u64;
                                    let mut m_tx = 0u64;
                                    for (rx, tx) in items {
                                        m_rx = m_rx.saturating_add(rx);
                                        m_tx = m_tx.saturating_add(tx);
                                    }
                                    tot_rx = tot_rx.saturating_add(m_rx);
                                    tot_tx = tot_tx.saturating_add(m_tx);
                                    if let Some(slot) = series.get_mut(m_idx as usize) {
                                        slot.0 = slot.0.saturating_add(m_rx);
                                        slot.1 = slot.1.saturating_add(m_tx);
                                    }
                                }
                            }
                        } else if let Some(items) = query_profile_usage_range(
                            &item.profile,
                            range_start_utc,
                            range_end_utc,
                            gran,
                        ) {
                            for (idx, (rx, tx)) in items.into_iter().enumerate() {
                                tot_rx = tot_rx.saturating_add(rx);
                                tot_tx = tot_tx.saturating_add(tx);
                                if let Some(slot) = series.get_mut(idx) {
                                    slot.0 = slot.0.saturating_add(rx);
                                    slot.1 = slot.1.saturating_add(tx);
                                }
                            }
                        }

                        (
                            WifiUsageSummary {
                                profile_name: item.name.clone(),
                                is_connected: item.connected,
                                signal_bars: item.signal,
                                link_speed_mbps: item.link_mbps,
                                bytes_received: tot_rx,
                                bytes_sent: tot_tx,
                            },
                            series,
                            item.is_unidentified,
                        )
                    })
                })
                .collect();

            for h in handles {
                if let Ok(res) = h.join() {
                    per_profile_results.push(res);
                }
            }
        });
    }

    let mut profiles = Vec::new();
    let mut per_profile_buckets = HashMap::new();

    for (summary, series, is_unidentified) in per_profile_results {
        let total = summary.bytes_received.saturating_add(summary.bytes_sent);
        // Skip empty disconnected or empty unidentified profiles
        if total == 0 && (!summary.is_connected || is_unidentified) {
            continue;
        }
        per_profile_buckets.insert(summary.profile_name.clone(), series);
        profiles.push(summary);
    }

    profiles.sort_by(|a, b| {
        let tot_b = b.bytes_received.saturating_add(b.bytes_sent);
        let tot_a = a.bytes_received.saturating_add(a.bytes_sent);
        b.is_connected
            .cmp(&a.is_connected)
            .then_with(|| tot_b.cmp(&tot_a))
    });

    TimeframeUsageData {
        timeframe_label: timeframe.label(),
        bucket_labels,
        profiles,
        per_profile_buckets,
        srum_retention_notice: srum_notice,
    }
}

pub fn query_usage_report(timeframe: Timeframe, filter_ssid: Option<&str>) -> UsageReport {
    query_timeframe_data(timeframe).filtered_report(filter_ssid)
}

/// Syncs Windows 30-day PerDay Wi-Fi history and today's PerHour breakdown into `windows_usage.db`.
pub fn sync_windows_30day_to_db(db: &WindowsUsageDb) -> Result<usize, String> {
    ensure_winrt_mta();
    let now_local = Local::now();
    let now_utc = now_local.with_timezone(&Utc);
    let today = now_local.date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();

    let start_30 = today - ChronoDuration::days(29);
    let range_start_utc = local_date_start_utc(start_30);
    let today_start_utc = local_date_start_utc(today);
    let extracted = extract_wlan_profiles();

    let mut daily_acc: HashMap<(String, String), DailyUsageRow> = HashMap::new();
    let mut hourly_acc: HashMap<(String, u32, String), HourlyUsageRow> = HashMap::new();

    for chunk in extracted.chunks(6) {
        std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|item| {
                    s.spawn(move || {
                        let daily = query_profile_usage_range(
                            &item.profile,
                            range_start_utc,
                            now_utc,
                            DataUsageGranularity::PerDay,
                        )
                        .unwrap_or_default();
                        let hourly = query_profile_usage_range(
                            &item.profile,
                            today_start_utc,
                            now_utc,
                            DataUsageGranularity::PerHour,
                        )
                        .unwrap_or_default();
                        (item, daily, hourly)
                    })
                })
                .collect();

            for h in handles {
                if let Ok((item, daily, hourly)) = h.join() {
                    let daily_tot: u64 = daily.iter().map(|&(r, t)| r.saturating_add(t)).sum();
                    if item.is_unidentified && daily_tot == 0 && !item.connected {
                        continue;
                    }

                    for (idx, (rx, tx)) in daily.into_iter().enumerate() {
                        let date = (start_30 + ChronoDuration::days(idx as i64))
                            .format("%Y-%m-%d")
                            .to_string();
                        if rx == 0 && tx == 0 && !(item.connected && date == today_str) {
                            continue;
                        }
                        let key = (date.clone(), item.name.to_ascii_lowercase());
                        match daily_acc.get_mut(&key) {
                            Some(ex) => {
                                ex.rx_bytes = ex.rx_bytes.saturating_add(rx);
                                ex.tx_bytes = ex.tx_bytes.saturating_add(tx);
                                ex.is_connected |= item.connected;
                                ex.signal_bars = ex.signal_bars.max(item.signal);
                                ex.link_mbps = ex.link_mbps.max(item.link_mbps);
                            }
                            None => {
                                daily_acc.insert(
                                    key,
                                    DailyUsageRow {
                                        date,
                                        ssid: item.name.clone(),
                                        rx_bytes: rx,
                                        tx_bytes: tx,
                                        is_connected: item.connected,
                                        signal_bars: item.signal,
                                        link_mbps: item.link_mbps,
                                    },
                                );
                            }
                        }
                    }

                    for (idx, (rx, tx)) in hourly.into_iter().enumerate() {
                        if rx == 0 && tx == 0 {
                            continue;
                        }
                        let hour = (idx as u32).min(23);
                        let key = (today_str.clone(), hour, item.name.to_ascii_lowercase());
                        match hourly_acc.get_mut(&key) {
                            Some(ex) => {
                                ex.rx_bytes = ex.rx_bytes.saturating_add(rx);
                                ex.tx_bytes = ex.tx_bytes.saturating_add(tx);
                            }
                            None => {
                                hourly_acc.insert(
                                    key,
                                    HourlyUsageRow {
                                        date: today_str.clone(),
                                        hour,
                                        ssid: item.name.clone(),
                                        rx_bytes: rx,
                                        tx_bytes: tx,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        });
    }

    let daily_rows: Vec<DailyUsageRow> = daily_acc.into_values().collect();
    let hourly_rows: Vec<HourlyUsageRow> = hourly_acc.into_values().collect();
    let count = daily_rows.len();
    db.upsert_snapshot(&daily_rows, &today_str, &hourly_rows)?;
    Ok(count)
}

pub fn export_view_csv(title: &str, view: &UsageViewResult, path: &Path) -> Result<(), String> {
    let report = UsageReport {
        timeframe_label: title.to_string(),
        buckets: view.buckets.clone(),
        profiles: view.profiles.clone(),
        total_received: view.total_received,
        total_sent: view.total_sent,
        srum_retention_notice: None,
    };
    export_usage_csv(&report, path)
}

pub fn export_usage_csv(report: &UsageReport, path: &Path) -> Result<(), String> {
    let mut file = File::create(path).map_err(|e| e.to_string())?;
    writeln!(file, "# NetSpeedDash Usage Report ({})", report.timeframe_label)
        .map_err(|e| e.to_string())?;
    writeln!(
        file,
        "Bucket,DownloadBytes,UploadBytes,TotalBytes,DownloadFormatted,UploadFormatted"
    )
    .map_err(|e| e.to_string())?;
    for b in &report.buckets {
        let tot = b.bytes_received.saturating_add(b.bytes_sent);
        writeln!(
            file,
            "\"{}\",{},{},{},\"{}\",\"{}\"",
            b.label.replace('"', "\"\""),
            b.bytes_received,
            b.bytes_sent,
            tot,
            format_bytes(b.bytes_received),
            format_bytes(b.bytes_sent)
        )
        .map_err(|e| e.to_string())?;
    }
    writeln!(file).map_err(|e| e.to_string())?;
    writeln!(file, "WiFiSSID,Connected,DownloadBytes,UploadBytes,TotalBytes")
        .map_err(|e| e.to_string())?;
    for p in &report.profiles {
        let tot = p.bytes_received.saturating_add(p.bytes_sent);
        writeln!(
            file,
            "\"{}\",{},{},{},{}",
            p.profile_name.replace('"', "\"\""),
            p.is_connected,
            p.bytes_received,
            p.bytes_sent,
            tot
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winrt_connection_profiles_smoke() {
        let report = query_usage_report(Timeframe::Today, None);
        assert!(!report.buckets.is_empty());
        assert_eq!(report.timeframe_label, "Today");

        let tooltip = query_quick_tooltip_usage();
        let _ = (tooltip.today_rx, tooltip.month_rx);
    }

    #[test]
    fn filtered_report_sums_only_selected_ssid() {
        let mut per_profile = HashMap::new();
        per_profile.insert("Nina son".to_string(), vec![(100, 10), (200, 20)]);
        per_profile.insert("Jenifer3 5G".to_string(), vec![(500, 50), (600, 60)]);

        let data = TimeframeUsageData {
            timeframe_label: "This Month".to_string(),
            bucket_labels: vec!["Nov 01".to_string(), "Nov 02".to_string()],
            profiles: vec![
                WifiUsageSummary {
                    profile_name: "Nina son".to_string(),
                    is_connected: true,
                    signal_bars: 4,
                    link_speed_mbps: 216.0,
                    bytes_received: 300,
                    bytes_sent: 30,
                },
                WifiUsageSummary {
                    profile_name: "Jenifer3 5G".to_string(),
                    is_connected: false,
                    signal_bars: 0,
                    link_speed_mbps: 0.0,
                    bytes_received: 1100,
                    bytes_sent: 110,
                },
            ],
            per_profile_buckets: per_profile,
            srum_retention_notice: None,
        };

        let all = data.filtered_report(None);
        assert_eq!(all.total_received, 1400);
        assert_eq!(all.total_sent, 140);

        let nina = data.filtered_report(Some("Nina son"));
        assert_eq!(nina.total_received, 300);
        assert_eq!(nina.total_sent, 30);
        assert_eq!(nina.buckets[0].bytes_received, 100);
        assert_eq!(nina.buckets[1].bytes_received, 200);
    }
}
