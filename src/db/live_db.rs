use crate::config::AppConfig;
use rusqlite::{params, Connection, TransactionBehavior};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

/// Purpose-separated SQLite WAL store (`live_history.db`) for 1-second speed samples.
/// Batches inserts every 30s and auto-prunes to `[60..=180]` minutes so disk I/O stays < 500 KB.
pub struct LiveHistoryDb {
    path: PathBuf,
}

impl LiveHistoryDb {
    pub fn default_path() -> PathBuf {
        AppConfig::data_dir().join("live_history.db")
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
             CREATE TABLE IF NOT EXISTS live_samples (
                 ts_sec INTEGER PRIMARY KEY,
                 rx_bps INTEGER NOT NULL,
                 tx_bps INTEGER NOT NULL
             );",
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

    /// Inserts a batch of `(ts_sec, rx_bps, tx_bps)` samples and prunes rows older than
    /// `retention_secs.clamp(3600, 10800)` in one atomic `BEGIN IMMEDIATE` transaction.
    pub fn insert_batch_and_prune(
        &self,
        samples: &[(i64, u64, u64)],
        retention_secs: i64,
    ) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let retention = retention_secs.clamp(3600, 10800);
        let max_ts = samples.iter().map(|s| s.0).max().unwrap_or(0);
        let cutoff = max_ts.saturating_sub(retention);

        let res = (|| -> Result<(), String> {
            let mut conn = self.connect()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT OR REPLACE INTO live_samples (ts_sec, rx_bps, tx_bps)
                         VALUES (?1, ?2, ?3)",
                    )
                    .map_err(|e| e.to_string())?;
                for &(ts_sec, rx_bps, tx_bps) in samples {
                    stmt.execute(params![ts_sec, rx_bps as i64, tx_bps as i64])
                        .map_err(|e| e.to_string())?;
                }
            }
            tx.execute(
                "DELETE FROM live_samples WHERE ts_sec < ?1",
                params![cutoff],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())
        })();
        crate::db::release_sqlite_heap_memory();
        res
    }

    /// Loads recorded 1-second samples newer than `now_ts - window_secs` ordered oldest-first.
    pub fn load_recent(&self, window_secs: i64) -> Vec<(i64, u64, u64)> {
        let now_ts = chrono::Local::now().timestamp();
        self.load_recent_at(now_ts, window_secs)
    }

    pub fn load_recent_at(&self, now_ts: i64, window_secs: i64) -> Vec<(i64, u64, u64)> {
        let Ok(conn) = self.connect() else {
            return Vec::new();
        };
        let min_ts = now_ts.saturating_sub(window_secs.clamp(60, 10800));
        let Ok(mut stmt) = conn.prepare(
            "SELECT ts_sec, rx_bps, tx_bps
             FROM live_samples
             WHERE ts_sec >= ?1
             ORDER BY ts_sec ASC",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![min_ts], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?.max(0) as u64,
            ))
        })
        .ok()
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// Converts sparse `(ts_sec, rx_bps, tx_bps)` samples into aligned 1-second history queues
    /// ending at `now_ts` (length `max_secs`, minimum 60), filling gaps with `0.0`.
    pub fn build_dense_series(
        samples: &[(i64, u64, u64)],
        now_ts: i64,
        max_secs: usize,
    ) -> (VecDeque<f64>, VecDeque<f64>) {
        let cap = max_secs.clamp(60, 10800);
        if samples.is_empty() {
            return (VecDeque::from(vec![0.0; 60]), VecDeque::from(vec![0.0; 60]));
        }
        let earliest = samples.iter().map(|s| s.0).min().unwrap_or(now_ts);
        let span = (now_ts.saturating_sub(earliest) + 1).clamp(60, cap as i64) as usize;
        let start_ts = now_ts.saturating_sub(span as i64 - 1);

        let mut by_ts: HashMap<i64, (f64, f64)> = HashMap::with_capacity(samples.len());
        for &(ts, rx, tx) in samples {
            if ts >= start_ts && ts <= now_ts {
                by_ts.insert(ts, (rx as f64, tx as f64));
            }
        }

        let mut rx_q = VecDeque::with_capacity(span);
        let mut tx_q = VecDeque::with_capacity(span);
        for offset in 0..span {
            let ts = start_ts + offset as i64;
            if let Some(&(rx, tx)) = by_ts.get(&ts) {
                rx_q.push_back(rx);
                tx_q.push_back(tx);
            } else {
                rx_q.push_back(0.0);
                tx_q.push_back(0.0);
            }
        }
        (rx_q, tx_q)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_history_batch_insert_prunes_and_builds_dense_series() {
        let tmp = std::env::temp_dir().join(format!("netspeed_livedb_test_{}.db", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let db = LiveHistoryDb::open(&tmp).unwrap();

        let now = 1_800_000_000i64;
        // Older than 3600s retention should be pruned cleanly
        let rows = vec![
            (now - 5000, 100, 10),
            (now - 10, 250_000, 50_000),
            (now - 2, 500_000, 100_000),
            (now, 1_000_000, 200_000),
        ];
        db.insert_batch_and_prune(&rows, 3600).unwrap();

        let loaded = db.load_recent_at(now, 3600);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].0, now - 10);
        assert_eq!(loaded[2], (now, 1_000_000, 200_000));

        let (rx_q, tx_q) = LiveHistoryDb::build_dense_series(&loaded, now, 3600);
        assert_eq!(rx_q.len(), 60);
        assert_eq!(tx_q.len(), 60);
        assert_eq!(*rx_q.back().unwrap(), 1_000_000.0);
        assert_eq!(rx_q[rx_q.len() - 3], 500_000.0);
        assert_eq!(rx_q[rx_q.len() - 2], 0.0); // Offline gap at now - 1

        drop(db);
        let _ = fs::remove_file(&tmp);
    }
}
