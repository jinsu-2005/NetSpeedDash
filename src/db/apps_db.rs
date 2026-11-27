use crate::config::AppConfig;
use crate::db::AppUsageRow;
use crate::network::wifi_ssid::{is_generic_wifi_adapter_alias, is_junk_ssid};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Purpose-separated SQLite WAL store (`apps_usage.db`) holding per-application ETW accounting
/// so heavy app queries never contend with taskbar 1s samples or network totals.
pub struct AppsUsageDb {
    path: PathBuf,
}

impl AppsUsageDb {
    pub fn default_path() -> PathBuf {
        AppConfig::data_dir().join("apps_usage.db")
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
             CREATE TABLE IF NOT EXISTS apps (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 exe_name TEXT NOT NULL,
                 exe_path TEXT NOT NULL DEFAULT '',
                 display_name TEXT NOT NULL DEFAULT '',
                 UNIQUE(exe_name, exe_path)
             );
             CREATE TABLE IF NOT EXISTS app_usage_buckets (
                 bucket_ts INTEGER NOT NULL,
                 app_id INTEGER NOT NULL,
                 ssid TEXT NOT NULL DEFAULT '',
                 rx_bytes INTEGER NOT NULL DEFAULT 0,
                 tx_bytes INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (bucket_ts, app_id, ssid),
                 FOREIGN KEY (app_id) REFERENCES apps(id) ON DELETE CASCADE
             );
             CREATE INDEX IF NOT EXISTS idx_aub_bucket ON app_usage_buckets(bucket_ts);
             CREATE INDEX IF NOT EXISTS idx_aub_ssid_bucket ON app_usage_buckets(ssid, bucket_ts);",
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

    pub fn record_app_deltas(
        &self,
        entries: &[(i64, String, String, String, String, u64, u64)],
    ) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let res = (|| -> Result<(), String> {
            let mut conn = self.connect()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            {
                let mut app_cache: HashMap<(String, String), i64> = HashMap::new();
                let mut upsert_app = tx
                    .prepare(
                        "INSERT INTO apps (exe_name, exe_path, display_name)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(exe_name, exe_path) DO UPDATE SET
                            display_name = CASE
                                WHEN excluded.display_name <> '' THEN excluded.display_name
                                ELSE apps.display_name
                            END",
                    )
                    .map_err(|e| e.to_string())?;
                let mut select_app_id = tx
                    .prepare("SELECT id FROM apps WHERE exe_name = ?1 AND exe_path = ?2")
                    .map_err(|e| e.to_string())?;
                let mut upsert_usage = tx
                    .prepare(
                        "INSERT INTO app_usage_buckets (bucket_ts, app_id, ssid, rx_bytes, tx_bytes)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(bucket_ts, app_id, ssid) DO UPDATE SET
                            rx_bytes = rx_bytes + excluded.rx_bytes,
                            tx_bytes = tx_bytes + excluded.tx_bytes",
                    )
                    .map_err(|e| e.to_string())?;

                for (bucket_ts, exe_name, exe_path, display_name, ssid, rx, tx_bytes) in entries {
                    if (*rx == 0 && *tx_bytes == 0)
                        || exe_name.trim().is_empty()
                        || ssid.trim().is_empty()
                    {
                        continue;
                    }
                    let key = (exe_name.clone(), exe_path.clone());
                    let app_id = if let Some(&id) = app_cache.get(&key) {
                        id
                    } else {
                        let clean_disp = if display_name.trim().is_empty() {
                            exe_name.as_str()
                        } else {
                            display_name.as_str()
                        };
                        upsert_app
                            .execute(params![exe_name, exe_path, clean_disp])
                            .map_err(|e| e.to_string())?;
                        let id: i64 = select_app_id
                            .query_row(params![exe_name, exe_path], |r| r.get(0))
                            .map_err(|e| e.to_string())?;
                        app_cache.insert(key, id);
                        id
                    };
                    upsert_usage
                        .execute(params![
                            bucket_ts,
                            app_id,
                            ssid.trim(),
                            *rx as i64,
                            *tx_bytes as i64
                        ])
                        .map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())
        })();
        crate::db::release_sqlite_heap_memory();
        res
    }

    /// Atomically merges generic adapter-alias buckets (`"Wi-Fi"`, `"WLAN"`, `"No Active Adapter"`)
    /// into the matching/nearest real Wi-Fi SSID while preserving 100% of per-app byte totals.
    pub fn reconcile_generic_wifi_ssids(
        &self,
        hour_ssid_hints: &HashMap<i64, String>,
        fallback_ssid: Option<&str>,
    ) -> Result<usize, String> {
        let mut conn = self.connect()?;
        let mut generic_rows: Vec<(i64, i64, String, u64, u64)> = Vec::new();
        let mut real_rows: Vec<(i64, String, u64)> = Vec::new();
        let mut real_totals: HashMap<String, (String, u64)> = HashMap::new();

        {
            let mut stmt = conn
                .prepare("SELECT bucket_ts, app_id, ssid, rx_bytes, tx_bytes FROM app_usage_buckets")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?.max(0) as u64,
                        r.get::<_, i64>(4)?.max(0) as u64,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows.flatten() {
                let (ts, app_id, ssid, rx, tx) = row;
                if is_generic_wifi_adapter_alias(&ssid) {
                    generic_rows.push((ts, app_id, ssid, rx, tx));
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
                hour_ssid_hints.values().next().cloned()
            })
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
                    "INSERT INTO app_usage_buckets (bucket_ts, app_id, ssid, rx_bytes, tx_bytes)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(bucket_ts, app_id, ssid) DO UPDATE SET
                        rx_bytes = rx_bytes + excluded.rx_bytes,
                        tx_bytes = tx_bytes + excluded.tx_bytes",
                )
                .map_err(|e| e.to_string())?;
            let mut del = tx
                .prepare(
                    "DELETE FROM app_usage_buckets WHERE bucket_ts = ?1 AND app_id = ?2 AND ssid = ?3",
                )
                .map_err(|e| e.to_string())?;

            for (g_ts, app_id, g_ssid, g_rx, g_tx) in &generic_rows {
                let target = hour_ssid_hints
                    .get(g_ts)
                    .cloned()
                    .or_else(|| {
                        real_rows
                            .iter()
                            .filter(|(ts, _, _)| *ts == *g_ts)
                            .max_by_key(|(_, _, tot)| *tot)
                            .map(|(_, s, _)| s.clone())
                    })
                    .or_else(|| {
                        real_rows
                            .iter()
                            .filter(|(ts, _, _)| (*ts - *g_ts).abs() <= 7 * 86_400)
                            .min_by(|(ts_a, _, tot_a), (ts_b, _, tot_b)| {
                                let da = (*ts_a - *g_ts).abs();
                                let db = (*ts_b - *g_ts).abs();
                                da.cmp(&db).then_with(|| tot_b.cmp(tot_a))
                            })
                            .map(|(_, s, _)| s.clone())
                    })
                    .unwrap_or_else(|| global_ssid.clone());

                if *g_rx > 0 || *g_tx > 0 {
                    upsert
                        .execute(params![g_ts, app_id, &target, *g_rx as i64, *g_tx as i64])
                        .map_err(|e| e.to_string())?;
                }
                del.execute(params![g_ts, app_id, g_ssid])
                    .map_err(|e| e.to_string())?;
                merged_count += 1;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        crate::db::release_sqlite_heap_memory();
        Ok(merged_count)
    }

    pub fn query_apps_for_range(
        &self,
        start_ts: i64,
        end_ts: i64,
        filter_ssid: Option<&str>,
    ) -> Vec<AppUsageRow> {
        let Ok(conn) = self.connect() else {
            return Vec::new();
        };
        let filter_clean = filter_ssid.map(str::trim).filter(|s| !s.is_empty());
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<AppUsageRow> {
            let exe_name: String = r.get(0)?;
            let display_raw: String = r.get(1)?;
            let exe_path: String = r.get(2)?;
            let rx = r.get::<_, i64>(3)?.max(0) as u64;
            let tx = r.get::<_, i64>(4)?.max(0) as u64;
            let display_name = if display_raw.trim().is_empty() {
                exe_name.clone()
            } else {
                display_raw
            };
            Ok(AppUsageRow {
                exe_name,
                display_name,
                exe_path,
                rx_bytes: rx,
                tx_bytes: tx,
            })
        };

        if let Some(target) = filter_clean {
            let Ok(mut stmt) = conn.prepare(
                "SELECT a.exe_name, a.display_name, a.exe_path, SUM(u.rx_bytes) AS rx, SUM(u.tx_bytes) AS tx
                 FROM app_usage_buckets u
                 JOIN apps a ON a.id = u.app_id
                 WHERE u.bucket_ts >= ?1 AND u.bucket_ts < ?2 AND LOWER(u.ssid) = LOWER(?3)
                 GROUP BY a.id
                 HAVING (SUM(u.rx_bytes) + SUM(u.tx_bytes)) > 0
                 ORDER BY (SUM(u.rx_bytes) + SUM(u.tx_bytes)) DESC
                 LIMIT 100",
            ) else {
                return Vec::new();
            };
            stmt.query_map(params![start_ts, end_ts, target], map_row)
                .ok()
                .map(|rows| rows.flatten().collect())
                .unwrap_or_default()
        } else {
            let Ok(mut stmt) = conn.prepare(
                "SELECT a.exe_name, a.display_name, a.exe_path, SUM(u.rx_bytes) AS rx, SUM(u.tx_bytes) AS tx
                 FROM app_usage_buckets u
                 JOIN apps a ON a.id = u.app_id
                 WHERE u.bucket_ts >= ?1 AND u.bucket_ts < ?2
                 GROUP BY a.id
                 HAVING (SUM(u.rx_bytes) + SUM(u.tx_bytes)) > 0
                 ORDER BY (SUM(u.rx_bytes) + SUM(u.tx_bytes)) DESC
                 LIMIT 100",
            ) else {
                return Vec::new();
            };
            stmt.query_map(params![start_ts, end_ts], map_row)
                .ok()
                .map(|rows| rows.flatten().collect())
                .unwrap_or_default()
        }
    }

    pub fn has_any_app_data(&self) -> bool {
        let Ok(conn) = self.connect() else {
            return false;
        };
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM app_usage_buckets WHERE rx_bytes > 0 OR tx_bytes > 0 LIMIT 1)",
            [],
            |r| r.get::<_, i32>(0),
        )
        .unwrap_or(0)
            != 0
    }

    pub fn tracked_distinct_app_count(&self) -> usize {
        let Ok(conn) = self.connect() else {
            return 0;
        };
        conn.query_row("SELECT COUNT(*) FROM apps", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize
    }

    /// Imports `apps` + `app_hourly_usage` from a legacy monolithic `app_usage.db`.
    pub fn import_from_legacy_app_db(&self, legacy_path: &Path) -> Result<(), String> {
        if !legacy_path.is_file() {
            return Ok(());
        }
        let src = Connection::open_with_flags(legacy_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;
        let has_usage: bool = src
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_hourly_usage')",
                [],
                |r| r.get::<_, i32>(0),
            )
            .unwrap_or(0)
            != 0;
        if !has_usage {
            return Ok(());
        }

        let mut rows_to_import: Vec<(i64, String, String, String, String, u64, u64)> = Vec::new();
        if let Ok(mut stmt) = src.prepare(
            "SELECT u.hour_ts, a.exe_name, a.exe_path, a.display_name, u.ssid, u.rx_bytes, u.tx_bytes
             FROM app_hourly_usage u
             JOIN apps a ON a.id = u.app_id",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?.max(0) as u64,
                    r.get::<_, i64>(6)?.max(0) as u64,
                ))
            }) {
                rows_to_import.extend(rows.flatten());
            }
        }
        self.record_app_deltas(&rows_to_import)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_db_records_queries_and_imports_legacy() {
        let pid = std::process::id();
        let tmp = std::env::temp_dir().join(format!("netspeed_appsdb_test_{pid}.db"));
        let _ = fs::remove_file(&tmp);
        let db = AppsUsageDb::open(&tmp).unwrap();

        let b_start = 1_800_000_000i64;
        let b_end = b_start + 3600;
        db.record_app_deltas(&[
            (
                b_start,
                "chrome.exe".to_string(),
                r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string(),
                "Google Chrome".to_string(),
                "HomeWiFi".to_string(),
                1_500_000,
                300_000,
            ),
            (
                b_start,
                "svchost.exe".to_string(),
                r"C:\Windows\System32\svchost.exe".to_string(),
                "Windows Host Process".to_string(),
                "WorkWiFi".to_string(),
                400_000,
                50_000,
            ),
        ])
        .unwrap();

        assert!(db.has_any_app_data());
        assert_eq!(db.tracked_distinct_app_count(), 2);

        let all_apps = db.query_apps_for_range(b_start, b_end, None);
        assert_eq!(all_apps.len(), 2);
        assert_eq!(all_apps[0].exe_name, "chrome.exe");
        assert_eq!(all_apps[0].rx_bytes, 1_500_000);

        let filtered = db.query_apps_for_range(b_start, b_end, Some("HomeWiFi"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].display_name, "Google Chrome");

        // Legacy migration test
        let legacy = std::env::temp_dir().join(format!("netspeed_legacy_apps_{pid}.db"));
        let imported = std::env::temp_dir().join(format!("netspeed_appsdb_imp_{pid}.db"));
        let _ = fs::remove_file(&legacy);
        let _ = fs::remove_file(&imported);
        {
            let lc = Connection::open(&legacy).unwrap();
            lc.execute_batch(
                "CREATE TABLE apps (id INTEGER PRIMARY KEY, exe_name TEXT, exe_path TEXT, display_name TEXT);
                 CREATE TABLE app_hourly_usage (hour_ts INTEGER, app_id INTEGER, ssid TEXT, rx_bytes INTEGER, tx_bytes INTEGER);
                 INSERT INTO apps VALUES (7, 'firefox.exe', 'C:\\firefox.exe', 'Mozilla Firefox');
                 INSERT INTO app_hourly_usage VALUES (1800000000, 7, 'Nina son', 750000, 250000);",
            )
            .unwrap();
        }
        let dst = AppsUsageDb::open(&imported).unwrap();
        dst.import_from_legacy_app_db(&legacy).unwrap();
        let imp_rows = dst.query_apps_for_range(1_800_000_000, 1_800_003_600, None);
        assert_eq!(imp_rows.len(), 1);
        assert_eq!(imp_rows[0].display_name, "Mozilla Firefox");
        assert_eq!(imp_rows[0].rx_bytes, 750_000);

        drop(db);
        drop(dst);
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&legacy);
        let _ = fs::remove_file(&imported);
    }
}
