#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(dead_code)]

// Ultra-lean dedicated widget executable (`netspeeddash-widget.exe`, Task Manager: "NetSpeedDash Widget").
// Strictly excludes Slint, Skia, winit, egui, rfd, winhttp, SRUM history queries, and UIAutomation so
// memory, GPU, CPU, and disk footprint stay near the bare Win32 floor, while using location-free
// `WlanConnectionProfileDetails::GetConnectedSsid()` for active Wi-Fi SSID resolution.

#[path = "../bar/mod.rs"]
mod bar;
#[path = "../config.rs"]
mod config;
mod db {
    #[path = "../../db/apps_db.rs"]
    pub mod apps_db;
    #[path = "../../db/live_db.rs"]
    pub mod live_db;
    #[path = "../../db/network_db.rs"]
    pub mod network_db;

    pub use apps_db::AppsUsageDb;
    pub use live_db::LiveHistoryDb;
    pub use network_db::NetworkUsageDb;

    use crate::network::wifi_ssid::{UsageBucket, WifiUsageSummary};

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

    pub fn release_sqlite_heap_memory() {
        unsafe {
            let _ = rusqlite::ffi::sqlite3_release_memory(i32::MAX);
        }
    }
}
#[path = "../elevated.rs"]
mod elevated;
#[path = "../fonts.rs"]
mod fonts;
#[path = "../format.rs"]
mod format;
#[path = "../i18n/mod.rs"]
mod i18n;
#[path = "../icons.rs"]
mod icons;
#[path = "../ipc.rs"]
mod ipc;
mod network {
    #[path = "../../network/etw_tracker.rs"]
    pub mod etw_tracker;
    #[path = "../../network/speed.rs"]
    pub mod speed;
    #[path = "../../network/wifi_ssid.rs"]
    pub mod wifi_ssid;
}
#[path = "../single_instance.rs"]
mod single_instance;

use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() {
    // Per-Monitor DPI Awareness V2 MUST be initialized before creating any window or querying monitor geometry.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    config::AppConfig::migrate_legacy_data_if_needed();
    bar::run_bar();
}
