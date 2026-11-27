#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod bar;
pub mod config;
pub mod dashboard;
pub mod db;
pub mod elevated;
pub mod export;
pub mod fonts;
pub mod format;
pub mod i18n;
pub mod icons;
pub mod ipc;
pub mod network;
pub mod single_instance;
pub mod updater;

use std::fs;
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

enum AppMode {
    Bar,
    Dashboard { initial_tab: String },
    SetupElevatedTask,
    RemoveElevatedTask,
    StopBar,
    LaunchWidget,
    Diagnose,
}

fn parse_cli_mode() -> AppMode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut tab_override: Option<String> = None;
    let mut mode: Option<&str> = None;

    for arg in &args {
        if arg == "--setup-elevated-task" {
            return AppMode::SetupElevatedTask;
        } else if arg == "--remove-elevated-task" {
            return AppMode::RemoveElevatedTask;
        } else if arg == "--stop-bar" {
            return AppMode::StopBar;
        } else if arg == "--launch-widget" {
            return AppMode::LaunchWidget;
        } else if arg == "--diagnose" {
            return AppMode::Diagnose;
        } else if let Some(t) = arg.strip_prefix("--tab=") {
            tab_override = Some(t.to_string());
        } else if arg == "--dashboard" {
            mode = Some("overview");
        } else if arg == "--usage" {
            mode = Some("usage");
        } else if arg == "--speedtest" {
            mode = Some("speedtest");
        } else if arg == "--settings" {
            mode = Some("taskbar");
        } else if arg == "--bar" {
            mode = Some("bar");
        }
    }

    match mode {
        Some("bar") => AppMode::Bar,
        Some(default_tab) => AppMode::Dashboard {
            initial_tab: tab_override.unwrap_or_else(|| default_tab.to_string()),
        },
        None => AppMode::Dashboard {
            initial_tab: tab_override.unwrap_or_else(|| "overview".to_string()),
        },
    }
}

fn file_size_str(path: &std::path::Path) -> String {
    match fs::metadata(path) {
        Ok(m) => format!("{} bytes ({:.1} KB)", m.len(), m.len() as f64 / 1024.0),
        Err(_) => "missing".to_string(),
    }
}

fn run_diagnose() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }

    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "<unknown>".to_string());
    let data_dir = config::AppConfig::data_dir();
    let cfg = config::AppConfig::load_or_default();
    let proc_elev = single_instance::is_process_elevated();
    let task_info = elevated::query_elevated_task_info();
    let bar_running = single_instance::is_bar_running();
    let pipe_ping = ipc::send_ipc_message(ipc::BAR_PIPE_NAME, &ipc::IpcMessage::Ping).is_ok();
    let runtime = network::etw_tracker::BarRuntimeStatus::read_latest();
    let adapters = network::speed::enumerate_adapters();

    println!("=== NetSpeedDash Diagnostics (v{}) ===", updater::current_version());
    println!("Executable       : {exe}");
    println!("Data Directory   : {}", data_dir.display());
    println!("Current Elevated : {proc_elev}");
    println!(
        "Scheduled Task   : exists={} highest_available={} exe_matches={}",
        task_info.exists, task_info.is_highest_available, task_info.exe_matches_current
    );
    println!("Mutex / Pipe Health:");
    println!("  Bar Running    : {bar_running}");
    println!("  Bar Pipe Ping  : {pipe_ping}");
    match runtime {
        Some(rt) => {
            println!(
                "  Bar Runtime    : pid={} elevated={} etw_active={} tracked_apps={} updated_ts={}",
                rt.bar_pid, rt.is_elevated, rt.etw_active, rt.tracked_app_count, rt.updated_at_ts
            );
            if !rt.etw_error.is_empty() {
                println!("  ETW Error      : {}", rt.etw_error);
            }
        }
        None => println!("  Bar Runtime    : no bar_status.json"),
    }
    println!(
        "Config Summary   : mode={} theme={} unit={} per_app={} hide_net_off={}",
        cfg.widget_mode.id(),
        cfg.active_theme_id,
        cfg.unit_mode.id(),
        cfg.enable_per_app_tracker,
        cfg.hide_when_network_off
    );
    println!("Adapters ({}):", adapters.len());
    for a in &adapters {
        println!(
            "  - {} | up={} physical={} virtual={} link={:.0}Mbps ip={}",
            a.alias, a.is_up, a.is_physical, a.is_vpn_or_virtual, a.link_speed_mbps, a.local_ipv4
        );
    }
    println!("Storage Files:");
    for name in [
        "config.toml",
        "live_history.db",
        "network_usage.db",
        "apps_usage.db",
        "windows_usage.db",
        "net_debug.log",
    ] {
        println!("  {:<18}: {}", name, file_size_str(&data_dir.join(name)));
    }
}

fn main() {
    // Per-Monitor DPI Awareness V2 MUST be initialized before creating any window or querying monitor geometry.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // Migrate legacy user settings/DBs into `data_dir()` on first v1.0.0 launch.
    config::AppConfig::migrate_legacy_data_if_needed();

    match parse_cli_mode() {
        AppMode::Diagnose => {
            run_diagnose();
            std::process::exit(0);
        }
        AppMode::SetupElevatedTask => {
            let code = match elevated::run_setup_elevated_task() {
                Ok(()) => 0,
                Err(_) => 1,
            };
            std::process::exit(code);
        }
        AppMode::RemoveElevatedTask => {
            let code = match elevated::run_remove_elevated_task() {
                Ok(()) => 0,
                Err(_) => 1,
            };
            std::process::exit(code);
        }
        AppMode::StopBar => {
            let _ = elevated::stop_bar_widget_reliably();
            std::process::exit(0);
        }
        AppMode::LaunchWidget => {
            if let Ok(exe) = std::env::current_exe() {
                let _ = elevated::launch_bar_widget_smart(&exe);
            }
            std::process::exit(0);
        }
        AppMode::Bar => {
            // Forward legacy `--bar` calls onto the dedicated `netspeeddash-widget.exe` binary
            // (preserving any inherited elevated token) so Task Manager always shows "NetSpeedDash Widget".
            if let Ok(cur_exe) = std::env::current_exe() {
                let widget_exe = single_instance::resolve_widget_exe_path_from(&cur_exe);
                if widget_exe != cur_exe && widget_exe.is_file() {
                    if std::process::Command::new(&widget_exe)
                        .arg("--bar")
                        .spawn()
                        .is_ok()
                    {
                        std::process::exit(0);
                    }
                }
            }
            bar::run_bar();
        }
        AppMode::Dashboard { initial_tab } => {
            if let Err(e) = dashboard::run_dashboard(&initial_tab) {
                eprintln!("NetSpeed Monitor dashboard error: {e}");
                std::process::exit(1);
            }
            std::process::exit(0);
        }
    }
}
