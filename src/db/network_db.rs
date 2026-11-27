use crate::config::AppConfig;
use crate::db::UsageViewResult;
use crate::network::wifi_ssid::{
    is_generic_wifi_adapter_alias, is_junk_ssid, UsageBucket, WifiUsageSummary,
};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone, Timelike, Utc};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTimeframe {
    Day,
    Week,
    Month,
    Year,
}

impl AppTimeframe {
    pub fn id(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "day" | "today" => Self::Day,
            "week" | "7d" => Self::Week,
            "year" => Self::Year,
            _ => Self::Month,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeriodNavState {
    pub anchor: NaiveDate,
    pub label: String,
    pub can_prev: bool,
    pub can_next: bool,
}

#[derive(Debug, Clone)]
pub struct SpeedTestRecord {
    pub id: i64,
    pub tested_at: i64,
    pub ping_ms: f64,
    pub jitter_ms: f64,
    pub download_mbps: f64,
    pub upload_mbps: f64,
    pub server_info: String,
}

pub fn local_hour_start_ts(dt: DateTime<Local>) -> i64 {
    let naive = dt
        .date_naive()
        .and_hms_opt(dt.hour(), 0, 0)
        .expect("valid hour start");
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(d) | chrono::LocalResult::Ambiguous(d, _) => d.timestamp(),
        chrono::LocalResult::None => Utc.from_utc_datetime(&naive).timestamp(),
    }
}

fn local_date_midnight_ts(date: NaiveDate) -> i64 {
    let naive = date.and_hms_opt(0, 0, 0).expect("valid midnight");
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(d) | chrono::LocalResult::Ambiguous(d, _) => d.timestamp(),
        chrono::LocalResult::None => Utc.from_utc_datetime(&naive).timestamp(),
    }
}

fn local_date_hour_ts(date: NaiveDate, hour: u32) -> i64 {
    let naive = date.and_hms_opt(hour.min(23), 0, 0).expect("valid hour");
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(d) | chrono::LocalResult::Ambiguous(d, _) => d.timestamp(),
        chrono::LocalResult::None => Utc.from_utc_datetime(&naive).timestamp(),
    }
}

/// Computes the exact half-open `[start_ts, end_ts)` Unix timestamp range and display label
/// corresponding to `bucket_idx` in `query_period_with_bounds(tf, anchor, ...)`.
pub fn bucket_time_range(
    tf: AppTimeframe,
    anchor: NaiveDate,
    bucket_idx: usize,
) -> Option<(i64, i64, String)> {
    match tf {
        AppTimeframe::Day => {
            if bucket_idx >= 24 {
                return None;
            }
            let h = bucket_idx as u32;
            let start = local_date_hour_ts(anchor, h);
            let end = if h == 23 {
                local_date_midnight_ts(anchor + Duration::days(1))
            } else {
                local_date_hour_ts(anchor, h + 1)
            };
            Some((
                start,
                end,
                format!("{}  {:02}:00–{:02}:00", anchor.format("%b %d"), h, (h + 1) % 24),
            ))
        }
        AppTimeframe::Week => {
            if bucket_idx >= 7 {
                return None;
            }
            let (p_start, _) = period_bounds(AppTimeframe::Week, anchor);
            let day = p_start + Duration::days(bucket_idx as i64);
            let start = local_date_midnight_ts(day);
            let end = local_date_midnight_ts(day + Duration::days(1));
            Some((start, end, day.format("%a, %b %d %Y").to_string()))
        }
        AppTimeframe::Month => {
            let (p_start, p_end) = period_bounds(AppTimeframe::Month, anchor);
            let total_days = (p_end - p_start).num_days() + 1;
            if (bucket_idx as i64) >= total_days {
                return None;
            }
            let day = p_start + Duration::days(bucket_idx as i64);
            let start = local_date_midnight_ts(day);
            let end = local_date_midnight_ts(day + Duration::days(1));
            Some((start, end, day.format("%b %d, %Y").to_string()))
        }
        AppTimeframe::Year => {
            if bucket_idx >= 12 {
                return None;
            }
            let month = (bucket_idx + 1) as u32;
            let first = NaiveDate::from_ymd_opt(anchor.year(), month, 1)?;
            let (m_start, m_end) = period_bounds(AppTimeframe::Month, first);
            let start = local_date_midnight_ts(m_start);
            let end = local_date_midnight_ts(m_end + Duration::days(1));
            Some((start, end, first.format("%B %Y").to_string()))
        }
    }
}

/// Computes the half-open `[start_ts, end_ts)` Unix timestamp range for a full period.
pub fn period_time_range(tf: AppTimeframe, anchor: NaiveDate) -> (i64, i64) {
    let (p_start, p_end) = period_bounds(tf, anchor);
    (
        local_date_midnight_ts(p_start),
        local_date_midnight_ts(p_end + Duration::days(1)),
    )
}

pub fn period_bounds(tf: AppTimeframe, date: NaiveDate) -> (NaiveDate, NaiveDate) {
    match tf {
        AppTimeframe::Day => (date, date),
        AppTimeframe::Week => {
            let mon = date - Duration::days(date.weekday().num_days_from_monday() as i64);
            (mon, mon + Duration::days(6))
        }
        AppTimeframe::Month => {
            let start = NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
            let next_month = if date.month() == 12 {
                NaiveDate::from_ymd_opt(date.year() + 1, 1, 1)
            } else {
                NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1)
            }
            .unwrap_or(date);
            let end = next_month - Duration::days(1);
            (start, end)
        }
        AppTimeframe::Year => {
            let start = NaiveDate::from_ymd_opt(date.year(), 1, 1).unwrap_or(date);
            let end = NaiveDate::from_ymd_opt(date.year(), 12, 31).unwrap_or(date);
            (start, end)
        }
    }
}

fn shift_period(tf: AppTimeframe, anchor: NaiveDate, delta: i32) -> NaiveDate {
    match tf {
        AppTimeframe::Day => anchor + Duration::days(delta as i64),
        AppTimeframe::Week => anchor + Duration::days((delta as i64) * 7),
        AppTimeframe::Month => {
            let total_months = anchor.year() * 12 + (anchor.month() as i32 - 1) + delta;
            let year = total_months.div_euclid(12);
            let month = (total_months.rem_euclid(12) + 1) as u32;
            NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(anchor)
        }
        AppTimeframe::Year => NaiveDate::from_ymd_opt(anchor.year() + delta, 1, 1).unwrap_or(anchor),
    }
}

pub fn clamp_anchor(
    tf: AppTimeframe,
    candidate: NaiveDate,
    installed_date: NaiveDate,
    today: NaiveDate,
) -> NaiveDate {
    let min_allowed = installed_date.min(today);
    let (p_start, p_end) = period_bounds(tf, candidate);
    if p_end < min_allowed {
        min_allowed
    } else if p_start > today {
        today
    } else {
        candidate
    }
}

pub fn nav_state_for(
    tf: AppTimeframe,
    candidate: NaiveDate,
    installed_date: NaiveDate,
    today: NaiveDate,
) -> PeriodNavState {
    let min_allowed = installed_date.min(today);
    let anchor = clamp_anchor(tf, candidate, min_allowed, today);
    let prev = shift_period(tf, anchor, -1);
    let next = shift_period(tf, anchor, 1);

    let can_prev = period_bounds(tf, prev).1 >= min_allowed;
    let can_next = period_bounds(tf, next).0 <= today;

    let (p_start, p_end) = period_bounds(tf, anchor);
    let label = match tf {
        AppTimeframe::Day => anchor.format("%b %d, %Y").to_string(),
        AppTimeframe::Week => {
            if p_start.year() == p_end.year() && p_start.month() == p_end.month() {
                format!("{} – {}", p_start.format("%b %d"), p_end.format("%d, %Y"))
            } else {
                format!("{} – {}", p_start.format("%b %d"), p_end.format("%b %d, %Y"))
            }
        }
        AppTimeframe::Month => p_start.format("%b %Y").to_string(),
        AppTimeframe::Year => p_start.format("%Y").to_string(),
    };

    PeriodNavState {
        anchor,
        label,
        can_prev,
        can_next,
    }
}

pub fn step_prev_anchor(
    tf: AppTimeframe,
    current: NaiveDate,
    installed_date: NaiveDate,
    today: NaiveDate,
) -> NaiveDate {
    let cand = shift_period(tf, current, -1);
    let min_allowed = installed_date.min(today);
    if period_bounds(tf, cand).1 >= min_allowed {
        cand
    } else {
        clamp_anchor(tf, current, min_allowed, today)
    }
}

pub fn step_next_anchor(
    tf: AppTimeframe,
    current: NaiveDate,
    installed_date: NaiveDate,
    today: NaiveDate,
) -> NaiveDate {
    let cand = shift_period(tf, current, 1);
    if period_bounds(tf, cand).0 <= today {
        cand
    } else {
        clamp_anchor(tf, current, installed_date, today)
    }
}

/// Computes the target `(AppTimeframe, NaiveDate)` when double-clicking a bar in `App Tracker`:
/// - `Year` bar `0..12` -> `Month` for that exact calendar month
/// - `Month` bar `0..days` -> `Day` for that exact calendar date
/// - `Week` bar `0..7` -> `Day` for that exact weekday date
/// - `Day` -> `None` (already at hourly resolution)
pub fn drill_down_period(
    tf: AppTimeframe,
    anchor: NaiveDate,
    bucket_idx: usize,
    installed_date: NaiveDate,
    today: NaiveDate,
) -> Option<(AppTimeframe, NaiveDate)> {
    let min_allowed = installed_date.min(today);
    match tf {
        AppTimeframe::Year => {
            if bucket_idx >= 12 {
                return None;
            }
            let month = (bucket_idx + 1) as u32;
            let first = NaiveDate::from_ymd_opt(anchor.year(), month, 1)?;
            let (_, m_end) = period_bounds(AppTimeframe::Month, first);
            if first > today || m_end < min_allowed {
                return None;
            }
            let target = m_end.min(today).max(first.max(min_allowed));
            Some((AppTimeframe::Month, target))
        }
        AppTimeframe::Month => {
            let (p_start, p_end) = period_bounds(AppTimeframe::Month, anchor);
            let total_days = (p_end - p_start).num_days() + 1;
            if (bucket_idx as i64) >= total_days {
                return None;
            }
            let day = p_start + Duration::days(bucket_idx as i64);
            if day > today || day < min_allowed {
                return None;
            }
            Some((AppTimeframe::Day, day))
        }
        AppTimeframe::Week => {
            if bucket_idx >= 7 {
                return None;
            }
            let (p_start, _) = period_bounds(AppTimeframe::Week, anchor);
            let day = p_start + Duration::days(bucket_idx as i64);
            if day > today || day < min_allowed {
                return None;
            }
            Some((AppTimeframe::Day, day))
        }
        AppTimeframe::Day => None,
    }
}

/// Purpose-separated SQLite WAL store (`network_usage.db`) holding hourly per-network/SSID
/// totals, install metadata, and Speed Test history.
pub struct NetworkUsageDb {
    path: PathBuf,
}

impl NetworkUsageDb {
    pub fn default_path() -> PathBuf {
        AppConfig::data_dir().join("network_usage.db")
    }

    pub fn open_default() -> Result<Self, String> {
        Self::open(&Self::default_path())
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let db = Self {
            path: path.to_path_buf(),
        };
        let conn = db.connect()?;
        let now_ts = Local::now().timestamp().to_string();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000;
             PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS hourly_usage (
                 hour_ts INTEGER NOT NULL,
                 ssid TEXT NOT NULL,
                 rx_bytes INTEGER NOT NULL DEFAULT 0,
                 tx_bytes INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (hour_ts, ssid)
             );
             CREATE INDEX IF NOT EXISTS idx_net_hourly_ts ON hourly_usage(hour_ts);
             CREATE TABLE IF NOT EXISTS speed_tests (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 tested_at INTEGER NOT NULL,
                 ping_ms REAL NOT NULL,
                 jitter_ms REAL NOT NULL,
                 download_mbps REAL NOT NULL,
                 upload_mbps REAL NOT NULL,
                 server_info TEXT NOT NULL
             );",
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('installed_at_ts', ?1)",
            params![now_ts],
        )
        .map_err(|e| e.to_string())?;
        Ok(db)
    }

    fn connect(&self) -> Result<Connection, String> {
        let conn = Connection::open(&self.path).map_err(|e| e.to_string())?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(3000));
        let _ = conn.execute_batch(
            "PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -64;
             PRAGMA mmap_size = 0;",
        );
        Ok(conn)
    }

    pub fn installed_at_ts(&self) -> i64 {
        let Ok(conn) = self.connect() else {
            return Local::now().timestamp();
        };
        conn.query_row(
            "SELECT value FROM meta WHERE key = 'installed_at_ts'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| Local::now().timestamp())
    }

    pub fn installed_date(&self) -> NaiveDate {
        let ts = self.installed_at_ts();
        DateTime::from_timestamp(ts, 0)
            .map(|u| u.with_timezone(&Local).date_naive())
            .unwrap_or_else(|| Local::now().date_naive())
    }

    #[cfg(test)]
    pub fn set_installed_at_ts_for_test(&self, ts: i64) -> Result<(), String> {
        let conn = self.connect()?;
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('installed_at_ts', ?1)",
            params![ts.to_string()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn record_deltas(&self, entries: &[(i64, String, u64, u64)]) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let res = (|| -> Result<(), String> {
            let mut conn = self.connect()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO hourly_usage (hour_ts, ssid, rx_bytes, tx_bytes)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(hour_ts, ssid) DO UPDATE SET
                            rx_bytes = rx_bytes + excluded.rx_bytes,
                            tx_bytes = tx_bytes + excluded.tx_bytes",
                    )
                    .map_err(|e| e.to_string())?;
                for (hour_ts, ssid, rx, tx_bytes) in entries {
                    if (*rx == 0 && *tx_bytes == 0) || ssid.trim().is_empty() {
                        continue;
                    }
                    stmt.execute(params![hour_ts, ssid.trim(), *rx as i64, *tx_bytes as i64])
                        .map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())
        })();
        crate::db::release_sqlite_heap_memory();
        res
    }

    /// Returns a map `hour_ts -> dominant real Wi-Fi SSID` for assisting per-app SSID reconciliation.
    pub fn dominant_real_ssid_by_hour(&self) -> HashMap<i64, String> {
        let Ok(conn) = self.connect() else {
            return HashMap::new();
        };
        let mut best: HashMap<i64, (String, u64)> = HashMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT hour_ts, ssid, rx_bytes, tx_bytes FROM hourly_usage",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?.max(0) as u64,
                    r.get::<_, i64>(3)?.max(0) as u64,
                ))
            }) {
                for (ts, ssid, rx, tx) in rows.flatten() {
                    let s = ssid.trim();
                    if is_junk_ssid(s) || s.eq_ignore_ascii_case("ethernet") {
                        continue;
                    }
                    let tot = rx.saturating_add(tx);
                    match best.get(&ts) {
                        Some((_, prev_tot)) if *prev_tot >= tot => {}
                        _ => {
                            best.insert(ts, (s.to_string(), tot));
                        }
                    }
                }
            }
        }
        best.into_iter().map(|(k, (s, _))| (k, s)).collect()
    }

    /// Safely and atomically merges legacy generic adapter-alias rows (`"Wi-Fi"`, `"WLAN"`,
    /// `"No Active Adapter"`) into the matching/nearest real Wi-Fi SSID without dropping a single byte.
    pub fn reconcile_generic_wifi_ssids(&self, fallback_ssid: Option<&str>) -> Result<usize, String> {
        let mut conn = self.connect()?;
        let mut generic_rows: Vec<(i64, String, u64, u64)> = Vec::new();
        let mut real_rows: Vec<(i64, String, u64)> = Vec::new();
        let mut real_totals: HashMap<String, (String, u64)> = HashMap::new();

        {
            let mut stmt = conn
                .prepare("SELECT hour_ts, ssid, rx_bytes, tx_bytes FROM hourly_usage")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?.max(0) as u64,
                        r.get::<_, i64>(3)?.max(0) as u64,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows.flatten() {
                let (ts, ssid, rx, tx) = row;
                if is_generic_wifi_adapter_alias(&ssid) {
                    generic_rows.push((ts, ssid, rx, tx));
                } else if !is_junk_ssid(&ssid) && !ssid.trim().eq_ignore_ascii_case("ethernet") {
                    let tot = rx.saturating_add(tx);
                    let clean = ssid.trim().to_string();
                    real_rows.push((ts, clean.clone(), tot));
                    let entry = real_totals
                        .entry(clean.to_ascii_lowercase())
                        .or_insert_with(|| (clean, 0));
                    entry.1 = entry.1.saturating_add(tot);
                }
            }
        }

        if generic_rows.is_empty() {
            return Ok(0);
        }

        let dominant_global: Option<String> = real_totals
            .values()
            .max_by_key(|(_, tot)| *tot)
            .map(|(name, _)| name.clone())
            .or_else(|| {
                fallback_ssid
                    .map(str::trim)
                    .filter(|s| !is_junk_ssid(s) && !s.eq_ignore_ascii_case("ethernet"))
                    .map(ToOwned::to_owned)
            });

        let Some(global_ssid) = dominant_global else {
            return Ok(0);
        };

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let mut merged_count = 0usize;
        {
            let mut upsert = tx
                .prepare(
                    "INSERT INTO hourly_usage (hour_ts, ssid, rx_bytes, tx_bytes)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(hour_ts, ssid) DO UPDATE SET
                        rx_bytes = rx_bytes + excluded.rx_bytes,
                        tx_bytes = tx_bytes + excluded.tx_bytes",
                )
                .map_err(|e| e.to_string())?;
            let mut del = tx
                .prepare("DELETE FROM hourly_usage WHERE hour_ts = ?1 AND ssid = ?2")
                .map_err(|e| e.to_string())?;

            for (g_ts, g_ssid, g_rx, g_tx) in &generic_rows {
                // 1. Same-hour real SSID if present; 2. Nearest real SSID within 7 days; 3. Dominant SSID
                let same_hour = real_rows
                    .iter()
                    .filter(|(ts, _, _)| *ts == *g_ts)
                    .max_by_key(|(_, _, tot)| *tot)
                    .map(|(_, s, _)| s.clone());
                let nearest = same_hour.or_else(|| {
                    real_rows
                        .iter()
                        .filter(|(ts, _, _)| (*ts - *g_ts).abs() <= 7 * 86_400)
                        .min_by(|(ts_a, _, tot_a), (ts_b, _, tot_b)| {
                            let da = (*ts_a - *g_ts).abs();
                            let db = (*ts_b - *g_ts).abs();
                            da.cmp(&db).then_with(|| tot_b.cmp(tot_a))
                        })
                        .map(|(_, s, _)| s.clone())
                });
                let target = nearest.unwrap_or_else(|| global_ssid.clone());

                if *g_rx > 0 || *g_tx > 0 {
                    upsert
                        .execute(params![g_ts, &target, *g_rx as i64, *g_tx as i64])
                        .map_err(|e| e.to_string())?;
                }
                del.execute(params![g_ts, g_ssid])
                    .map_err(|e| e.to_string())?;
                merged_count += 1;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        crate::db::release_sqlite_heap_memory();
        Ok(merged_count)
    }

    /// Queries per-network totals (`rx_bytes + tx_bytes > 0`) strictly inside `[start_ts, end_ts)`.
    pub fn query_networks_for_range(&self, start_ts: i64, end_ts: i64) -> Vec<WifiUsageSummary> {
        let Ok(conn) = self.connect() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT ssid, SUM(rx_bytes), SUM(tx_bytes)
             FROM hourly_usage
             WHERE hour_ts >= ?1 AND hour_ts < ?2
             GROUP BY ssid
             HAVING (SUM(rx_bytes) + SUM(tx_bytes)) > 0
             ORDER BY (SUM(rx_bytes) + SUM(tx_bytes)) DESC",
        ) else {
            return Vec::new();
        };
        let raw: Vec<WifiUsageSummary> = stmt
            .query_map(params![start_ts, end_ts], |r| {
                Ok(WifiUsageSummary {
                    profile_name: r.get(0)?,
                    is_connected: false,
                    signal_bars: 0,
                    link_speed_mbps: 0.0,
                    bytes_received: r.get::<_, i64>(1)?.max(0) as u64,
                    bytes_sent: r.get::<_, i64>(2)?.max(0) as u64,
                })
            })
            .ok()
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();

        dedup_and_sort_profiles(raw)
    }

    /// Returns `(today_total_bytes, yesterday_total_bytes, last_4_days_totals)` for the
    /// Live Monitor "Total Today" hero card & mini emerald vertical bars.
    pub fn today_and_yesterday_totals(&self) -> (u64, u64, [u64; 4]) {
        let today = Local::now().date_naive();
        let Ok(conn) = self.connect() else {
            return (0, 0, [0; 4]);
        };
        let sum_day = |d: NaiveDate| -> u64 {
            let s = local_date_midnight_ts(d);
            let e = local_date_midnight_ts(d + Duration::days(1));
            conn.query_row(
                "SELECT COALESCE(SUM(rx_bytes + tx_bytes), 0)
                 FROM hourly_usage
                 WHERE hour_ts >= ?1 AND hour_ts < ?2",
                params![s, e],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as u64
        };
        let today_tot = sum_day(today);
        let yest_tot = sum_day(today - Duration::days(1));
        let mut bars = [0u64; 4];
        for i in 0..4 {
            bars[i] = sum_day(today - Duration::days((3 - i) as i64));
        }
        (today_tot, yest_tot, bars)
    }

    pub fn query_period(
        &self,
        tf: AppTimeframe,
        anchor: NaiveDate,
        filter_ssid: Option<&str>,
    ) -> (PeriodNavState, UsageViewResult) {
        self.query_period_with_bounds(
            tf,
            anchor,
            filter_ssid,
            self.installed_date(),
            Local::now().date_naive(),
        )
    }

    pub fn query_period_with_bounds(
        &self,
        tf: AppTimeframe,
        anchor: NaiveDate,
        filter_ssid: Option<&str>,
        installed_date: NaiveDate,
        today: NaiveDate,
    ) -> (PeriodNavState, UsageViewResult) {
        let nav = nav_state_for(tf, anchor, installed_date, today);
        let (p_start, p_end) = period_bounds(tf, nav.anchor);
        let start_ts = local_date_midnight_ts(p_start);
        let end_ts = local_date_midnight_ts(p_end + Duration::days(1));

        let Ok(conn) = self.connect() else {
            return (nav, UsageViewResult::default());
        };
        let filter_clean = filter_ssid.map(str::trim).filter(|s| !s.is_empty());

        let mut buckets = match tf {
            AppTimeframe::Day => (0..24)
                .map(|h| UsageBucket {
                    label: format!("{h:02}:00"),
                    bytes_received: 0,
                    bytes_sent: 0,
                })
                .collect::<Vec<_>>(),
            AppTimeframe::Week => (0..7)
                .map(|off| {
                    let d = p_start + Duration::days(off);
                    UsageBucket {
                        label: d.format("%a %d").to_string(),
                        bytes_received: 0,
                        bytes_sent: 0,
                    }
                })
                .collect::<Vec<_>>(),
            AppTimeframe::Month => {
                let days = (p_end - p_start).num_days() + 1;
                (0..days)
                    .map(|off| {
                        let d = p_start + Duration::days(off);
                        UsageBucket {
                            label: d.day().to_string(),
                            bytes_received: 0,
                            bytes_sent: 0,
                        }
                    })
                    .collect::<Vec<_>>()
            }
            AppTimeframe::Year => [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ]
            .into_iter()
            .map(|m| UsageBucket {
                label: m.to_string(),
                bytes_received: 0,
                bytes_sent: 0,
            })
            .collect::<Vec<_>>(),
        };

        let fill_bucket = |hour_ts: i64, rx: u64, tx: u64, buckets: &mut Vec<UsageBucket>| {
            let Some(local_dt) =
                DateTime::from_timestamp(hour_ts, 0).map(|u| u.with_timezone(&Local))
            else {
                return;
            };
            let idx = match tf {
                AppTimeframe::Day => local_dt.hour() as usize,
                AppTimeframe::Week => {
                    let diff = (local_dt.date_naive() - p_start).num_days();
                    if diff < 0 || diff >= buckets.len() as i64 {
                        return;
                    }
                    diff as usize
                }
                AppTimeframe::Month => (local_dt.day() as usize).saturating_sub(1),
                AppTimeframe::Year => (local_dt.month() as usize).saturating_sub(1),
            };
            if let Some(b) = buckets.get_mut(idx) {
                b.bytes_received = b.bytes_received.saturating_add(rx);
                b.bytes_sent = b.bytes_sent.saturating_add(tx);
            }
        };

        if let Some(target) = filter_clean {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT hour_ts, rx_bytes, tx_bytes
                 FROM hourly_usage
                 WHERE hour_ts >= ?1 AND hour_ts < ?2 AND LOWER(ssid) = LOWER(?3)",
            ) {
                if let Ok(rows) = stmt.query_map(params![start_ts, end_ts, target], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                    ))
                }) {
                    for (ts, rx, tx) in rows.flatten() {
                        fill_bucket(ts, rx, tx, &mut buckets);
                    }
                }
            }
        } else if let Ok(mut stmt) = conn.prepare(
            "SELECT hour_ts, rx_bytes, tx_bytes
             FROM hourly_usage
             WHERE hour_ts >= ?1 AND hour_ts < ?2",
        ) {
            if let Ok(rows) = stmt.query_map(params![start_ts, end_ts], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?.max(0) as u64,
                    r.get::<_, i64>(2)?.max(0) as u64,
                ))
            }) {
                for (ts, rx, tx) in rows.flatten() {
                    fill_bucket(ts, rx, tx, &mut buckets);
                }
            }
        }

        let dedup_profiles = self.query_networks_for_range(start_ts, end_ts);
        let (tot_rx, tot_tx) = buckets.iter().fold((0u64, 0u64), |(r, t), b| {
            (
                r.saturating_add(b.bytes_received),
                t.saturating_add(b.bytes_sent),
            )
        });

        (
            nav,
            UsageViewResult {
                buckets,
                profiles: dedup_profiles,
                total_received: tot_rx,
                total_sent: tot_tx,
            },
        )
    }

    pub fn save_speed_test(
        &self,
        ping_ms: f64,
        jitter_ms: f64,
        download_mbps: f64,
        upload_mbps: f64,
        server_info: &str,
    ) -> Result<(), String> {
        let conn = self.connect()?;
        let now_ts = Local::now().timestamp();
        conn.execute(
            "INSERT INTO speed_tests (tested_at, ping_ms, jitter_ms, download_mbps, upload_mbps, server_info)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now_ts, ping_ms, jitter_ms, download_mbps, upload_mbps, server_info],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn recent_speed_tests(&self, limit: usize) -> Vec<SpeedTestRecord> {
        let Ok(conn) = self.connect() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, tested_at, ping_ms, jitter_ms, download_mbps, upload_mbps, server_info
             FROM speed_tests
             ORDER BY id DESC
             LIMIT ?1",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![limit as i64], |r| {
            Ok(SpeedTestRecord {
                id: r.get(0)?,
                tested_at: r.get(1)?,
                ping_ms: r.get(2)?,
                jitter_ms: r.get(3)?,
                download_mbps: r.get(4)?,
                upload_mbps: r.get(5)?,
                server_info: r.get(6)?,
            })
        })
        .ok()
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    pub fn clear_speed_tests(&self) -> Result<(), String> {
        let conn = self.connect()?;
        conn.execute("DELETE FROM speed_tests", [])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn all_recorded_ssids(&self) -> Vec<String> {
        let Ok(conn) = self.connect() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn.prepare("SELECT DISTINCT ssid FROM hourly_usage ORDER BY ssid") {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                for s in rows.flatten() {
                    if !is_junk_ssid(&s) {
                        out.push(s);
                    }
                }
            }
        }
        out
    }

    /// Imports `metadata`/`meta`, `hourly_usage`, and `speed_tests` from a legacy monolithic `app_usage.db`.
    pub fn import_from_legacy_app_db(&self, legacy_path: &Path) -> Result<(), String> {
        if !legacy_path.is_file() {
            return Ok(());
        }
        let src = Connection::open_with_flags(legacy_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;

        let has_table = |name: &str| -> bool {
            src.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                params![name],
                |r| r.get::<_, i32>(0),
            )
            .unwrap_or(0)
                != 0
        };

        let mut dst = self.connect()?;
        let tx = dst
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;

        for meta_tbl in ["metadata", "meta"] {
            if has_table(meta_tbl) {
                if let Ok(mut stmt) = src.prepare(&format!("SELECT key, value FROM {meta_tbl}")) {
                    if let Ok(rows) =
                        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    {
                        for (k, v) in rows.flatten() {
                            if k == "installed_at_ts" {
                                let _ = tx.execute(
                                    "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                                    params![k, v],
                                );
                            } else {
                                let _ = tx.execute(
                                    "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
                                    params![k, v],
                                );
                            }
                        }
                    }
                }
            }
        }

        if has_table("hourly_usage") {
            if let Ok(mut stmt) =
                src.prepare("SELECT hour_ts, ssid, rx_bytes, tx_bytes FROM hourly_usage")
            {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                }) {
                    for (ts, ssid, rx, tx_b) in rows.flatten() {
                        let _ = tx.execute(
                            "INSERT OR IGNORE INTO hourly_usage (hour_ts, ssid, rx_bytes, tx_bytes)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![ts, ssid, rx, tx_b],
                        );
                    }
                }
            }
        }

        if has_table("speed_tests") {
            if let Ok(mut stmt) = src.prepare(
                "SELECT tested_at, ping_ms, jitter_ms, download_mbps, upload_mbps, server_info FROM speed_tests",
            ) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, f64>(2)?,
                        r.get::<_, f64>(3)?,
                        r.get::<_, f64>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                }) {
                    for (t, p, j, d, u, s) in rows.flatten() {
                        let _ = tx.execute(
                            "INSERT INTO speed_tests (tested_at, ping_ms, jitter_ms, download_mbps, upload_mbps, server_info)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            params![t, p, j, d, u, s],
                        );
                    }
                }
            }
        }

        tx.commit().map_err(|e| e.to_string())
    }
}

fn dedup_and_sort_profiles(profiles: Vec<WifiUsageSummary>) -> Vec<WifiUsageSummary> {
    let mut merged: HashMap<String, WifiUsageSummary> = HashMap::new();
    for p in profiles {
        if is_generic_wifi_adapter_alias(&p.profile_name) {
            continue;
        }
        let key = p.profile_name.to_ascii_lowercase();
        match merged.get_mut(&key) {
            Some(ex) => {
                ex.bytes_received = ex.bytes_received.saturating_add(p.bytes_received);
                ex.bytes_sent = ex.bytes_sent.saturating_add(p.bytes_sent);
            }
            None => {
                merged.insert(key, p);
            }
        }
    }
    let mut dedup: Vec<WifiUsageSummary> = merged.into_values().collect();
    dedup.sort_by(|a, b| {
        let ta = a.bytes_received.saturating_add(a.bytes_sent);
        let tb = b.bytes_received.saturating_add(b.bytes_sent);
        tb.cmp(&ta)
    });
    dedup
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_db_roundtrip_range_filter_and_legacy_migration() {
        let pid = std::process::id();
        let tmp = std::env::temp_dir().join(format!("netspeed_netdb_test_{pid}.db"));
        let _ = fs::remove_file(&tmp);
        let db = NetworkUsageDb::open(&tmp).unwrap();

        let installed = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
        let installed_ts = local_date_midnight_ts(installed) + 3600 * 10;
        db.set_installed_at_ts_for_test(installed_ts).unwrap();

        let h14 = local_date_midnight_ts(today) + 3600 * 14;
        let h15 = local_date_midnight_ts(today) + 3600 * 15;
        db.record_deltas(&[
            (h14, "Nina son".to_string(), 1024 * 1024, 512 * 1024),
            (h14, "Nina son".to_string(), 1024 * 1024, 512 * 1024),
            (h15, "CafeWiFi".to_string(), 500_000, 100_000),
            (h14, "EmptyNet".to_string(), 0, 0),
        ])
        .unwrap();

        let (nav_day, res_day) =
            db.query_period_with_bounds(AppTimeframe::Day, today, None, installed, today);
        assert!(!nav_day.can_prev, "Cannot navigate before install date");
        assert!(!nav_day.can_next, "Cannot navigate into future day");
        assert_eq!(res_day.buckets.len(), 24);
        assert_eq!(res_day.buckets[14].bytes_received, 2 * 1024 * 1024);
        assert_eq!(res_day.profiles.len(), 2);

        // Clicked hour 14 range returns ONLY "Nina son"
        let (b_start, b_end, label) = bucket_time_range(AppTimeframe::Day, today, 14).unwrap();
        assert!(label.contains("14:00"));
        let slice_nets = db.query_networks_for_range(b_start, b_end);
        assert_eq!(slice_nets.len(), 1);
        assert_eq!(slice_nets[0].profile_name, "Nina son");
        assert_eq!(slice_nets[0].bytes_received, 2 * 1024 * 1024);

        // Speed test history round-trip + clear
        db.save_speed_test(14.2, 2.1, 185.4, 92.1, "Cloudflare Edge")
            .unwrap();
        let recents = db.recent_speed_tests(5);
        assert_eq!(recents.len(), 1);
        assert!((recents[0].download_mbps - 185.4).abs() < 0.01);
        db.clear_speed_tests().unwrap();
        assert!(db.recent_speed_tests(5).is_empty());

        // Legacy app_usage.db import
        let legacy = std::env::temp_dir().join(format!("netspeed_legacy_app_{pid}.db"));
        let imported_db = std::env::temp_dir().join(format!("netspeed_netdb_imp_{pid}.db"));
        let _ = fs::remove_file(&legacy);
        let _ = fs::remove_file(&imported_db);
        {
            let lc = Connection::open(&legacy).unwrap();
            lc.execute_batch(
                "CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE hourly_usage (hour_ts INTEGER, ssid TEXT, rx_bytes INTEGER, tx_bytes INTEGER);
                 CREATE TABLE speed_tests (id INTEGER PRIMARY KEY, tested_at INTEGER, ping_ms REAL, jitter_ms REAL, download_mbps REAL, upload_mbps REAL, server_info TEXT);
                 INSERT INTO metadata VALUES ('installed_at_ts', '1700000000');
                 INSERT INTO hourly_usage VALUES (1700003600, 'HomeLegacy', 9000, 1000);
                 INSERT INTO speed_tests (tested_at, ping_ms, jitter_ms, download_mbps, upload_mbps, server_info) VALUES (1700003600, 10.0, 1.0, 100.0, 50.0, 'CF');",
            )
            .unwrap();
        }
        let dst = NetworkUsageDb::open(&imported_db).unwrap();
        dst.import_from_legacy_app_db(&legacy).unwrap();
        assert_eq!(dst.installed_at_ts(), 1_700_000_000);
        let imp_nets = dst.query_networks_for_range(1_700_000_000, 1_700_010_000);
        assert_eq!(imp_nets.len(), 1);
        assert_eq!(imp_nets[0].profile_name, "HomeLegacy");
        assert_eq!(dst.recent_speed_tests(5).len(), 1);

        drop(db);
        drop(dst);
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&legacy);
        let _ = fs::remove_file(&imported_db);
    }

    #[test]
    fn reconciles_generic_wifi_ssids_preserving_exact_byte_totals() {
        let pid = std::process::id();
        let tmp = std::env::temp_dir().join(format!("netspeed_netdb_reconcile_{pid}.db"));
        let _ = fs::remove_file(&tmp);
        let db = NetworkUsageDb::open(&tmp).unwrap();

        let h10 = 1_800_000_000i64;
        let h11 = h10 + 3600;
        let h20 = h10 + 3600 * 10;
        db.record_deltas(&[
            (h10, "Nina son".to_string(), 10_000_000, 2_000_000),
            (h10, "Wi-Fi".to_string(), 500_000, 50_000),
            (h11, "Wi-Fi".to_string(), 1_200_000, 120_000),
            (h20, "Jenifer3 5G".to_string(), 4_000_000, 400_000),
            (h20, "No Active Adapter".to_string(), 1_000, 2_000),
        ])
        .unwrap();

        let expected_rx = 10_000_000 + 500_000 + 1_200_000 + 4_000_000 + 1_000;
        let expected_tx = 2_000_000 + 50_000 + 120_000 + 400_000 + 2_000;

        let merged = db.reconcile_generic_wifi_ssids(Some("Nina son")).unwrap();
        assert_eq!(merged, 3);

        let nets = db.query_networks_for_range(h10 - 3600, h20 + 7200);
        assert_eq!(nets.len(), 2);
        assert_eq!(nets[0].profile_name, "Nina son");
        assert_eq!(nets[0].bytes_received, 10_000_000 + 500_000 + 1_200_000);
        assert_eq!(nets[0].bytes_sent, 2_000_000 + 50_000 + 120_000);
        assert_eq!(nets[1].profile_name, "Jenifer3 5G");
        assert_eq!(nets[1].bytes_received, 4_000_000 + 1_000);
        assert_eq!(nets[1].bytes_sent, 400_000 + 2_000);

        let sum_rx: u64 = nets.iter().map(|n| n.bytes_received).sum();
        let sum_tx: u64 = nets.iter().map(|n| n.bytes_sent).sum();
        assert_eq!(sum_rx, expected_rx);
        assert_eq!(sum_tx, expected_tx);

        drop(db);
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn drill_down_period_maps_year_month_and_week_bars_accurately() {
        let installed = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();

        // Year -> November (index 10): even though Nov 1 < installed (Nov 24), November overlaps [installed, today]!
        let (tf_m, anc_m) =
            drill_down_period(AppTimeframe::Year, today, 10, installed, today).unwrap();
        assert_eq!(tf_m, AppTimeframe::Month);
        assert_eq!(anc_m.year(), 2026);
        assert_eq!(anc_m.month(), 11);

        // Year -> December (index 11) is in the future -> None
        assert!(drill_down_period(AppTimeframe::Year, today, 11, installed, today).is_none());

        // Month (Nov 2026) -> Nov 25 (index 24)
        let (tf_d, anc_d) =
            drill_down_period(AppTimeframe::Month, anc_m, 24, installed, today).unwrap();
        assert_eq!(tf_d, AppTimeframe::Day);
        assert_eq!(anc_d, NaiveDate::from_ymd_opt(2026, 11, 25).unwrap());

        // Month -> Nov 28 (index 27, future) -> None
        assert!(drill_down_period(AppTimeframe::Month, anc_m, 27, installed, today).is_none());

        // Week (Mon Nov 23 .. Sun Nov 29) -> Tue Nov 24 (index 1)
        let (tf_wd, anc_wd) =
            drill_down_period(AppTimeframe::Week, today, 1, installed, today).unwrap();
        assert_eq!(tf_wd, AppTimeframe::Day);
        assert_eq!(anc_wd, NaiveDate::from_ymd_opt(2026, 11, 24).unwrap());

        // Day -> already finest hourly view -> None
        assert!(drill_down_period(AppTimeframe::Day, today, 12, installed, today).is_none());
    }
}
