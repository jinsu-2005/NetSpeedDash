pub mod docking;
pub mod menu;
pub mod renderer;

use crate::bar::docking::{
    clear_redock_queued_flags, compute_floating_geometry, install_dock_event_hooks,
    is_hwnd_above_shell_tray, should_hide_for_network_state, should_hide_for_occlusion_fast,
    snap_floating_pos, TaskbarDockTracker, WM_APP_REDOCK,
};
use crate::bar::menu::{show_context_menu, MenuAction};
use crate::bar::renderer::TaskbarRenderer;
use crate::config::{log_debug, AppConfig, WidgetMode};
use crate::db::network_db::local_hour_start_ts;
use crate::db::{release_sqlite_heap_memory, AppsUsageDb, LiveHistoryDb, NetworkUsageDb};
use crate::elevated::cleanup_stale_bar_processes;
use crate::i18n::strings_for_id;
use crate::ipc::{
    send_ipc_message, send_ipc_message_with_timeout, send_show_tab_to_dashboard, IpcMessage,
    PipeServer, BAR_PIPE_NAME, DASHBOARD_PIPE_NAME,
};
use crate::network::etw_tracker::{
    is_pid_loopback_excluded_check, BarRuntimeStatus, EtwAppTracker, LiveAppSpeed,
};
use crate::network::speed::{enumerate_adapters, SpeedMonitor, SpeedSample};
use crate::network::wifi_ssid::WlanSsidMonitor;
use crate::single_instance::{
    is_bar_responsive, is_dashboard_running, is_process_elevated, is_start_with_windows_enabled,
    resolve_dashboard_exe_path, resolve_widget_exe_path, set_start_with_windows,
    SingleInstanceGuard, BAR_MUTEX_NAME,
};
use chrono::Local;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, GetWindowLongW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetTimer, SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow,
    TranslateMessage, CS_DBLCLKS, GWLP_USERDATA, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, MSG,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOREDRAW, SWP_NOSENDCHANGING, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, WM_APP, WM_CAPTURECHANGED, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_TIMER, WM_WINDOWPOSCHANGED, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

#[link(name = "kernel32")]
extern "system" {
    fn K32EmptyWorkingSet(hProcess: HANDLE) -> i32;
}

/// Trims unreferenced startup / transient heap & image pages from the widget's private working set.
pub fn trim_widget_working_set() {
    release_sqlite_heap_memory();
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

const WM_MOUSELEAVE: u32 = 0x02A3;

const BAR_CLASS: &str = "NetSpeedDashBarClass";
const TIMER_SPEED_ID: usize = 1;
const TIMER_DOCK_ID: usize = 2;
const TIMER_TRIM_ID: usize = 3;
const TIMER_Z_BURST_ID: usize = 4;

const WM_APP_CONFIG_UPDATED: u32 = WM_APP + 102;
const WM_APP_SHUTDOWN: u32 = WM_APP + 103;
const WM_APP_START_ETW: u32 = WM_APP + 104;
const WM_APP_STOP_ETW: u32 = WM_APP + 105;
const WM_APP_WAKE_BAR: u32 = WM_APP + 106;
const WM_APP_FLUSH_NOW: u32 = WM_APP + 107;
const WM_APP_LIVE_APPS_WATCH: u32 = WM_APP + 108;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);

fn spawn_shutdown_watchdog() {
    if WATCHDOG_ARMED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("bar-shutdown-watchdog".to_string())
        .spawn(|| {
            std::thread::sleep(Duration::from_millis(1000));
            log_debug("bar-shutdown-watchdog: teardown exceeded 1000ms; forcing clean process exit");
            std::process::exit(0);
        });
}

fn install_bar_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let tname = thread.name().unwrap_or("<unnamed>");
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        log_debug(&format!(
            "PANIC in --bar thread '{tname}' at {loc}: {payload}"
        ));
    }));
}

struct BarState {
    hwnd: HWND,
    config: AppConfig,
    incoming_config: Arc<Mutex<Option<AppConfig>>>,
    speed_monitor: SpeedMonitor,
    wlan_monitor: WlanSsidMonitor,
    last_sample: SpeedSample,
    recent_rx: VecDeque<f64>,
    recent_tx: VecDeque<f64>,
    pending_live_samples: Vec<(i64, u64, u64)>,
    live_anchor_written: bool,
    last_live_nonzero: bool,
    dock_tracker: TaskbarDockTracker,
    renderer: TaskbarRenderer,
    network_db: Option<NetworkUsageDb>,
    apps_db: Option<AppsUsageDb>,
    live_db: Option<LiveHistoryDb>,
    cached_db_app_count: usize,
    etw_tracker: Option<EtwAppTracker>,
    etw_error: String,
    live_apps_watched: bool,
    last_status_publish: Instant,
    last_published_etw_sig: (bool, bool, String, usize),
    last_live_apps: Vec<LiveAppSpeed>,
    pending_deltas: HashMap<(i64, String), (u64, u64)>,
    last_db_flush: Instant,
    tracking_mouse: bool,
    is_dragging: bool,
    drag_start_cursor: POINT,
    drag_start_win: (i32, i32),
    last_work_rect: RECT,
    last_res_key: String,
    last_rect: (i32, i32, i32, i32),
    last_taskbar_top: i32,
    last_monitor_rect: RECT,
    last_dpi: u32,
    is_hidden: bool,
    click_through_active: bool,
    menu_open: bool,
    applied_topmost: bool,
    z_burst_remaining: u8,
    in_z_reassert: bool,
}

impl BarState {
    fn sync_click_through_style(&mut self) {
        let ctrl_held = unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let want = self.config.widget_mode == WidgetMode::Floating
            && self.config.floating.locked
            && self.config.floating.click_through_when_locked
            && !ctrl_held;
        if want == self.click_through_active {
            return;
        }
        unsafe {
            let ex = GetWindowLongW(self.hwnd, GWL_EXSTYLE);
            let next = if want {
                ex | (WS_EX_TRANSPARENT.0 as i32)
            } else {
                ex & !(WS_EX_TRANSPARENT.0 as i32)
            };
            if next != ex {
                SetWindowLongW(self.hwnd, GWL_EXSTYLE, next);
            }
        }
        self.click_through_active = want;
    }

    fn sync_startup_flag(&mut self) {
        self.config.start_with_windows = is_start_with_windows_enabled();
    }

    fn sync_etw_tracker(&mut self) {
        let want_etw = self.config.enable_app_tracker && self.config.enable_per_app_tracker;
        if want_etw && self.etw_tracker.is_none() {
            let _ = is_pid_loopback_excluded_check;
            match EtwAppTracker::try_start() {
                Ok(tracker) => {
                    self.etw_tracker = Some(tracker);
                    self.etw_error.clear();
                    log_debug("ETW per-app session started successfully");
                }
                Err(e) => {
                    self.etw_tracker = None;
                    self.etw_error = e.clone();
                    log_debug(&format!("ETW startup info: {e}"));
                }
            }
        } else if !want_etw {
            if self.etw_tracker.is_some() {
                self.flush_pending_deltas();
                self.etw_tracker = None;
                trim_widget_working_set();
            }
            self.etw_error.clear();
            self.last_live_apps.clear();
        }
        self.publish_runtime_status(true);
    }

    fn publish_runtime_status(&mut self, force: bool) {
        let dash_open = is_dashboard_running();
        if !dash_open {
            self.live_apps_watched = false;
        }

        let session_count = self
            .etw_tracker
            .as_ref()
            .map(|e| e.tracked_app_count())
            .unwrap_or(0);
        let tracked_total = self.cached_db_app_count.max(session_count);

        let cur_sig = (
            self.etw_tracker.is_some(),
            self.config.enable_per_app_tracker,
            self.etw_error.clone(),
            tracked_total,
        );
        let state_changed = cur_sig != self.last_published_etw_sig;

        // Zero-churn rule: when Dashboard is closed, ONLY update RAM shared memory on state change!
        if !force && !state_changed {
            if !dash_open {
                return;
            }
            let cadence = if self.etw_tracker.is_some() && self.live_apps_watched {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(8)
            };
            if self.last_status_publish.elapsed() < cadence {
                return;
            }
        }

        self.last_published_etw_sig = cur_sig;
        let secs = self.last_status_publish.elapsed().as_secs_f64().max(0.5);
        self.last_status_publish = Instant::now();

        if dash_open && (self.live_apps_watched || force) {
            if let Some(ssid) = self
                .wlan_monitor
                .resolve_network_name(&self.last_sample.active_adapter_name)
                .or_else(|| Some(String::new()))
            {
                if let Some(ref etw) = self.etw_tracker {
                    self.last_live_apps = etw.sample_live_top_apps(secs, &ssid, 32);
                } else {
                    self.last_live_apps.clear();
                }
            }
        } else if self.etw_tracker.is_none() {
            self.last_live_apps.clear();
        }

        let status = BarRuntimeStatus {
            bar_pid: std::process::id(),
            is_elevated: is_process_elevated(),
            etw_enabled_in_config: self.config.enable_app_tracker
                && self.config.enable_per_app_tracker,
            etw_active: self.etw_tracker.is_some(),
            etw_error: self.etw_error.clone(),
            tracked_app_count: tracked_total,
            updated_at_ts: Local::now().timestamp(),
            live_top_apps: self.last_live_apps.clone(),
        };
        status.write_atomic();
    }

    fn record_sample_deltas(&mut self) {
        let now = Local::now();
        let now_sec = now.timestamp();
        let rx_bps = self.last_sample.rx_bytes_per_sec.max(0.0).round() as u64;
        let tx_bps = self.last_sample.tx_bytes_per_sec.max(0.0).round() as u64;
        let is_nonzero = rx_bps > 0 || tx_bps > 0;

        // Sparse zero-idle recording: LiveHistoryDb::build_dense_series fills 0.0 gaps automatically,
        // so steady 0 B/s idle runs never dirty `pending_live_samples` or wake SQLite!
        if is_nonzero || self.last_live_nonzero || !self.live_anchor_written {
            self.pending_live_samples.push((now_sec, rx_bps, tx_bps));
            self.live_anchor_written = true;
        }
        self.last_live_nonzero = is_nonzero;

        if !self.config.enable_app_tracker {
            self.publish_runtime_status(false);
            if self.last_db_flush.elapsed() >= Duration::from_secs(60) {
                self.flush_live_samples_only();
                self.last_db_flush = Instant::now();
            }
            return;
        }

        let rx = self.last_sample.delta_rx_bytes;
        let tx = self.last_sample.delta_tx_bytes;
        if rx > 0 || tx > 0 {
            let hour_ts = local_hour_start_ts(now);
            if let Some(ssid) = self
                .wlan_monitor
                .resolve_network_name(&self.last_sample.active_adapter_name)
            {
                let entry = self.pending_deltas.entry((hour_ts, ssid)).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(rx);
                entry.1 = entry.1.saturating_add(tx);
            }
        }

        self.publish_runtime_status(false);

        if self.last_db_flush.elapsed() >= Duration::from_secs(60) {
            self.flush_pending_deltas();
        }
    }

    fn flush_live_samples_only(&mut self) {
        if self.pending_live_samples.is_empty() {
            return;
        }
        if let Some(ref db) = self.live_db {
            let ret_secs = (self.config.live_retention_minutes.max(60).clamp(60, 180) as i64) * 60;
            let _ = db.insert_batch_and_prune(&self.pending_live_samples, ret_secs);
        }
        self.pending_live_samples.clear();
    }

    fn flush_pending_deltas(&mut self) {
        self.last_db_flush = Instant::now();
        let had_live = !self.pending_live_samples.is_empty();
        self.flush_live_samples_only();

        let mut wrote_any = had_live;
        let ssid_opt = self
            .wlan_monitor
            .resolve_network_name(&self.last_sample.active_adapter_name);

        if let (Some(ref db), Some(ref etw)) = (&self.apps_db, &self.etw_tracker) {
            if let Some(ref ssid) = ssid_opt {
                let app_rows = etw.drain_hourly_deltas(Local::now(), ssid);
                if !app_rows.is_empty() {
                    let _ = db.record_app_deltas(&app_rows);
                    self.cached_db_app_count = db.tracked_distinct_app_count();
                    wrote_any = true;
                }
            }
        }

        if !self.pending_deltas.is_empty() {
            if let Some(ref db) = self.network_db {
                let batch: Vec<(i64, String, u64, u64)> = self
                    .pending_deltas
                    .drain()
                    .map(|((ts, ssid), (rx, tx))| (ts, ssid, rx, tx))
                    .collect();
                let _ = db.record_deltas(&batch);
                wrote_any = true;
            } else {
                self.pending_deltas.clear();
            }
        }

        if wrote_any {
            trim_widget_working_set();
        }
    }

    fn raise_topmost_no_activate(&mut self) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | SWP_NOOWNERZORDER
                    | SWP_NOSENDCHANGING,
            );
        }
        self.applied_topmost = true;
    }

    /// Forces win32k/DWM band arbitration above `Shell_TrayWnd` even when `WS_EX_TOPMOST` is
    /// already set (Start menu, Search, and System Tray flyouts elevate the tray band transiently).
    fn raise_topmost_above_tray_no_activate(&mut self) {
        if self.in_z_reassert || self.is_hidden {
            return;
        }
        self.in_z_reassert = true;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | SWP_NOOWNERZORDER
                    | SWP_NOREDRAW,
            );
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            );
        }
        self.applied_topmost = true;
        self.in_z_reassert = false;
    }

    fn arm_z_order_burst(&mut self) {
        self.z_burst_remaining = 6;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_Z_BURST_ID, 50, None);
        }
    }

    fn reassert_z_order_only(&mut self) {
        if self.is_dragging || self.menu_open {
            return;
        }
        let docked = self.config.widget_mode == WidgetMode::DockedTaskbar;
        let hide_for_net = should_hide_for_network_state(
            self.config.hide_when_network_off,
            self.last_sample.has_active_network,
        );
        let fs_enabled = if docked {
            self.config.auto_hide_fullscreen
        } else {
            self.config.floating.hide_in_fullscreen
        };
        let hide_for_fs =
            should_hide_for_occlusion_fast(self.hwnd, docked, fs_enabled, &self.last_monitor_rect);
        let want_hide = hide_for_net || hide_for_fs;

        if want_hide {
            if !self.is_hidden {
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.is_hidden = true;
            }
            return;
        }

        if self.is_hidden {
            self.renderer.invalidate_present_cache();
            self.update_and_paint(false, false);
            return;
        }

        if docked {
            if let Some(tray) = self.dock_tracker.shell_tray_hwnd() {
                if !is_hwnd_above_shell_tray(self.hwnd, tray) || !self.applied_topmost {
                    self.raise_topmost_above_tray_no_activate();
                }
            } else {
                self.raise_topmost_above_tray_no_activate();
            }
            self.arm_z_order_burst();
            return;
        }

        let want_topmost = self.config.floating.always_on_top;
        if want_topmost {
            self.raise_topmost_no_activate();
        } else if self.applied_topmost {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
            self.applied_topmost = false;
        }
    }

    /// Lightweight 500ms dock health check: skips all rendering & syscalls when position,
    /// visibility, and Z-order above `Shell_TrayWnd` are already intact!
    fn check_dock_and_z_order_lightweight(&mut self) {
        self.sync_click_through_style();
        if self.is_dragging || self.menu_open {
            return;
        }

        let hide_for_net = should_hide_for_network_state(
            self.config.hide_when_network_off,
            self.last_sample.has_active_network,
        );
        if hide_for_net {
            if !self.is_hidden {
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.is_hidden = true;
            }
            return;
        }

        if self.config.widget_mode == WidgetMode::Floating {
            let hide_fs = self.config.floating.hide_in_fullscreen
                && should_hide_for_occlusion_fast(
                    self.hwnd,
                    false,
                    true,
                    &self.last_monitor_rect,
                );
            if hide_fs != self.is_hidden {
                self.update_and_paint(false, false);
            }
            return;
        }

        let cur_w = self.last_rect.2.max(42);
        let cur_h = self.last_rect.3.max(22);
        let Some(g) = self.dock_tracker.compute_geometry(
            self.hwnd,
            cur_w,
            cur_h,
            self.config.taskbar.offset_x,
            self.config.taskbar.offset_y,
            self.config.auto_hide_fullscreen,
            false,
        ) else {
            return;
        };

        if g.should_hide {
            if !self.is_hidden {
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.is_hidden = true;
            }
            return;
        }

        if self.is_hidden
            || g.dpi != self.last_dpi
            || g.anchor_x != self.last_rect.0
            || g.anchor_y != self.last_rect.1
        {
            self.update_and_paint(false, false);
            return;
        }

        if !is_hwnd_above_shell_tray(self.hwnd, g.shell_tray) || !self.applied_topmost {
            self.raise_topmost_above_tray_no_activate();
            self.arm_z_order_burst();
        }
    }

    fn update_and_paint(&mut self, sample_speed: bool, force_refresh_children: bool) {
        self.sync_click_through_style();
        if sample_speed {
            self.last_sample = self.speed_monitor.sample(&self.config.adapter_filter);
            if self.config.widget_mode == WidgetMode::Floating
                && self.config.floating.style == crate::config::FloatingStyle::GlassCard
            {
                if self.recent_rx.len() >= 32 {
                    self.recent_rx.pop_front();
                }
                if self.recent_tx.len() >= 32 {
                    self.recent_tx.pop_front();
                }
                self.recent_rx.push_back(self.last_sample.rx_bytes_per_sec);
                self.recent_tx.push_back(self.last_sample.tx_bytes_per_sec);
            }
            self.record_sample_deltas();
        }

        let hide_for_net = should_hide_for_network_state(
            self.config.hide_when_network_off,
            self.last_sample.has_active_network,
        );
        if hide_for_net && !self.is_dragging {
            if !self.is_hidden {
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.is_hidden = true;
            }
            return;
        }

        let wifi_label = if self.config.widget_mode == WidgetMode::Floating
            && self.config.floating.style == crate::config::FloatingStyle::GlassCard
        {
            self.wlan_monitor.active_wifi_label()
        } else {
            String::new()
        };

        if self.config.widget_mode == WidgetMode::Floating {
            let (fw, fh) = self.renderer.measure_widget_size_for_sample(
                &self.config,
                &self.last_sample,
                self.last_dpi,
                48,
            );
            let fg = compute_floating_geometry(
                self.hwnd,
                fw,
                fh,
                &self.config.floating.positions,
                self.config.floating.hide_in_fullscreen,
            );
            self.last_dpi = fg.dpi;
            self.last_monitor_rect = fg.monitor_rect;
            self.last_work_rect = fg.drag_bounds;
            self.last_res_key = fg.resolution_key;
            self.last_taskbar_top = 0;

            let (final_w, final_h) = self.renderer.measure_widget_size_for_sample(
                &self.config,
                &self.last_sample,
                fg.dpi,
                48,
            );
            let (ax, ay) = if self.is_dragging {
                (self.last_rect.0, self.last_rect.1)
            } else {
                snap_floating_pos(fg.anchor_x, fg.anchor_y, final_w, final_h, &fg.drag_bounds)
            };

            if fg.should_hide && !self.is_dragging {
                if !self.is_hidden {
                    let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                    self.is_hidden = true;
                }
                return;
            }

            let was_hidden = self.is_hidden;
            if was_hidden {
                self.renderer.invalidate_present_cache();
            }
            if let Ok((rw, rh)) = self.renderer.render_and_present(
                self.hwnd,
                ax,
                ay,
                &self.config,
                &self.last_sample,
                &wifi_label,
                &self.recent_rx,
                &self.recent_tx,
                fg.dpi,
                48,
            ) {
                self.last_rect = (ax, ay, rw, rh);
                let want_topmost = self.config.floating.always_on_top;
                unsafe {
                    if want_topmost && (!self.applied_topmost || was_hidden) {
                        let _ = SetWindowPos(
                            self.hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                        );
                        self.applied_topmost = true;
                    } else if !want_topmost && self.applied_topmost {
                        let _ = SetWindowPos(
                            self.hwnd,
                            Some(HWND_NOTOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                        );
                        self.applied_topmost = false;
                    } else if was_hidden {
                        let _ = SetWindowPos(
                            self.hwnd,
                            None,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOACTIVATE
                                | SWP_NOMOVE
                                | SWP_NOSIZE
                                | SWP_NOZORDER
                                | SWP_SHOWWINDOW,
                        );
                    }
                }
                self.is_hidden = false;
            }
            return;
        }

        // Docked Taskbar mode
        let (w, h) = self.renderer.measure_widget_size_for_sample(
            &self.config,
            &self.last_sample,
            self.last_dpi,
            48,
        );

        let Some(g) = self.dock_tracker.compute_geometry(
            self.hwnd,
            w,
            h,
            self.config.taskbar.offset_x,
            self.config.taskbar.offset_y,
            self.config.auto_hide_fullscreen,
            force_refresh_children,
        ) else {
            return;
        };

        self.last_dpi = g.dpi;
        self.last_taskbar_top = g.taskbar_rect.top;
        self.last_monitor_rect = g.monitor_rect;

        let (final_w, final_h) = self.renderer.measure_widget_size_for_sample(
            &self.config,
            &self.last_sample,
            g.dpi,
            g.taskbar_height,
        );

        let geom_final = if final_w != w || final_h != h {
            self.dock_tracker
                .compute_geometry(
                    self.hwnd,
                    final_w,
                    final_h,
                    self.config.taskbar.offset_x,
                    self.config.taskbar.offset_y,
                    self.config.auto_hide_fullscreen,
                    false,
                )
                .unwrap_or(g)
        } else {
            g
        };

        if geom_final.should_hide {
            if !self.is_hidden {
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.is_hidden = true;
            }
            return;
        }

        let was_hidden = self.is_hidden;
        if was_hidden {
            self.renderer.invalidate_present_cache();
        }
        if let Ok((rw, rh)) = self.renderer.render_and_present(
            self.hwnd,
            geom_final.anchor_x,
            geom_final.anchor_y,
            &self.config,
            &self.last_sample,
            &wifi_label,
            &self.recent_rx,
            &self.recent_tx,
            geom_final.dpi,
            geom_final.taskbar_height,
        ) {
            self.last_rect = (geom_final.anchor_x, geom_final.anchor_y, rw, rh);
            self.is_hidden = false;
            if was_hidden
                || !self.applied_topmost
                || !is_hwnd_above_shell_tray(self.hwnd, geom_final.shell_tray)
            {
                self.raise_topmost_above_tray_no_activate();
            }
        }
    }

    fn apply_new_config(&mut self, mut new_cfg: AppConfig, persist: bool) {
        let old_interval = self.config.refresh_interval_ms;
        let mode_changed = self.config.widget_mode != new_cfg.widget_mode;
        let ram_changed = self.config.ultra_widget_ram_mode != new_cfg.ultra_widget_ram_mode;
        if self.config.enable_app_tracker && !new_cfg.enable_app_tracker {
            self.flush_pending_deltas();
        }
        new_cfg.start_with_windows = is_start_with_windows_enabled();
        new_cfg.taskbar.ensure_taskbar_contrast();
        if !new_cfg.enable_app_tracker {
            new_cfg.enable_per_app_tracker = false;
        }
        self.config = new_cfg;
        if ram_changed {
            self.renderer
                .set_ultra_ram_mode(self.config.ultra_widget_ram_mode);
        }
        if mode_changed {
            self.renderer.invalidate_present_cache();
            self.dock_tracker.reset_after_explorer_restart();
        }
        self.sync_click_through_style();
        self.sync_etw_tracker();
        if ram_changed && self.config.ultra_widget_ram_mode {
            trim_widget_working_set();
        }
        if persist {
            let _ = self.config.save_atomic();
            let sync_cfg = Box::new(self.config.clone());
            let _ = std::thread::Builder::new()
                .name("bar-sync-dashboard".to_string())
                .spawn(move || {
                    let _ = send_ipc_message(
                        DASHBOARD_PIPE_NAME,
                        &IpcMessage::ConfigUpdated(sync_cfg),
                    );
                });
        }
        if self.config.refresh_interval_ms != old_interval {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_SPEED_ID);
                SetTimer(
                    Some(self.hwnd),
                    TIMER_SPEED_ID,
                    self.config.refresh_interval_ms.clamp(250, 5000) as u32,
                    None,
                );
            }
        }
        self.update_and_paint(false, true);
    }
}

pub fn run_bar() {
    install_bar_panic_hook();

    let mut guard = match SingleInstanceGuard::acquire(BAR_MUTEX_NAME) {
        Ok(g) => g,
        Err(e) => {
            log_debug(&format!("run_bar: failed acquiring bar mutex: {e}"));
            return;
        }
    };
    if guard.is_already_running() {
        if is_bar_responsive(300) {
            let _ = send_ipc_message_with_timeout(BAR_PIPE_NAME, &IpcMessage::WakeBar, 300);
            return;
        }
        log_debug("run_bar: detected unresponsive stale --bar mutex; recovering");
        drop(guard);
        let _ = cleanup_stale_bar_processes();
        std::thread::sleep(Duration::from_millis(120));
        guard = match SingleInstanceGuard::acquire(BAR_MUTEX_NAME) {
            Ok(g) => g,
            Err(e) => {
                log_debug(&format!("run_bar: mutex re-acquire failed after recovery: {e}"));
                return;
            }
        };
        if guard.is_already_running() && is_bar_responsive(250) {
            let _ = send_ipc_message_with_timeout(BAR_PIPE_NAME, &IpcMessage::WakeBar, 250);
            return;
        }
    }
    let guard_opt = Some(guard);

    let mut config = AppConfig::load_or_default();
    config.start_with_windows = is_start_with_windows_enabled();
    if !config.enable_app_tracker && config.enable_per_app_tracker {
        config.enable_per_app_tracker = false;
        let _ = config.save_atomic();
    }

    let hmod = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => m,
        Err(_) => return,
    };
    let hinst = windows::Win32::Foundation::HINSTANCE(hmod.0);
    let cls_name = HSTRING::from(BAR_CLASS);

    let tc_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED_MSG.store(tc_msg, Ordering::Relaxed);

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(bar_wnd_proc),
        hInstance: hinst,
        lpszClassName: windows::core::PCWSTR(cls_name.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            windows::core::PCWSTR(cls_name.as_ptr()),
            w!("NetSpeedDash Widget"),
            WS_POPUP,
            0,
            0,
            100,
            36,
            None,
            None,
            Some(hinst),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => return,
    };

    let Ok(renderer) = TaskbarRenderer::new(config.ultra_widget_ram_mode) else {
        return;
    };

    let incoming_config: Arc<Mutex<Option<AppConfig>>> = Arc::new(Mutex::new(None));
    let mut speed_monitor = SpeedMonitor::new();
    let initial_sample = speed_monitor.sample(&config.adapter_filter);
    let mut wlan_monitor = WlanSsidMonitor::new();
    let startup_ssid = wlan_monitor.resolve_network_name(&initial_sample.active_adapter_name);

    let network_db = NetworkUsageDb::open_default().ok();
    let apps_db = AppsUsageDb::open_default().ok();
    let live_db = LiveHistoryDb::open_default().ok();

    // Safe atomic startup reconciliation of any legacy `"Wi-Fi"` / `"No Active Adapter"` buckets
    if let Some(ref ndb) = network_db {
        let _ = ndb.reconcile_generic_wifi_ssids(startup_ssid.as_deref());
    }
    if let Some(ref adb) = apps_db {
        let hints = network_db
            .as_ref()
            .map(|n| n.dominant_real_ssid_by_hour())
            .unwrap_or_default();
        let _ = adb.reconcile_generic_wifi_ssids(&hints, startup_ssid.as_deref());
    }

    let cached_db_app_count = apps_db
        .as_ref()
        .map(|d| d.tracked_distinct_app_count())
        .unwrap_or(0);
    release_sqlite_heap_memory();

    let mut state = Box::new(BarState {
        hwnd,
        config: config.clone(),
        incoming_config: Arc::clone(&incoming_config),
        speed_monitor,
        wlan_monitor,
        last_sample: initial_sample,
        recent_rx: VecDeque::with_capacity(32),
        recent_tx: VecDeque::with_capacity(32),
        pending_live_samples: Vec::with_capacity(64),
        live_anchor_written: false,
        last_live_nonzero: false,
        dock_tracker: TaskbarDockTracker::new(),
        renderer,
        network_db,
        apps_db,
        live_db,
        cached_db_app_count,
        etw_tracker: None,
        etw_error: String::new(),
        live_apps_watched: false,
        last_status_publish: Instant::now() - Duration::from_secs(10),
        last_published_etw_sig: (false, false, String::new(), 0),
        last_live_apps: Vec::new(),
        pending_deltas: HashMap::new(),
        last_db_flush: Instant::now(),
        tracking_mouse: false,
        is_dragging: false,
        drag_start_cursor: POINT::default(),
        drag_start_win: (0, 0),
        last_work_rect: RECT::default(),
        last_res_key: "1920x1080".to_string(),
        last_rect: (0, 0, 100, 36),
        last_taskbar_top: 0,
        last_monitor_rect: RECT::default(),
        last_dpi: 96,
        is_hidden: true,
        click_through_active: false,
        menu_open: false,
        applied_topmost: true,
        z_burst_remaining: 0,
        in_z_reassert: false,
    });
    state.sync_click_through_style();
    state.sync_startup_flag();
    state.sync_etw_tracker();

    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    let hwnd_raw = hwnd.0 as isize;
    let incoming_for_pipe = Arc::clone(&incoming_config);
    let mut pipe_server = PipeServer::start(BAR_PIPE_NAME, move |msg| {
        let target = HWND(hwnd_raw as *mut _);
        match msg {
            IpcMessage::ConfigUpdated(cfg) => {
                if let Ok(mut lock) = incoming_for_pipe.lock() {
                    *lock = Some(*cfg);
                }
                let _ = unsafe {
                    PostMessageW(Some(target), WM_APP_CONFIG_UPDATED, WPARAM(0), LPARAM(0))
                };
            }
            IpcMessage::ReloadConfigFromDisk => {
                if let Ok(mut lock) = incoming_for_pipe.lock() {
                    *lock = Some(AppConfig::load_or_default());
                }
                let _ = unsafe {
                    PostMessageW(Some(target), WM_APP_CONFIG_UPDATED, WPARAM(0), LPARAM(0))
                };
            }
            IpcMessage::StartEtw => {
                let _ =
                    unsafe { PostMessageW(Some(target), WM_APP_START_ETW, WPARAM(0), LPARAM(0)) };
            }
            IpcMessage::StopEtw => {
                let _ =
                    unsafe { PostMessageW(Some(target), WM_APP_STOP_ETW, WPARAM(0), LPARAM(0)) };
            }
            IpcMessage::WakeBar => {
                let _ =
                    unsafe { PostMessageW(Some(target), WM_APP_WAKE_BAR, WPARAM(0), LPARAM(0)) };
            }
            IpcMessage::FlushNow => {
                let _ =
                    unsafe { PostMessageW(Some(target), WM_APP_FLUSH_NOW, WPARAM(0), LPARAM(0)) };
            }
            IpcMessage::SetLiveAppsWatch(watching) => {
                let _ = unsafe {
                    PostMessageW(
                        Some(target),
                        WM_APP_LIVE_APPS_WATCH,
                        WPARAM(usize::from(watching)),
                        LPARAM(0),
                    )
                };
            }
            IpcMessage::ShutdownBar => {
                spawn_shutdown_watchdog();
                let _ =
                    unsafe { PostMessageW(Some(target), WM_APP_SHUTDOWN, WPARAM(0), LPARAM(0)) };
            }
            _ => {}
        }
    });

    let _hook_guards = install_dock_event_hooks(hwnd);

    unsafe {
        (*state_ptr).update_and_paint(true, true);
        SetTimer(
            Some(hwnd),
            TIMER_SPEED_ID,
            config.refresh_interval_ms.clamp(250, 5000) as u32,
            None,
        );
        SetTimer(Some(hwnd), TIMER_DOCK_ID, 500, None);
        // Trim one-time startup pages 900ms after initial paint
        SetTimer(Some(hwnd), TIMER_TRIM_ID, 900, None);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    spawn_shutdown_watchdog();

    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = KillTimer(Some(hwnd), TIMER_SPEED_ID);
        let _ = KillTimer(Some(hwnd), TIMER_DOCK_ID);
        let _ = KillTimer(Some(hwnd), TIMER_TRIM_ID);
        let _ = KillTimer(Some(hwnd), TIMER_Z_BURST_ID);
        (*state_ptr).flush_pending_deltas();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
    }

    // Release mutex BEFORE stopping PipeServer so any immediate relaunch can acquire cleanly.
    drop(guard_opt);
    pipe_server.stop();
}

fn spawn_dashboard_process(args: &[&str]) {
    if let Some(dash_exe) = resolve_dashboard_exe_path() {
        let _ = Command::new(dash_exe).args(args).spawn();
    }
}

fn open_dashboard_tab(tab: &str, fallback_args: &[&str]) {
    if send_show_tab_to_dashboard(tab).is_err() {
        spawn_dashboard_process(fallback_args);
    }
}

unsafe extern "system" fn bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BarState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let tc_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    let res = catch_unwind(AssertUnwindSafe(|| -> LRESULT {
        let state = &mut *ptr;

        if tc_msg != 0 && msg == tc_msg {
            log_debug("TaskbarCreated broadcast received; resetting taskbar child HWNDs and re-docking");
            state.dock_tracker.reset_after_explorer_restart();
            state.renderer.invalidate_present_cache();
            state.update_and_paint(false, true);
            return LRESULT(0);
        }

        match msg {
            WM_TIMER => {
                if wparam.0 == TIMER_SPEED_ID {
                    state.update_and_paint(true, false);
                } else if wparam.0 == TIMER_DOCK_ID {
                    state.check_dock_and_z_order_lightweight();
                } else if wparam.0 == TIMER_TRIM_ID {
                    let _ = KillTimer(Some(hwnd), TIMER_TRIM_ID);
                    trim_widget_working_set();
                } else if wparam.0 == TIMER_Z_BURST_ID {
                    if state.z_burst_remaining == 0
                        || state.is_hidden
                        || state.is_dragging
                        || state.menu_open
                        || state.config.widget_mode != WidgetMode::DockedTaskbar
                    {
                        state.z_burst_remaining = 0;
                        let _ = KillTimer(Some(hwnd), TIMER_Z_BURST_ID);
                    } else {
                        state.z_burst_remaining = state.z_burst_remaining.saturating_sub(1);
                        if let Some(tray) = state.dock_tracker.shell_tray_hwnd() {
                            if !is_hwnd_above_shell_tray(state.hwnd, tray) || !state.applied_topmost
                            {
                                state.raise_topmost_above_tray_no_activate();
                            }
                        } else {
                            state.raise_topmost_above_tray_no_activate();
                        }
                        if state.z_burst_remaining == 0 {
                            let _ = KillTimer(Some(hwnd), TIMER_Z_BURST_ID);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGED => {
                if !state.in_z_reassert
                    && !state.is_hidden
                    && !state.is_dragging
                    && !state.menu_open
                    && state.config.widget_mode == WidgetMode::DockedTaskbar
                {
                    if let Some(tray) = state.dock_tracker.shell_tray_hwnd() {
                        if !is_hwnd_above_shell_tray(hwnd, tray) {
                            let _ = PostMessageW(Some(hwnd), WM_APP_REDOCK, WPARAM(0), LPARAM(0));
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_APP_REDOCK => {
                clear_redock_queued_flags();
                if wparam.0 == 0 {
                    state.reassert_z_order_only();
                } else if state.config.widget_mode == WidgetMode::DockedTaskbar {
                    state.update_and_paint(false, true);
                } else if !state.is_dragging {
                    state.reassert_z_order_only();
                }
                LRESULT(0)
            }
            WM_APP_CONFIG_UPDATED => {
                let next = state
                    .incoming_config
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take());
                if let Some(cfg) = next {
                    state.apply_new_config(cfg, false);
                }
                LRESULT(0)
            }
            WM_APP_START_ETW => {
                state.config.enable_app_tracker = true;
                state.config.enable_per_app_tracker = true;
                state.sync_etw_tracker();
                LRESULT(0)
            }
            WM_APP_STOP_ETW => {
                state.config.enable_per_app_tracker = false;
                state.sync_etw_tracker();
                LRESULT(0)
            }
            WM_APP_WAKE_BAR => {
                state.is_hidden = false;
                state.dock_tracker.reset_after_explorer_restart();
                state.renderer.invalidate_present_cache();
                state.update_and_paint(true, true);
                LRESULT(0)
            }
            WM_APP_FLUSH_NOW => {
                state.flush_pending_deltas();
                state.publish_runtime_status(true);
                LRESULT(0)
            }
            WM_APP_LIVE_APPS_WATCH => {
                state.live_apps_watched = wparam.0 != 0;
                state.publish_runtime_status(true);
                LRESULT(0)
            }
            WM_QUERYENDSESSION => {
                // Guardrail #2: flush 60s buffered SQLite deltas immediately before Windows reboots/logs off
                state.flush_pending_deltas();
                LRESULT(1)
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    state.flush_pending_deltas();
                }
                LRESULT(0)
            }
            WM_APP_SHUTDOWN => {
                spawn_shutdown_watchdog();
                state.flush_pending_deltas();
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                state.renderer.invalidate_present_cache();
                state.update_and_paint(false, true);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                if state.is_dragging {
                    state.is_dragging = false;
                    let _ = ReleaseCapture();
                }
                state.flush_pending_deltas();
                open_dashboard_tab("overview", &["--dashboard"]);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if state.config.widget_mode == WidgetMode::Floating && !state.config.floating.locked
                {
                    let mut cur = POINT::default();
                    let _ = GetCursorPos(&mut cur);
                    state.is_dragging = true;
                    state.drag_start_cursor = cur;
                    state.drag_start_win = (state.last_rect.0, state.last_rect.1);
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if state.is_dragging {
                    state.is_dragging = false;
                    let _ = ReleaseCapture();
                    let pos = (state.last_rect.0, state.last_rect.1);
                    state
                        .config
                        .floating
                        .positions
                        .insert(state.last_res_key.clone(), pos);
                    let _ = state.config.save_atomic();
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let adapters = enumerate_adapters();
                let strings = strings_for_id(&state.config.language);
                state.menu_open = true;
                let picked = show_context_menu(
                    hwnd,
                    state.last_taskbar_top,
                    state.last_dpi,
                    &state.config,
                    &adapters,
                    strings,
                );
                state.menu_open = false;
                if let Some(action) = picked {
                    match action {
                        MenuAction::OpenMonitor => {
                            state.flush_pending_deltas();
                            open_dashboard_tab("overview", &["--dashboard"]);
                        }
                        MenuAction::OpenUsage => {
                            state.flush_pending_deltas();
                            open_dashboard_tab("usage", &["--usage"]);
                        }
                        MenuAction::OpenSpeedTest => {
                            open_dashboard_tab("speedtest", &["--speedtest"])
                        }
                        MenuAction::OpenAppearance => {
                            open_dashboard_tab("taskbar", &["--settings", "--tab=taskbar"])
                        }
                        MenuAction::ToggleWidgetMode => {
                            let mut cfg = state.config.clone();
                            cfg.widget_mode = match cfg.widget_mode {
                                WidgetMode::DockedTaskbar => WidgetMode::Floating,
                                WidgetMode::Floating => WidgetMode::DockedTaskbar,
                            };
                            state.apply_new_config(cfg, true);
                        }
                        MenuAction::ToggleAlwaysOnTop => {
                            let mut cfg = state.config.clone();
                            cfg.floating.always_on_top = !cfg.floating.always_on_top;
                            state.apply_new_config(cfg, true);
                        }
                        MenuAction::ToggleFloatingLock => {
                            let mut cfg = state.config.clone();
                            cfg.floating.locked = !cfg.floating.locked;
                            state.apply_new_config(cfg, true);
                        }
                        MenuAction::SwitchUnit(unit) => {
                            let mut cfg = state.config.clone();
                            cfg.unit_mode = unit;
                            state.apply_new_config(cfg, true);
                        }
                        MenuAction::SwitchTheme(theme_id) => {
                            let mut cfg = state.config.clone();
                            if cfg.apply_theme(&theme_id) {
                                state.apply_new_config(cfg, true);
                            }
                        }
                        MenuAction::SelectAdapter(filter) => {
                            let mut cfg = state.config.clone();
                            cfg.adapter_filter = filter;
                            state.apply_new_config(cfg, true);
                        }
                        MenuAction::ToggleStartWithWindows => {
                            let next_enabled = !is_start_with_windows_enabled();
                            if let Some(w_exe) = resolve_widget_exe_path() {
                                let _ = set_start_with_windows(next_enabled, &w_exe);
                            }
                            let mut cfg = state.config.clone();
                            cfg.start_with_windows = is_start_with_windows_enabled();
                            state.apply_new_config(cfg, true);
                        }
                        MenuAction::Exit => {
                            spawn_shutdown_watchdog();
                            state.flush_pending_deltas();
                            PostQuitMessage(0);
                        }
                    }
                }
                state.reassert_z_order_only();
                trim_widget_working_set();
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if state.is_dragging {
                    let mut cur = POINT::default();
                    let _ = GetCursorPos(&mut cur);
                    let dx = cur.x - state.drag_start_cursor.x;
                    let dy = cur.y - state.drag_start_cursor.y;
                    let w = state.last_rect.2;
                    let h = state.last_rect.3;
                    let (nx, ny) = snap_floating_pos(
                        state.drag_start_win.0 + dx,
                        state.drag_start_win.1 + dy,
                        w,
                        h,
                        &state.last_work_rect,
                    );
                    state.last_rect.0 = nx;
                    state.last_rect.1 = ny;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                    );
                    return LRESULT(0);
                }

                if !state.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut tme).is_ok() {
                        state.tracking_mouse = true;
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                state.tracking_mouse = false;
                LRESULT(0)
            }
            WM_DESTROY => {
                spawn_shutdown_watchdog();
                state.flush_pending_deltas();
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }));

    match res {
        Ok(lres) => lres,
        Err(_) => {
            log_debug("Recovered from panic in bar_wnd_proc");
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}
