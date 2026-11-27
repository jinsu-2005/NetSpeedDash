use crate::config::AppConfig;
use crate::db::UsageViewResult;
use crate::network::wifi_ssid::{is_junk_ssid, UsageBucket, WifiUsageSummary};
use chrono::{Duration, Local, NaiveDate};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsWindow {
    Today,
    SevenDays,
    ThirtyDays,
    Custom { start: NaiveDate, end: NaiveDate },
}

impl WindowsWindow {
    pub fn id(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::SevenDays => "7d",
            Self::ThirtyDays => "30d",
            Self::Custom { .. } => "custom",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "today" => Self::Today,
            "7d" => Self::SevenDays,
            "custom" => {
                let today = Local::now().date_naive();
                Self::Custom {
                    start: today - Duration::days(6),
                    end: today,
                }
            }
            _ => Self::ThirtyDays,
        }
    }

    /// Clamps any user-supplied `[start, end]` range strictly inside Windows' 30-day SRUM window
    /// `[today - 29 days, today]` and guarantees `start <= end`.
    pub fn clamped_custom(today: NaiveDate, start: NaiveDate, end: NaiveDate) -> Self {
        let min_date = today - Duration::days(29);
        let mut s = start.clamp(min_date, today);
        let mut e = end.clamp(min_date, today);
        if s > e {
            std::mem::swap(&mut s, &mut e);
        }
        Self::Custom { start: s, end: e }
    }
}

#[derive(Debug, Clone)]
pub struct DailyUsageRow {
    pub date: String,
    pub ssid: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub is_connected: bool,
    pub signal_bars: u8,
    pub link_mbps: f64,
}

#[derive(Debug, Clone)]
pub struct HourlyUsageRow {
    pub date: String,
    pub hour: u32,
    pub ssid: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

pub struct WindowsUsageDb {
    path: PathBuf,
}

impl WindowsUsageDb {
    pub fn default_path() -> PathBuf {
        AppConfig::data_dir().join("windows_usage.db")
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
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000;
             PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS daily_usage (
                 date TEXT NOT NULL,
                 ssid TEXT NOT NULL,
                 rx_bytes INTEGER NOT NULL DEFAULT 0,
                 tx_bytes INTEGER NOT NULL DEFAULT 0,
                 is_connected INTEGER NOT NULL DEFAULT 0,
                 signal_bars INTEGER NOT NULL DEFAULT 0,
                 link_mbps REAL NOT NULL DEFAULT 0.0,
                 updated_at INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (date, ssid)
             );
             CREATE INDEX IF NOT EXISTS idx_win_daily_date ON daily_usage(date);
             CREATE TABLE IF NOT EXISTS today_hourly (
                 date TEXT NOT NULL,
                 hour INTEGER NOT NULL,
                 ssid TEXT NOT NULL,
                 rx_bytes INTEGER NOT NULL DEFAULT 0,
                 tx_bytes INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (date, hour, ssid)
             );
             CREATE TABLE IF NOT EXISTS windows_app_daily (
                 date TEXT NOT NULL,
                 app_id_key TEXT NOT NULL,
                 display_name TEXT NOT NULL,
                 exe_path TEXT NOT NULL DEFAULT '',
                 rx_bytes INTEGER NOT NULL DEFAULT 0,
                 tx_bytes INTEGER NOT NULL DEFAULT 0,
                 updated_at INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (date, app_id_key)
             );
             CREATE INDEX IF NOT EXISTS idx_win_app_date ON windows_app_daily(date);",
        )
        .map_err(|e| e.to_string())?;
        Ok(db)
    }

    fn connect(&self) -> Result<Connection, String> {
        let conn = Connection::open(&self.path).map_err(|e| e.to_string())?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(3000));
        let _ = conn.execute_batch("PRAGMA temp_store = MEMORY;");
        Ok(conn)
    }

    pub fn upsert_snapshot(
        &self,
        daily_rows: &[DailyUsageRow],
        hourly_date: &str,
        hourly_rows: &[HourlyUsageRow],
    ) -> Result<(), String> {
        let mut conn = self.connect()?;
        let now_ts = Local::now().timestamp();
        let cutoff = (Local::now().date_naive() - Duration::days(35))
            .format("%Y-%m-%d")
            .to_string();

        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM daily_usage WHERE date < ?1", params![cutoff])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM today_hourly", [])
            .map_err(|e| e.to_string())?;

        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO daily_usage (date, ssid, rx_bytes, tx_bytes, is_connected, signal_bars, link_mbps, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(date, ssid) DO UPDATE SET
                        rx_bytes = excluded.rx_bytes,
                        tx_bytes = excluded.tx_bytes,
                        is_connected = excluded.is_connected,
                        signal_bars = excluded.signal_bars,
                        link_mbps = excluded.link_mbps,
                        updated_at = excluded.updated_at",
                )
                .map_err(|e| e.to_string())?;

            for row in daily_rows {
                stmt.execute(params![
                    row.date,
                    row.ssid,
                    row.rx_bytes as i64,
                    row.tx_bytes as i64,
                    i32::from(row.is_connected),
                    i32::from(row.signal_bars),
                    row.link_mbps,
                    now_ts,
                ])
                .map_err(|e| e.to_string())?;
            }
        }

        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO today_hourly (date, hour, ssid, rx_bytes, tx_bytes)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(date, hour, ssid) DO UPDATE SET
                        rx_bytes = excluded.rx_bytes,
                        tx_bytes = excluded.tx_bytes",
                )
                .map_err(|e| e.to_string())?;

            for hr in hourly_rows {
                if hr.date == hourly_date {
                    stmt.execute(params![
                        hr.date,
                        hr.hour as i64,
                        hr.ssid,
                        hr.rx_bytes as i64,
                        hr.tx_bytes as i64,
                    ])
                    .map_err(|e| e.to_string())?;
                }
            }
        }

        tx.commit().map_err(|e| e.to_string())
    }

    pub fn upsert_app_daily(
        &self,
        rows: &[(String, String, String, String, u64, u64)],
    ) -> Result<(), String> {
        let mut conn = self.connect()?;
        let now_ts = Local::now().timestamp();
        let cutoff = (Local::now().date_naive() - Duration::days(35))
            .format("%Y-%m-%d")
            .to_string();

        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM windows_app_daily WHERE date < ?1",
            params![cutoff],
        )
        .map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO windows_app_daily
                     (date, app_id_key, display_name, exe_path, rx_bytes, tx_bytes, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(date, app_id_key) DO UPDATE SET
                        display_name = excluded.display_name,
                        exe_path = excluded.exe_path,
                        rx_bytes = excluded.rx_bytes,
                        tx_bytes = excluded.tx_bytes,
                        updated_at = excluded.updated_at",
                )
                .map_err(|e| e.to_string())?;

            for (date, app_id_key, display_name, exe_path, rx, tx_bytes) in rows {
                if (*rx == 0 && *tx_bytes == 0) || app_id_key.trim().is_empty() {
                    continue;
                }
                stmt.execute(params![
                    date,
                    app_id_key,
                    display_name,
                    exe_path,
                    *rx as i64,
                    *tx_bytes as i64,
                    now_ts,
                ])
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn today_and_yesterday_totals(&self) -> (u64, u64, [u64; 4]) {
        let today = Local::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();
        let yest_str = (today - Duration::days(1)).format("%Y-%m-%d").to_string();
        let Ok(conn) = self.connect() else {
            return (0, 0, [0; 4]);
        };
        let sum_day = |ds: &str| -> u64 {
            conn.query_row(
                "SELECT COALESCE(SUM(rx_bytes + tx_bytes), 0) FROM daily_usage WHERE date = ?1",
                params![ds],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as u64
        };
        let today_tot = sum_day(&today_str);
        let yest_tot = sum_day(&yest_str);
        let mut bars = [0u64; 4];
        for i in 0..4 {
            let ds = (today - Duration::days((3 - i) as i64))
                .format("%Y-%m-%d")
                .to_string();
            bars[i] = sum_day(&ds);
        }
        (today_tot, yest_tot, bars)
    }

    /// Queries strictly the Wi-Fi breakdown (`> 0 bytes`) for a clicked bar in Windows Tracker.
    pub fn query_profiles_for_bucket(
        &self,
        window: WindowsWindow,
        bucket_idx: usize,
    ) -> Option<(String, Vec<WifiUsageSummary>)> {
        self.query_profiles_for_bucket_on_date(window, Local::now().date_naive(), bucket_idx)
    }

    pub fn query_profiles_for_bucket_on_date(
        &self,
        window: WindowsWindow,
        today: NaiveDate,
        bucket_idx: usize,
    ) -> Option<(String, Vec<WifiUsageSummary>)> {
        let conn = self.connect().ok()?;
        match window {
            WindowsWindow::Today => {
                if bucket_idx >= 24 {
                    return None;
                }
                let ds = today.format("%Y-%m-%d").to_string();
                let label = format!("{}  {:02}:00–{:02}:00", today.format("%b %d"), bucket_idx, (bucket_idx + 1) % 24);
                let mut profiles = Vec::new();
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT ssid, SUM(rx_bytes), SUM(tx_bytes)
                     FROM today_hourly
                     WHERE date = ?1 AND hour = ?2
                     GROUP BY ssid
                     HAVING (SUM(rx_bytes) + SUM(tx_bytes)) > 0
                     ORDER BY (SUM(rx_bytes) + SUM(tx_bytes)) DESC",
                ) {
                    if let Ok(rows) = stmt.query_map(params![ds, bucket_idx as i64], |r| {
                        Ok(WifiUsageSummary {
                            profile_name: r.get(0)?,
                            bytes_received: r.get::<_, i64>(1)?.max(0) as u64,
                            bytes_sent: r.get::<_, i64>(2)?.max(0) as u64,
                            is_connected: false,
                            signal_bars: 0,
                            link_speed_mbps: 0.0,
                        })
                    }) {
                        profiles.extend(rows.flatten());
                    }
                }
                Some((label, profiles))
            }
            WindowsWindow::SevenDays | WindowsWindow::ThirtyDays | WindowsWindow::Custom { .. } => {
                let (s_date, _e_date, label) =
                    Self::bucket_date_range_for_date(window, today, bucket_idx)?;
                let mut profiles = Vec::new();
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT ssid, SUM(rx_bytes), SUM(tx_bytes), MAX(is_connected), MAX(signal_bars), MAX(link_mbps)
                     FROM daily_usage
                     WHERE date = ?1
                     GROUP BY ssid
                     HAVING (SUM(rx_bytes) + SUM(tx_bytes)) > 0
                     ORDER BY (SUM(rx_bytes) + SUM(tx_bytes)) DESC",
                ) {
                    if let Ok(rows) = stmt.query_map(params![s_date], |r| {
                        Ok(WifiUsageSummary {
                            profile_name: r.get(0)?,
                            bytes_received: r.get::<_, i64>(1)?.max(0) as u64,
                            bytes_sent: r.get::<_, i64>(2)?.max(0) as u64,
                            is_connected: r.get::<_, i32>(3)? != 0,
                            signal_bars: r.get::<_, i32>(4)?.clamp(0, 5) as u8,
                            link_speed_mbps: r.get::<_, f64>(5)?,
                        })
                    }) {
                        profiles.extend(rows.flatten());
                    }
                }
                Some((label, profiles))
            }
        }
    }

    pub fn bucket_date_range_for_date(
        window: WindowsWindow,
        today: NaiveDate,
        bucket_idx: usize,
    ) -> Option<(String, String, String)> {
        match window {
            WindowsWindow::Today => {
                if bucket_idx >= 24 {
                    return None;
                }
                let ds = today.format("%Y-%m-%d").to_string();
                let label = format!("{} {:02}:00", today.format("%b %d"), bucket_idx);
                Some((ds.clone(), ds, label))
            }
            WindowsWindow::SevenDays => {
                if bucket_idx >= 7 {
                    return None;
                }
                let start = today - Duration::days(6);
                let d = start + Duration::days(bucket_idx as i64);
                let ds = d.format("%Y-%m-%d").to_string();
                Some((ds.clone(), ds, d.format("%a, %b %d").to_string()))
            }
            WindowsWindow::ThirtyDays => {
                if bucket_idx >= 30 {
                    return None;
                }
                let start = today - Duration::days(29);
                let d = start + Duration::days(bucket_idx as i64);
                let ds = d.format("%Y-%m-%d").to_string();
                Some((ds.clone(), ds, d.format("%b %d, %Y").to_string()))
            }
            WindowsWindow::Custom { start, end } => {
                let WindowsWindow::Custom { start: s, end: e } =
                    WindowsWindow::clamped_custom(today, start, end)
                else {
                    return None;
                };
                let count = ((e - s).num_days() + 1).clamp(1, 30) as usize;
                if bucket_idx >= count {
                    return None;
                }
                let d = s + Duration::days(bucket_idx as i64);
                let ds = d.format("%Y-%m-%d").to_string();
                Some((ds.clone(), ds, d.format("%b %d, %Y").to_string()))
            }
        }
    }

    pub fn query_window(&self, window: WindowsWindow, filter_ssid: Option<&str>) -> UsageViewResult {
        self.query_window_for_date(Local::now().date_naive(), window, filter_ssid)
    }

    pub fn query_window_for_date(
        &self,
        today: NaiveDate,
        window: WindowsWindow,
        filter_ssid: Option<&str>,
    ) -> UsageViewResult {
        let Ok(conn) = self.connect() else {
            return UsageViewResult::default();
        };

        let filter_clean = filter_ssid.map(str::trim).filter(|s| !s.is_empty());

        match window {
            WindowsWindow::Today => {
                let today_str = today.format("%Y-%m-%d").to_string();
                let mut buckets: Vec<UsageBucket> = (0..24)
                    .map(|h| UsageBucket {
                        label: format!("{h:02}:00"),
                        bytes_received: 0,
                        bytes_sent: 0,
                    })
                    .collect();

                if let Some(target) = filter_clean {
                    if let Ok(mut stmt) = conn.prepare(
                        "SELECT hour, SUM(rx_bytes), SUM(tx_bytes)
                         FROM today_hourly
                         WHERE date = ?1 AND LOWER(ssid) = LOWER(?2)
                         GROUP BY hour",
                    ) {
                        if let Ok(rows) = stmt.query_map(params![today_str, target], |r| {
                            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
                        }) {
                            for row in rows.flatten() {
                                if let Some(b) = buckets.get_mut(row.0.clamp(0, 23) as usize) {
                                    b.bytes_received = b.bytes_received.saturating_add(row.1.max(0) as u64);
                                    b.bytes_sent = b.bytes_sent.saturating_add(row.2.max(0) as u64);
                                }
                            }
                        }
                    }
                } else if let Ok(mut stmt) = conn.prepare(
                    "SELECT hour, SUM(rx_bytes), SUM(tx_bytes)
                     FROM today_hourly
                     WHERE date = ?1
                     GROUP BY hour",
                ) {
                    if let Ok(rows) = stmt.query_map(params![today_str], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
                    }) {
                        for row in rows.flatten() {
                            if let Some(b) = buckets.get_mut(row.0.clamp(0, 23) as usize) {
                                b.bytes_received = b.bytes_received.saturating_add(row.1.max(0) as u64);
                                b.bytes_sent = b.bytes_sent.saturating_add(row.2.max(0) as u64);
                            }
                        }
                    }
                }

                let mut meta_map: HashMap<String, (bool, u8, f64)> = HashMap::new();
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT ssid, is_connected, signal_bars, link_mbps
                     FROM daily_usage
                     WHERE date = ?1",
                ) {
                    if let Ok(rows) = stmt.query_map(params![today_str], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i32>(1)? != 0,
                            r.get::<_, i32>(2)?.clamp(0, 5) as u8,
                            r.get::<_, f64>(3)?,
                        ))
                    }) {
                        for row in rows.flatten() {
                            meta_map.insert(row.0.to_ascii_lowercase(), (row.1, row.2, row.3));
                        }
                    }
                }

                let mut profiles = Vec::new();
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT ssid, SUM(rx_bytes) AS rx, SUM(tx_bytes) AS tx
                     FROM today_hourly
                     WHERE date = ?1
                     GROUP BY ssid
                     HAVING (SUM(rx_bytes) + SUM(tx_bytes)) > 0
                     ORDER BY (SUM(rx_bytes) + SUM(tx_bytes)) DESC",
                ) {
                    if let Ok(rows) = stmt.query_map(params![today_str], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?.max(0) as u64,
                            r.get::<_, i64>(2)?.max(0) as u64,
                        ))
                    }) {
                        for (ssid, rx, tx) in rows.flatten() {
                            let (conn_flag, sig, link) = meta_map
                                .get(&ssid.to_ascii_lowercase())
                                .copied()
                                .unwrap_or((false, 0, 0.0));
                            profiles.push(WifiUsageSummary {
                                profile_name: ssid,
                                is_connected: conn_flag,
                                signal_bars: sig,
                                link_speed_mbps: link,
                                bytes_received: rx,
                                bytes_sent: tx,
                            });
                        }
                    }
                }

                let (tot_rx, tot_tx) = buckets.iter().fold((0u64, 0u64), |(r, t), b| {
                    (r.saturating_add(b.bytes_received), t.saturating_add(b.bytes_sent))
                });

                UsageViewResult {
                    buckets,
                    profiles,
                    total_received: tot_rx,
                    total_sent: tot_tx,
                }
            }
            WindowsWindow::SevenDays | WindowsWindow::ThirtyDays | WindowsWindow::Custom { .. } => {
                let (start, end) = match window {
                    WindowsWindow::SevenDays => (today - Duration::days(6), today),
                    WindowsWindow::ThirtyDays => (today - Duration::days(29), today),
                    WindowsWindow::Custom { start, end } => {
                        match WindowsWindow::clamped_custom(today, start, end) {
                            WindowsWindow::Custom { start: s, end: e } => (s, e),
                            _ => (today - Duration::days(29), today),
                        }
                    }
                    WindowsWindow::Today => unreachable!(),
                };
                let n = ((end - start).num_days() + 1).clamp(1, 30);
                let start_str = start.format("%Y-%m-%d").to_string();
                let end_str = end.format("%Y-%m-%d").to_string();

                let mut date_to_idx = HashMap::with_capacity(n as usize);
                let mut buckets = Vec::with_capacity(n as usize);
                for offset in 0..n {
                    let d = start + Duration::days(offset);
                    date_to_idx.insert(d.format("%Y-%m-%d").to_string(), offset as usize);
                    buckets.push(UsageBucket {
                        label: d.format("%b %d").to_string(),
                        bytes_received: 0,
                        bytes_sent: 0,
                    });
                }

                if let Some(target) = filter_clean {
                    if let Ok(mut stmt) = conn.prepare(
                        "SELECT date, SUM(rx_bytes), SUM(tx_bytes)
                         FROM daily_usage
                         WHERE date >= ?1 AND date <= ?2 AND LOWER(ssid) = LOWER(?3)
                         GROUP BY date",
                    ) {
                        if let Ok(rows) = stmt.query_map(params![start_str, end_str, target], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
                        }) {
                            for (d_str, rx, tx) in rows.flatten() {
                                if let Some(&idx) = date_to_idx.get(&d_str) {
                                    buckets[idx].bytes_received = buckets[idx].bytes_received.saturating_add(rx.max(0) as u64);
                                    buckets[idx].bytes_sent = buckets[idx].bytes_sent.saturating_add(tx.max(0) as u64);
                                }
                            }
                        }
                    }
                } else if let Ok(mut stmt) = conn.prepare(
                    "SELECT date, SUM(rx_bytes), SUM(tx_bytes)
                     FROM daily_usage
                     WHERE date >= ?1 AND date <= ?2
                     GROUP BY date",
                ) {
                    if let Ok(rows) = stmt.query_map(params![start_str, end_str], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
                    }) {
                        for (d_str, rx, tx) in rows.flatten() {
                            if let Some(&idx) = date_to_idx.get(&d_str) {
                                buckets[idx].bytes_received = buckets[idx].bytes_received.saturating_add(rx.max(0) as u64);
                                buckets[idx].bytes_sent = buckets[idx].bytes_sent.saturating_add(tx.max(0) as u64);
                            }
                        }
                    }
                }

                let mut profiles = Vec::new();
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT ssid, SUM(rx_bytes), SUM(tx_bytes), MAX(is_connected), MAX(signal_bars), MAX(link_mbps)
                     FROM daily_usage
                     WHERE date >= ?1 AND date <= ?2
                     GROUP BY ssid
                     HAVING (SUM(rx_bytes) + SUM(tx_bytes)) > 0
                     ORDER BY MAX(is_connected) DESC, (SUM(rx_bytes) + SUM(tx_bytes)) DESC",
                ) {
                    if let Ok(rows) = stmt.query_map(params![start_str, end_str], |r| {
                        Ok(WifiUsageSummary {
                            profile_name: r.get(0)?,
                            bytes_received: r.get::<_, i64>(1)?.max(0) as u64,
                            bytes_sent: r.get::<_, i64>(2)?.max(0) as u64,
                            is_connected: r.get::<_, i32>(3)? != 0,
                            signal_bars: r.get::<_, i32>(4)?.clamp(0, 5) as u8,
                            link_speed_mbps: r.get::<_, f64>(5)?,
                        })
                    }) {
                        profiles.extend(rows.flatten());
                    }
                }

                let (tot_rx, tot_tx) = buckets.iter().fold((0u64, 0u64), |(r, t), b| {
                    (r.saturating_add(b.bytes_received), t.saturating_add(b.bytes_sent))
                });

                UsageViewResult {
                    buckets,
                    profiles,
                    total_received: tot_rx,
                    total_sent: tot_tx,
                }
            }
        }
    }

    pub fn all_recorded_ssids(&self) -> Vec<String> {
        let Ok(conn) = self.connect() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn.prepare("SELECT DISTINCT ssid FROM daily_usage ORDER BY ssid") {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_db_30day_slicing_including_clamped_custom_and_zero_byte_filtering() {
        let tmp = std::env::temp_dir().join(format!("netspeed_windb_test_{}.db", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let db = WindowsUsageDb::open(&tmp).unwrap();

        let daily = vec![
            DailyUsageRow {
                date: "2026-11-23".to_string(),
                ssid: "Nina son".to_string(),
                rx_bytes: 500_000,
                tx_bytes: 100_000,
                is_connected: true,
                signal_bars: 4,
                link_mbps: 216.0,
            },
            DailyUsageRow {
                date: "2026-11-10".to_string(),
                ssid: "OldCafe".to_string(),
                rx_bytes: 2_000_000,
                tx_bytes: 250_000,
                is_connected: false,
                signal_bars: 0,
                link_mbps: 0.0,
            },
            DailyUsageRow {
                date: "2026-11-22".to_string(),
                ssid: "ZeroWifi".to_string(),
                rx_bytes: 0,
                tx_bytes: 0,
                is_connected: false,
                signal_bars: 0,
                link_mbps: 0.0,
            },
        ];
        let hourly = vec![HourlyUsageRow {
            date: "2026-11-23".to_string(),
            hour: 14,
            ssid: "Nina son".to_string(),
            rx_bytes: 500_000,
            tx_bytes: 100_000,
        }];

        db.upsert_snapshot(&daily, "2026-11-23", &hourly).unwrap();

        let anchor = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
        let seven = db.query_window_for_date(anchor, WindowsWindow::SevenDays, None);
        assert_eq!(seven.profiles.len(), 1);
        assert_eq!(seven.profiles[0].profile_name, "Nina son");
        assert_eq!(seven.total_received, 500_000);
        assert_eq!(seven.total_sent, 100_000);

        let thirty = db.query_window_for_date(anchor, WindowsWindow::ThirtyDays, None);
        assert_eq!(thirty.profiles.len(), 2);
        assert_eq!(thirty.total_received, 2_500_000);

        // Custom range strictly inside 30-day store
        let custom = WindowsWindow::clamped_custom(
            anchor,
            NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
        );
        let custom_res = db.query_window_for_date(anchor, custom, None);
        assert_eq!(custom_res.buckets.len(), 4);
        assert_eq!(custom_res.profiles.len(), 1);
        assert_eq!(custom_res.profiles[0].profile_name, "OldCafe");
        assert_eq!(custom_res.total_received, 2_000_000);

        // Custom range earlier than 30 days clamps cleanly to [today-29, today]
        let clamped = WindowsWindow::clamped_custom(
            anchor,
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
        );
        let clamped_res = db.query_window_for_date(anchor, clamped, None);
        assert_eq!(clamped_res.buckets.len(), 30);

        let today = db.query_window_for_date(anchor, WindowsWindow::Today, None);
        assert_eq!(today.buckets.len(), 24);
        assert_eq!(today.buckets[14].bytes_received, 500_000);

        // Clicked bar breakdown returns >0-byte networks on that day
        let (_, day_profiles) = db
            .query_profiles_for_bucket_on_date(WindowsWindow::SevenDays, anchor, 6)
            .unwrap();
        assert_eq!(day_profiles.len(), 1);
        assert_eq!(day_profiles[0].profile_name, "Nina son");

        drop(db);
        let _ = fs::remove_file(&tmp);
    }
}
