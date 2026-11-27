pub mod apps_db;
pub mod live_db;
pub mod network_db;
pub mod windows_db;

pub use apps_db::AppsUsageDb;
pub use live_db::LiveHistoryDb;
pub use network_db::{AppTimeframe, NetworkUsageDb, PeriodNavState, SpeedTestRecord};
pub use windows_db::{DailyUsageRow, HourlyUsageRow, WindowsUsageDb, WindowsWindow};

use crate::network::wifi_ssid::{UsageBucket, WifiUsageSummary};

/// Releases unused SQLite heap/pagecache arenas immediately after background flushes.
pub fn release_sqlite_heap_memory() {
    unsafe {
        let _ = rusqlite::ffi::sqlite3_release_memory(i32::MAX);
    }
}

#[derive(Debug, Clone, Default)]
pub struct AppUsageRow {
    pub exe_name: String,
    pub display_name: String,
    pub exe_path: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct UsageViewResult {
    pub buckets: Vec<UsageBucket>,
    pub profiles: Vec<WifiUsageSummary>,
    pub total_received: u64,
    pub total_sent: u64,
}
