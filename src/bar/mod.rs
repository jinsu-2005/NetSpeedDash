pub mod docking;
pub mod menu;
pub mod renderer;

use crate::bar::docking::{
    clear_redock_queued_flags, compute_floating_geometry, current_foreground_hwnd_raw,
    floating_fits_inside_taskbar, has_normal_window_above_desktop, install_dock_event_hooks,
    is_desktop_raised_above, is_foreground_normal_app, is_hwnd_above_shell_tray,
    resolution_key_for_hwnd, set_hook_target_hwnd, should_hide_for_network_state,
    should_hide_for_occlusion_fast, snap_floating_pos_with_taskbar, DockedZOrderPolicy,
    TaskbarDockTracker, ZOrderAction, WM_APP_REDOCK,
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
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_LBUTTON, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetParent, GetTopWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, IsWindow, KillTimer,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SetParent, SetTimer, SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow,
    TranslateMessage, CS_DBLCLKS, GWLP_USERDATA, GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST, HWND_TOP,
    HWND_TOPMOST, IDC_ARROW, MSG, SC_MINIMIZE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
    WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_QUERYENDSESSION, WM_RBUTTONUP, WM_SHOWWINDOW, WM_SYSCOMMAND, WM_TIMER, WM_WINDOWPOSCHANGED,
    WNDCLASSEXW, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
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
/// Short-lived 60 FPS drag tracker active ONLY while the user holds the left mouse button to drag
/// the Floating Widget; guarantees uninterrupted dragging even when detaching from `Shell_TrayWnd`
/// resets cross-process thread input capture. Killed immediately on drop (0% CPU at rest).
const TIMER_DRAG_ID: usize = 4;

#[inline]
fn bar_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("NETSPEED_TRACE_BAR").as_deref() == Ok("1"))
}

#[inline]
fn trace_bar(msg: impl FnOnce() -> String) {
    if bar_trace_enabled() {
        log_debug(&format!("[bar-trace] {}", msg()));
    }
}

const WM_APP_CONFIG_UPDATED: u32 = WM_APP + 102;
const WM_APP_SHUTDOWN: u32 = WM_APP + 103;
const WM_APP_START_ETW: u32 = WM_APP + 104;
const WM_APP_STOP_ETW: u32 = WM_APP + 105;
const WM_APP_WAKE_BAR: u32 = WM_APP + 106;
const WM_APP_FLUSH_NOW: u32 = WM_APP + 107;
const WM_APP_LIVE_APPS_WATCH: u32 = WM_APP + 108;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);
/// Always points to the currently active widget HWND so PipeServer & WinEvent hooks seamlessly
/// follow fresh-HWND host transitions between `Shell_TrayWnd` child mode and top-level popup mode.
static ACTIVE_BAR_HWND: AtomicIsize = AtomicIsize::new(0);

/// Creates a brand-new virgin widget HWND.
///
/// Why virgin HWNDs matter on Windows 11:
/// Once `UpdateLayeredWindow` binds a DWM redirection surface to a top-level `WS_POPUP`, mutating
/// that same HWND in-place via `SetParent(Shell_TrayWnd)` corrupts its layered composition surface.
/// Creating a fresh virgin HWND and applying `WS_CHILD` + `SetParent` BEFORE the very first
/// `UpdateLayeredWindow` call guarantees a clean child composition surface 100% of the time.
fn create_widget_hwnd(
    hinst: HINSTANCE,
    parent_tray: Option<HWND>,
    topmost: bool,
) -> Result<(HWND, Option<HWND>), String> {
    let cls_name = HSTRING::from(BAR_CLASS);
    let want_topmost = parent_tray.is_none() && topmost;
    let ex = if want_topmost {
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE
    } else {
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    };
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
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
    }
    .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

    if let Some(shell_tray) = parent_tray {
        if !shell_tray.is_invalid() && unsafe { IsWindow(Some(shell_tray)) }.as_bool() {
            unsafe {
                let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                let child_style = (style & !WS_POPUP.0) | WS_CHILD.0;
                SetWindowLongW(hwnd, GWL_STYLE, child_style as i32);
                let _ = SetParent(hwnd, Some(shell_tray));
            }
            if unsafe { GetParent(hwnd) }.ok() == Some(shell_tray) {
                return Ok((hwnd, Some(shell_tray)));
            }
            // SetParent was declined by OS/UIPI: tear down child attempt and return clean popup.
            unsafe {
                let _ = SetParent(hwnd, None);
                let _ = DestroyWindow(hwnd);
            }
            return create_widget_hwnd(hinst, None, true);
        }
    }

    Ok((hwnd, None))
}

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
    hinst: HINSTANCE,
    self_ptr: isize,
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
    drag_pending: bool,
    is_dragging: bool,
    drag_start_cursor: POINT,
    drag_start_win: (i32, i32),
    last_work_rect: RECT,
    last_res_key: String,
    last_rect: (i32, i32, i32, i32),
    last_taskbar_top: i32,
    last_taskbar_rect: Option<RECT>,
    last_monitor_rect: RECT,
    last_dpi: u32,
    is_hidden: bool,
    click_through_active: bool,
    menu_open: bool,
    applied_topmost: bool,
    /// Temporary `HWND_TOPMOST` override active ONLY while Show Desktop (`Win+D` / bottom-right
    /// button) has elevated `WorkerW` above non-topmost windows when `always_on_top == false`.
    /// Immediately cleared back to `HWND_NOTOPMOST` the instant any normal app gains focus.
    temp_topmost_for_show_desktop: bool,
    docked_parent: HWND,
    parent_attach_denied_for: HWND,
    z_policy: DockedZOrderPolicy,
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
        #[cfg(feature = "msstore")]
        let want_etw = false;
        #[cfg(not(feature = "msstore"))]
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

    /// Returns `true` if `self.hwnd` is currently hosted cleanly inside `shell_tray`.
    #[inline]
    fn is_hosted_in_tray(&self, shell_tray: HWND) -> bool {
        !shell_tray.is_invalid()
            && self.docked_parent == shell_tray
            && unsafe { IsWindow(Some(shell_tray)) }.as_bool()
            && unsafe { GetParent(self.hwnd) }.ok() == Some(shell_tray)
    }

    /// Atomically replaces `self.hwnd` with a brand-new virgin HWND hosted either inside
    /// `Shell_TrayWnd` (`Some(shell_tray)`) or as a top-level floating popup (`None`).
    ///
    /// Ordering invariant (ZERO flicker, ZERO re-entrant `&mut BarState`, ZERO capture loss):
    /// 1. Create virgin `new_hwnd` (with `GWLP_USERDATA == 0`, so WndProc never re-enters).
    /// 2. Commit frame, paint via `UpdateLayeredWindow`, and show `new_hwnd` FIRST.
    /// 3. Clear `GWLP_USERDATA = 0`, kill timers, hide, unparent, and destroy `old_hwnd` WHILE
    ///    `new_hwnd` STILL has `GWLP_USERDATA == 0` — so any synchronous `WM_CAPTURECHANGED` /
    ///    `WM_DESTROY` / cross-process `AttachThreadInput` detach is 100% non-re-entrant.
    /// 4. Bind `GWLP_USERDATA = self_ptr`, update `ACTIVE_BAR_HWND` & WinEvent hook, restart
    ///    timers, and establish `SetCapture` + `TIMER_DRAG_ID` AFTER detach has completed.
    #[allow(clippy::too_many_arguments)]
    fn swap_to_host(
        &mut self,
        target_parent: Option<HWND>,
        mut screen_x: i32,
        mut screen_y: i32,
        target_w: i32,
        target_h: i32,
        dpi: u32,
        taskbar_height: i32,
        wifi_label: &str,
        transfer_capture: bool,
    ) -> Result<(i32, i32), String> {
        let want_topmost = match self.config.widget_mode {
            WidgetMode::DockedTaskbar => true,
            // While actively dragging, stay TOPMOST so the widget remains visible over the taskbar
            // even when `always_on_top == false`; `finish_drag()` restores NOTOPMOST on desktop drop.
            WidgetMode::Floating => self.config.floating.always_on_top || self.is_dragging,
        };
        let requested_tray = target_parent.filter(|&t| self.parent_attach_denied_for != t);
        let (new_hwnd, actual_parent) =
            create_widget_hwnd(self.hinst, requested_tray, want_topmost)?;

        if requested_tray.is_some() && actual_parent.is_none() {
            if let Some(t) = requested_tray {
                self.parent_attach_denied_for = t;
            }
        }

        // When hosting as a child of Shell_TrayWnd, clamp inside the taskbar client rect so rounded
        // borders are never clipped by 1-2px at the taskbar edges.
        if actual_parent.is_some() {
            if let Some(tb) = self.last_taskbar_rect {
                let max_x = (tb.right - target_w).max(tb.left);
                let max_y = (tb.bottom - target_h).max(tb.top);
                screen_x = screen_x.clamp(tb.left, max_x);
                screen_y = screen_y.clamp(tb.top, max_y);
            }
        }

        let (present_x, present_y) = if let Some(shell_tray) = actual_parent {
            let mut pt = POINT {
                x: screen_x,
                y: screen_y,
            };
            if unsafe { ScreenToClient(shell_tray, &mut pt) }.as_bool() {
                (pt.x, pt.y)
            } else if let Some(tb) = self.last_taskbar_rect {
                (screen_x - tb.left, screen_y - tb.top)
            } else {
                (screen_x, screen_y)
            }
        } else {
            (screen_x, screen_y)
        };

        // Commit virgin frame geometry before UpdateLayeredWindow
        unsafe {
            let z = if actual_parent.is_some() {
                Some(HWND_TOP)
            } else if want_topmost {
                Some(HWND_TOPMOST)
            } else {
                Some(HWND_NOTOPMOST)
            };
            let _ = SetWindowPos(
                new_hwnd,
                z,
                present_x,
                present_y,
                target_w,
                target_h,
                SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }

        self.renderer.invalidate_present_cache();
        let (rw, rh) = match self.renderer.render_and_present(
            new_hwnd,
            present_x,
            present_y,
            &self.config,
            &self.last_sample,
            wifi_label,
            &self.recent_rx,
            &self.recent_tx,
            dpi,
            taskbar_height,
        ) {
            Ok(sz) => sz,
            Err(e) => {
                unsafe {
                    if actual_parent.is_some() {
                        let _ = SetParent(new_hwnd, None);
                    }
                    let _ = DestroyWindow(new_hwnd);
                }
                return Err(e);
            }
        };

        // Make new_hwnd 100% visible BEFORE touching old_hwnd -> zero flicker!
        unsafe {
            let z = if actual_parent.is_some() {
                Some(HWND_TOP)
            } else if want_topmost {
                Some(HWND_TOPMOST)
            } else {
                Some(HWND_NOTOPMOST)
            };
            let show_flags = if actual_parent.is_some() {
                SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW
            } else {
                SWP_NOACTIVATE | SWP_SHOWWINDOW
            };
            let _ = SetWindowPos(new_hwnd, z, present_x, present_y, rw, rh, show_flags);
        }

        let old_hwnd = self.hwnd;
        let old_was_child = !self.docked_parent.is_invalid();

        // Neutralize and completely tear down old_hwnd BEFORE binding GWLP_USERDATA / SetCapture
        // on new_hwnd. Unparenting a cross-process Shell_TrayWnd child detaches implicit Win32
        // thread input queues and resets capture; doing it first guarantees new_hwnd keeps capture
        // and prevents any re-entrant WM_CAPTURECHANGED or WM_DESTROY callback.
        unsafe {
            SetWindowLongPtrW(old_hwnd, GWLP_USERDATA, 0);
            let _ = KillTimer(Some(old_hwnd), TIMER_SPEED_ID);
            let _ = KillTimer(Some(old_hwnd), TIMER_DOCK_ID);
            let _ = KillTimer(Some(old_hwnd), TIMER_TRIM_ID);
            let _ = KillTimer(Some(old_hwnd), TIMER_DRAG_ID);
            let _ = ShowWindow(old_hwnd, SW_HIDE);
            if old_was_child {
                let _ = SetParent(old_hwnd, None);
            }
            let _ = DestroyWindow(old_hwnd);
        }

        // Promote new_hwnd to active widget window
        self.hwnd = new_hwnd;
        self.docked_parent = actual_parent.unwrap_or_default();
        self.applied_topmost = actual_parent.is_none() && want_topmost;
        self.temp_topmost_for_show_desktop = false;
        self.is_hidden = false;
        self.tracking_mouse = false;
        self.click_through_active = false;
        self.z_policy.reset();
        self.last_rect = (screen_x, screen_y, rw, rh);

        unsafe {
            SetWindowLongPtrW(new_hwnd, GWLP_USERDATA, self.self_ptr);
            ACTIVE_BAR_HWND.store(new_hwnd.0 as isize, Ordering::Release);
            set_hook_target_hwnd(new_hwnd);
            SetTimer(
                Some(new_hwnd),
                TIMER_SPEED_ID,
                self.config.refresh_interval_ms.clamp(250, 5000) as u32,
                None,
            );
            SetTimer(Some(new_hwnd), TIMER_DOCK_ID, 500, None);
            if transfer_capture {
                SetCapture(new_hwnd);
                SetTimer(Some(new_hwnd), TIMER_DRAG_ID, 15, None);
            }
        }
        self.sync_click_through_style();

        trace_bar(|| {
            format!(
                "swap_to_host ok: parent={actual_parent:?} screen=({screen_x},{screen_y}) present=({present_x},{present_y}) sz=({rw}x{rh}) capture={transfer_capture}"
            )
        });
        Ok((rw, rh))
    }

    /// Updates the Floating Widget's screen position during an active drag (called from both
    /// `WM_MOUSEMOVE` and `TIMER_DRAG_ID`). Automatically finalizes the drag the instant
    /// `VK_LBUTTON` is released, making dragging 100% immune to cross-process capture drops.
    fn update_drag_position(&mut self) {
        if !self.is_dragging {
            return;
        }
        let lbutton_down = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
        if !lbutton_down {
            self.finish_drag();
            return;
        }
        let mut cur = POINT::default();
        let _ = unsafe { GetCursorPos(&mut cur) };
        let dx = cur.x - self.drag_start_cursor.x;
        let dy = cur.y - self.drag_start_cursor.y;
        let shift_held = unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        let w = self.last_rect.2;
        let h = self.last_rect.3;
        let (nx, ny) = snap_floating_pos_with_taskbar(
            self.drag_start_win.0 + dx,
            self.drag_start_win.1 + dy,
            w,
            h,
            &self.last_work_rect,
            self.last_taskbar_rect.as_ref(),
            shift_held,
        );
        if nx != self.last_rect.0 || ny != self.last_rect.1 {
            self.last_rect.0 = nx;
            self.last_rect.1 = ny;
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    nx,
                    ny,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                );
            }
        }
    }

    /// Completes a Floating Widget drag: stops the drag timer, persists the exact monitor position,
    /// seamlessly swaps to a virgin `Shell_TrayWnd` child HWND if dropped inside the taskbar, or
    /// restores non-topmost Z-order if dropped on the desktop with `always_on_top == false`.
    fn finish_drag(&mut self) {
        let was_dragging = self.is_dragging;
        self.drag_pending = false;
        self.is_dragging = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_DRAG_ID);
            let _ = ReleaseCapture();
        }
        if was_dragging {
            self.last_res_key = resolution_key_for_hwnd(self.hwnd);
            let pos = (self.last_rect.0, self.last_rect.1);
            self.config
                .floating
                .positions
                .insert(self.last_res_key.clone(), pos);
            let _ = self.config.save_atomic();
            self.update_and_paint(false, false);
            if self.docked_parent.is_invalid() {
                self.sync_floating_z_order(true, false, false);
            }
        }
    }

    /// Recovers cleanly if `explorer.exe` restarts and destroys `Shell_TrayWnd` (which sends
    /// `WM_DESTROY` to our child HWND) so the widget stays alive and re-docks automatically.
    fn recover_after_parent_destroy(&mut self) -> bool {
        let want_topmost =
            self.config.widget_mode == WidgetMode::DockedTaskbar || self.config.floating.always_on_top;
        let Ok((new_hwnd, _)) = create_widget_hwnd(self.hinst, None, want_topmost) else {
            return false;
        };
        let old_hwnd = self.hwnd;
        unsafe {
            SetWindowLongPtrW(old_hwnd, GWLP_USERDATA, 0);
            let _ = KillTimer(Some(old_hwnd), TIMER_SPEED_ID);
            let _ = KillTimer(Some(old_hwnd), TIMER_DOCK_ID);
            let _ = KillTimer(Some(old_hwnd), TIMER_TRIM_ID);
            let _ = KillTimer(Some(old_hwnd), TIMER_DRAG_ID);
        }
        self.hwnd = new_hwnd;
        self.docked_parent = HWND::default();
        self.parent_attach_denied_for = HWND::default();
        self.is_hidden = true;
        self.drag_pending = false;
        self.is_dragging = false;
        self.applied_topmost = want_topmost;
        self.temp_topmost_for_show_desktop = false;
        self.z_policy.reset();
        self.dock_tracker.reset_after_explorer_restart();
        self.renderer.invalidate_present_cache();
        unsafe {
            SetWindowLongPtrW(new_hwnd, GWLP_USERDATA, self.self_ptr);
            ACTIVE_BAR_HWND.store(new_hwnd.0 as isize, Ordering::Release);
            set_hook_target_hwnd(new_hwnd);
            SetTimer(
                Some(new_hwnd),
                TIMER_SPEED_ID,
                self.config.refresh_interval_ms.clamp(250, 5000) as u32,
                None,
            );
            SetTimer(Some(new_hwnd), TIMER_DOCK_ID, 500, None);
        }
        log_debug("Shell_TrayWnd parent destroyed (Explorer restart); recovered onto fresh HWND");
        true
    }

    fn detach_docked_child_parent(&mut self) {
        if self.docked_parent.is_invalid() && unsafe { GetParent(self.hwnd) }.is_err() {
            return;
        }
        unsafe {
            let _ = SetParent(self.hwnd, None);
        }
        self.docked_parent = HWND::default();
    }

    /// Keeps our `WS_CHILD | WS_EX_LAYERED` widget at `HWND_TOP` among `Shell_TrayWnd`'s children
    /// (above `DesktopWindowContentBridge` XAML Island) with zero top-level Z-band fighting.
    fn ensure_child_top_in_tray(
        &mut self,
        shell_tray: HWND,
        force_show: bool,
        explicit_rect: Option<(i32, i32, i32, i32)>,
    ) {
        if self.in_z_reassert || self.is_hidden {
            return;
        }
        let already_top = unsafe { GetTopWindow(Some(shell_tray)) }.ok() == Some(self.hwnd);
        if already_top && !force_show && explicit_rect.is_none() {
            return;
        }
        self.in_z_reassert = true;
        let (x, y, w, h, mut flags) = match explicit_rect {
            Some((rx, ry, rw, rh)) => (rx, ry, rw, rh, SWP_NOACTIVATE | SWP_NOSENDCHANGING),
            None => (
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING,
            ),
        };
        if force_show {
            flags |= SWP_FRAMECHANGED | SWP_SHOWWINDOW;
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOP), x, y, w, h, flags);
        }
        self.in_z_reassert = false;
        trace_bar(|| format!("SetWindowPos(HWND_TOP in tray) force_show={force_show} rect={explicit_rect:?}"));
    }

    /// Performs at most ONE non-activating `SetWindowPos(HWND_TOPMOST)` call when needed (never
    /// toggling `HWND_NOTOPMOST`) and records whether Windows 11's shell currently holds an
    /// elevated Z-band (Start, Search, Quick Settings, Tray) so we never spin in a CPU loop.
    fn try_raise_above_tray(&mut self, tray: HWND, foreground_changed: bool) {
        if self.in_z_reassert || self.is_hidden {
            return;
        }
        if !self.docked_parent.is_invalid()
            && self.docked_parent == tray
            && unsafe { GetParent(self.hwnd) }.ok() == Some(tray)
        {
            self.ensure_child_top_in_tray(tray, false, None);
            return;
        }
        let above_before = is_hwnd_above_shell_tray(self.hwnd, tray) && self.applied_topmost;
        let fg = current_foreground_hwnd_raw();
        if self
            .z_policy
            .decide(Instant::now(), above_before, fg, foreground_changed)
            == ZOrderAction::Skip
        {
            return;
        }
        self.in_z_reassert = true;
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
                    | SWP_NOSENDCHANGING
                    | SWP_SHOWWINDOW,
            );
        }
        self.applied_topmost = true;
        self.in_z_reassert = false;
        let above_after = is_hwnd_above_shell_tray(self.hwnd, tray);
        self.z_policy.record_result(above_after, fg);
        trace_bar(|| {
            format!(
                "SetWindowPos(TOPMOST) fg_chg={foreground_changed} above_after={above_after} obscured={}",
                self.z_policy.is_shell_band_obscured()
            )
        });
    }

    /// Unified, single-source-of-truth Z-order controller for Floating mode.
    ///
    /// Invariants:
    /// - Compact Floating widgets parked cleanly inside the taskbar are hosted on a virgin
    ///   `WS_CHILD | WS_EX_LAYERED` HWND inside `Shell_TrayWnd`, so they share the taskbar's DWM
    ///   Z-band and NEVER disappear during Start, Search, System Tray, Quick Settings, or Show
    ///   Desktop (even when `always_on_top == false`).
    /// - Desktop-placed (or taller) Floating widgets run on a clean top-level `WS_POPUP |
    ///   WS_EX_LAYERED` HWND:
    ///   - When `always_on_top == true`: strictly `HWND_TOPMOST`; bounded `DockedZOrderPolicy` if
    ///     overlapping `Shell_TrayWnd` so Start/Search/Tray never trigger a CPU fighting loop.
    ///   - When `always_on_top == false`: strictly `HWND_NOTOPMOST` behind normal app windows,
    ///     while surviving Windows Show Desktop (`Win+D` / bottom-right corner button) by lifting
    ///     temporarily above `WorkerW`/`Progman` until any normal app window rises above the
    ///     desktop or gains foreground again.
    fn sync_floating_z_order(
        &mut self,
        force_apply: bool,
        show_window: bool,
        foreground_changed: bool,
    ) {
        if self.in_z_reassert || self.is_hidden || self.is_dragging {
            return;
        }
        // When a compact floating widget is parked inside Shell_TrayWnd via a virgin WS_CHILD HWND,
        // it shares the taskbar's DWM Z-band automatically — just keep it above XAML bridge.
        if !self.docked_parent.is_invalid() && self.is_hosted_in_tray(self.docked_parent) {
            self.ensure_child_top_in_tray(self.docked_parent, false, None);
            return;
        }
        let show_flag = if show_window {
            SWP_SHOWWINDOW
        } else {
            windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
        };
        let base_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | show_flag;

        if self.config.floating.always_on_top {
            self.temp_topmost_for_show_desktop = false;
            if force_apply || show_window || !self.applied_topmost {
                self.in_z_reassert = true;
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        base_flags | SWP_NOSENDCHANGING,
                    );
                }
                self.applied_topmost = true;
                self.in_z_reassert = false;
                return;
            }
            // If positioned over the taskbar (e.g. tall Glass Card), re-assert above Shell_TrayWnd
            // cleanly using our bounded policy (single HWND_TOPMOST, zero CPU loop during Start).
            let overlaps_tray = self.last_taskbar_rect.is_some_and(|tb| {
                let (x, y, w, h) = self.last_rect;
                x + w > tb.left && x < tb.right && y + h > tb.top && y < tb.bottom
            });
            if overlaps_tray {
                if let Some(tray) = self.dock_tracker.shell_tray_hwnd() {
                    self.try_raise_above_tray(tray, foreground_changed);
                }
            }
            return;
        }

        // `always_on_top == false`:
        // 1. If we previously elevated solely for Show Desktop and either a normal app took focus
        //    OR normal windows rose back above WorkerW/Progman (Show Desktop toggled off), restore
        //    non-topmost order immediately so normal apps cover the widget cleanly.
        if self.temp_topmost_for_show_desktop
            && (is_foreground_normal_app(self.hwnd) || has_normal_window_above_desktop(self.hwnd))
        {
            self.temp_topmost_for_show_desktop = false;
            self.in_z_reassert = true;
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, base_flags);
            }
            self.applied_topmost = false;
            self.in_z_reassert = false;
            trace_bar(|| "Floating Show-Desktop temp topmost cleared -> HWND_NOTOPMOST".to_string());
            return;
        }

        // 2. If Show Desktop (Win+D or bottom-right button) raised WorkerW/Progman above us,
        //    promote temporarily to HWND_TOPMOST while Show Desktop is active so clicking desktop
        //    icons/wallpaper never re-buries or flashes the widget. Cleared immediately in (1).
        if !self.temp_topmost_for_show_desktop && is_desktop_raised_above(self.hwnd) {
            self.in_z_reassert = true;
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    base_flags | SWP_NOSENDCHANGING,
                );
            }
            self.applied_topmost = true;
            self.temp_topmost_for_show_desktop = true;
            self.in_z_reassert = false;
            trace_bar(|| "Floating Show-Desktop detected -> temporary HWND_TOPMOST".to_string());
            return;
        }

        // 3. Steady-state non-topmost enforcement (e.g. toggling Always on Top OFF or showing).
        if !self.temp_topmost_for_show_desktop && (force_apply || self.applied_topmost || show_window) {
            self.in_z_reassert = true;
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, base_flags);
            }
            self.applied_topmost = false;
            self.in_z_reassert = false;
        }
    }

    fn reassert_z_order_only(&mut self, foreground_changed: bool) {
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
                self.z_policy.reset();
                trace_bar(|| format!("SW_HIDE (net={hide_for_net} fs={hide_for_fs})"));
            }
            return;
        }

        if self.is_hidden {
            self.z_policy.reset();
            self.renderer.invalidate_present_cache();
            self.update_and_paint(false, false);
            return;
        }

        if docked {
            if let Some(tray) = self.dock_tracker.shell_tray_hwnd() {
                self.try_raise_above_tray(tray, foreground_changed);
            } else if !self.applied_topmost {
                self.raise_topmost_no_activate();
            }
            return;
        }

        self.sync_floating_z_order(false, false, foreground_changed);
    }

    /// Lightweight 500ms dock health check: skips all rendering & syscalls when position,
    /// visibility, and Z-order are already intact!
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
            let parked_stale = !self.docked_parent.is_invalid()
                && !self.is_hosted_in_tray(self.docked_parent);
            if hide_fs != self.is_hidden || parked_stale {
                self.update_and_paint(false, false);
                return;
            }
            self.sync_floating_z_order(false, false, false);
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

        let parent_stale = self.parent_attach_denied_for != g.shell_tray
            && (self.docked_parent != g.shell_tray
                || unsafe { GetParent(self.hwnd) }.ok() != Some(g.shell_tray));
        if self.is_hidden
            || parent_stale
            || g.dpi != self.last_dpi
            || g.anchor_x != self.last_rect.0
            || g.anchor_y != self.last_rect.1
        {
            self.update_and_paint(false, false);
            return;
        }

        self.try_raise_above_tray(g.shell_tray, false);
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
            self.last_taskbar_rect = fg.taskbar_rect;
            self.last_taskbar_top = fg.taskbar_rect.map(|r| r.top).unwrap_or(0);

            let (final_w, final_h) = self.renderer.measure_widget_size_for_sample(
                &self.config,
                &self.last_sample,
                fg.dpi,
                48,
            );
            let (ax, ay) = if self.is_dragging {
                (self.last_rect.0, self.last_rect.1)
            } else {
                snap_floating_pos_with_taskbar(
                    fg.anchor_x,
                    fg.anchor_y,
                    final_w,
                    final_h,
                    &fg.drag_bounds,
                    fg.taskbar_rect.as_ref(),
                    true,
                )
            };

            if fg.should_hide && !self.is_dragging {
                if !self.is_hidden {
                    let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                    self.is_hidden = true;
                }
                return;
            }

            // Compact floating widgets resting cleanly inside the taskbar bounds are hosted on a
            // fresh virgin WS_CHILD|WS_EX_LAYERED HWND inside Shell_TrayWnd so Start, Search,
            // System Tray, Quick Settings, and Show Desktop (even with Always on Top OFF) NEVER
            // hide or clip them. Dragging or desktop placement uses a pure top-level WS_POPUP HWND.
            let want_tray_parent = !self.is_dragging
                && !fg.shell_tray.is_invalid()
                && self.parent_attach_denied_for != fg.shell_tray
                && fg
                    .taskbar_rect
                    .as_ref()
                    .is_some_and(|tb| floating_fits_inside_taskbar(ax, ay, final_w, final_h, tb));
            let target_parent = if want_tray_parent {
                Some(fg.shell_tray)
            } else {
                None
            };
            let host_matches = match target_parent {
                Some(t) => self.is_hosted_in_tray(t),
                None => self.docked_parent.is_invalid(),
            };

            let (ax, ay) = if want_tray_parent {
                if let Some(tb) = fg.taskbar_rect {
                    (
                        ax.clamp(tb.left, (tb.right - final_w).max(tb.left)),
                        ay.clamp(tb.top, (tb.bottom - final_h).max(tb.top)),
                    )
                } else {
                    (ax, ay)
                }
            } else {
                (ax, ay)
            };

            if !host_matches {
                if let Err(e) = self.swap_to_host(
                    target_parent,
                    ax,
                    ay,
                    final_w,
                    final_h,
                    fg.dpi,
                    48,
                    &wifi_label,
                    false,
                ) {
                    log_debug(&format!("Floating swap_to_host failed: {e}"));
                }
                return;
            }

            let was_hidden = self.is_hidden;
            if was_hidden {
                self.renderer.invalidate_present_cache();
            }
            let (present_x, present_y) = if let Some(shell_tray) = target_parent {
                let mut pt = POINT { x: ax, y: ay };
                if unsafe { ScreenToClient(shell_tray, &mut pt) }.as_bool() {
                    (pt.x, pt.y)
                } else if let Some(tb) = fg.taskbar_rect {
                    (ax - tb.left, ay - tb.top)
                } else {
                    (ax, ay)
                }
            } else {
                (ax, ay)
            };

            match self.renderer.render_and_present(
                self.hwnd,
                present_x,
                present_y,
                &self.config,
                &self.last_sample,
                &wifi_label,
                &self.recent_rx,
                &self.recent_tx,
                fg.dpi,
                48,
            ) {
                Ok((rw, rh)) => {
                    self.last_rect = (ax, ay, rw, rh);
                    self.is_hidden = false;
                    if let Some(shell_tray) = target_parent {
                        self.ensure_child_top_in_tray(
                            shell_tray,
                            was_hidden,
                            if was_hidden {
                                Some((present_x, present_y, rw, rh))
                            } else {
                                None
                            },
                        );
                    } else {
                        self.sync_floating_z_order(was_hidden, was_hidden, false);
                    }
                }
                Err(e) => {
                    log_debug(&format!("Floating render_and_present failed: {e}"));
                }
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
        self.last_taskbar_rect = Some(g.taskbar_rect);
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

        let target_parent = if !geom_final.shell_tray.is_invalid()
            && self.parent_attach_denied_for != geom_final.shell_tray
        {
            Some(geom_final.shell_tray)
        } else {
            None
        };
        let host_matches = match target_parent {
            Some(t) => self.is_hosted_in_tray(t),
            None => self.docked_parent.is_invalid(),
        };

        if !host_matches {
            if let Err(e) = self.swap_to_host(
                target_parent,
                geom_final.anchor_x,
                geom_final.anchor_y,
                final_w,
                final_h,
                geom_final.dpi,
                geom_final.taskbar_height,
                &wifi_label,
                false,
            ) {
                log_debug(&format!("Docked swap_to_host failed: {e}"));
            }
            return;
        }

        let was_hidden = self.is_hidden;
        if was_hidden {
            self.renderer.invalidate_present_cache();
        }
        let (present_x, present_y) = if let Some(shell_tray) = target_parent {
            let mut pt = POINT {
                x: geom_final.anchor_x,
                y: geom_final.anchor_y,
            };
            if unsafe { ScreenToClient(shell_tray, &mut pt) }.as_bool() {
                (pt.x, pt.y)
            } else {
                (
                    geom_final.anchor_x - geom_final.taskbar_rect.left,
                    geom_final.anchor_y - geom_final.taskbar_rect.top,
                )
            }
        } else {
            (geom_final.anchor_x, geom_final.anchor_y)
        };

        if let Ok((rw, rh)) = self.renderer.render_and_present(
            self.hwnd,
            present_x,
            present_y,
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
            if let Some(shell_tray) = target_parent {
                self.ensure_child_top_in_tray(
                    shell_tray,
                    was_hidden,
                    if was_hidden {
                        Some((present_x, present_y, rw, rh))
                    } else {
                        None
                    },
                );
            } else {
                if was_hidden {
                    self.z_policy.reset();
                }
                self.try_raise_above_tray(geom_final.shell_tray, was_hidden);
            }
        }
    }

    fn apply_new_config(&mut self, mut new_cfg: AppConfig, persist: bool) {
        let old_interval = self.config.refresh_interval_ms;
        let mode_changed = self.config.widget_mode != new_cfg.widget_mode;
        let always_on_top_changed =
            self.config.floating.always_on_top != new_cfg.floating.always_on_top;
        let ram_changed = self.config.ultra_widget_ram_mode != new_cfg.ultra_widget_ram_mode;
        if self.config.enable_app_tracker && !new_cfg.enable_app_tracker {
            self.flush_pending_deltas();
        }
        new_cfg.start_with_windows = is_start_with_windows_enabled();
        new_cfg.taskbar.ensure_taskbar_contrast();
        #[cfg(feature = "msstore")]
        {
            new_cfg.enable_per_app_tracker = false;
        }
        if !new_cfg.enable_app_tracker {
            new_cfg.enable_per_app_tracker = false;
        }
        self.config = new_cfg;
        if ram_changed {
            self.renderer
                .set_ultra_ram_mode(self.config.ultra_widget_ram_mode);
        }
        if mode_changed {
            self.drag_pending = false;
            self.is_dragging = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_DRAG_ID);
            }
            self.temp_topmost_for_show_desktop = false;
            self.z_policy.reset();
            self.renderer.invalidate_present_cache();
            self.dock_tracker.reset_after_explorer_restart();
        }
        if always_on_top_changed {
            self.temp_topmost_for_show_desktop = false;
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
        if self.config.widget_mode == WidgetMode::Floating && (always_on_top_changed || mode_changed)
        {
            self.sync_floating_z_order(true, false, false);
        }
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
    #[cfg(feature = "msstore")]
    {
        if config.enable_per_app_tracker {
            config.enable_per_app_tracker = false;
            let _ = config.save_atomic();
        }
    }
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
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: windows::core::PCWSTR(cls_name.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };

    let initial_topmost =
        config.widget_mode == WidgetMode::DockedTaskbar || config.floating.always_on_top;
    let initial_ex = if initial_topmost {
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE
    } else {
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    };
    let hwnd = match unsafe {
        CreateWindowExW(
            initial_ex,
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
        hinst,
        self_ptr: 0,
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
        drag_pending: false,
        is_dragging: false,
        drag_start_cursor: POINT::default(),
        drag_start_win: (0, 0),
        last_work_rect: RECT::default(),
        last_res_key: "1920x1080".to_string(),
        last_rect: (0, 0, 100, 36),
        last_taskbar_top: 0,
        last_taskbar_rect: None,
        last_monitor_rect: RECT::default(),
        last_dpi: 96,
        is_hidden: true,
        click_through_active: false,
        menu_open: false,
        applied_topmost: initial_topmost,
        temp_topmost_for_show_desktop: false,
        docked_parent: HWND::default(),
        parent_attach_denied_for: HWND::default(),
        z_policy: DockedZOrderPolicy::new(),
        in_z_reassert: false,
    });
    state.sync_click_through_style();
    state.sync_startup_flag();
    state.sync_etw_tracker();

    let state_ptr = Box::into_raw(state);
    unsafe {
        (*state_ptr).self_ptr = state_ptr as isize;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }
    ACTIVE_BAR_HWND.store(hwnd.0 as isize, Ordering::Release);

    let incoming_for_pipe = Arc::clone(&incoming_config);
    let mut pipe_server = PipeServer::start(BAR_PIPE_NAME, move |msg| {
        let raw = ACTIVE_BAR_HWND.load(Ordering::Acquire);
        if raw == 0 {
            return;
        }
        let target = HWND(raw as *mut _);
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
        let active_hwnd = (*state_ptr).hwnd;
        SetTimer(
            Some(active_hwnd),
            TIMER_SPEED_ID,
            config.refresh_interval_ms.clamp(250, 5000) as u32,
            None,
        );
        SetTimer(Some(active_hwnd), TIMER_DOCK_ID, 500, None);
        // Trim one-time startup pages 900ms after initial paint
        SetTimer(Some(active_hwnd), TIMER_TRIM_ID, 900, None);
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
        let final_hwnd = (*state_ptr).hwnd;
        ACTIVE_BAR_HWND.store(0, Ordering::Release);
        let _ = ShowWindow(final_hwnd, SW_HIDE);
        (*state_ptr).detach_docked_child_parent();
        let _ = KillTimer(Some(final_hwnd), TIMER_SPEED_ID);
        let _ = KillTimer(Some(final_hwnd), TIMER_DOCK_ID);
        let _ = KillTimer(Some(final_hwnd), TIMER_TRIM_ID);
        let _ = KillTimer(Some(final_hwnd), TIMER_DRAG_ID);
        (*state_ptr).flush_pending_deltas();
        SetWindowLongPtrW(final_hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(final_hwnd);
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
            state.docked_parent = HWND::default();
            state.parent_attach_denied_for = HWND::default();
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
                } else if wparam.0 == TIMER_DRAG_ID {
                    state.update_drag_position();
                }
                LRESULT(0)
            }
            WM_SHOWWINDOW => {
                trace_bar(|| format!("WM_SHOWWINDOW show={} status={}", wparam.0, lparam.0));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_ACTIVATE => {
                trace_bar(|| format!("WM_ACTIVATE state={}", wparam.0 & 0xFFFF));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SYSCOMMAND => {
                // Ignore Show Desktop / MinimizeAll requests so the floating widget never minimizes
                if (wparam.0 & 0xFFF0) == (SC_MINIMIZE as usize) {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_WINDOWPOSCHANGED => {
                // Never repost WM_APP_REDOCK here: doing so creates a Win32 Z-order fighting loop
                // whenever Windows 11 elevates Shell_TrayWnd during Start/Search/Quick Settings.
                trace_bar(|| {
                    format!(
                        "WM_WINDOWPOSCHANGED hidden={} in_reassert={} obscured={}",
                        state.is_hidden,
                        state.in_z_reassert,
                        state.z_policy.is_shell_band_obscured()
                    )
                });
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_APP_REDOCK => {
                clear_redock_queued_flags();
                let foreground_changed = lparam.0 != 0;
                trace_bar(|| {
                    format!(
                        "WM_APP_REDOCK kind={} fg_chg={foreground_changed}",
                        wparam.0
                    )
                });
                if wparam.0 == 0 {
                    state.reassert_z_order_only(foreground_changed);
                } else if state.config.widget_mode == WidgetMode::DockedTaskbar {
                    state.update_and_paint(false, true);
                } else if !state.is_dragging {
                    state.reassert_z_order_only(foreground_changed);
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
                #[cfg(not(feature = "msstore"))]
                {
                    state.config.enable_app_tracker = true;
                    state.config.enable_per_app_tracker = true;
                    state.sync_etw_tracker();
                }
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
                if state.is_dragging || state.drag_pending {
                    state.is_dragging = false;
                    state.drag_pending = false;
                    let _ = KillTimer(Some(state.hwnd), TIMER_DRAG_ID);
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
                    let mut wr = RECT::default();
                    let start_win = if GetWindowRect(hwnd, &mut wr).is_ok() {
                        (wr.left, wr.top)
                    } else {
                        (state.last_rect.0, state.last_rect.1)
                    };
                    state.drag_pending = true;
                    state.is_dragging = false;
                    state.drag_start_cursor = cur;
                    state.drag_start_win = start_win;
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if state.drag_pending || state.is_dragging {
                    state.finish_drag();
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // If capture was interrupted mid-drag while the user still holds LBUTTON (e.g.
                // transient shell toast or cross-process detach), let TIMER_DRAG_ID carry the drag
                // seamlessly until LBUTTON is actually released.
                if state.is_dragging {
                    let lbutton_down =
                        (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
                    if !lbutton_down {
                        state.finish_drag();
                    }
                } else if state.drag_pending {
                    state.drag_pending = false;
                    let _ = ReleaseCapture();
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
                state.reassert_z_order_only(true);
                trim_widget_working_set();
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if state.drag_pending || state.is_dragging {
                    if state.drag_pending {
                        let mut cur = POINT::default();
                        let _ = GetCursorPos(&mut cur);
                        let dx = cur.x - state.drag_start_cursor.x;
                        let dy = cur.y - state.drag_start_cursor.y;
                        if dx.abs() < 3 && dy.abs() < 3 {
                            return LRESULT(0);
                        }
                        state.drag_pending = false;
                        state.is_dragging = true;
                        // If currently hosted inside Shell_TrayWnd, swap atomically to a fresh
                        // virgin TOPMOST WS_POPUP HWND, tear down old child cleanly first, then
                        // bind capture + TIMER_DRAG_ID on the new HWND.
                        if !state.docked_parent.is_invalid() {
                            let wifi_label = if state.config.floating.style
                                == crate::config::FloatingStyle::GlassCard
                            {
                                state.wlan_monitor.active_wifi_label()
                            } else {
                                String::new()
                            };
                            if let Err(e) = state.swap_to_host(
                                None,
                                state.drag_start_win.0,
                                state.drag_start_win.1,
                                state.last_rect.2,
                                state.last_rect.3,
                                state.last_dpi,
                                48,
                                &wifi_label,
                                true,
                            ) {
                                log_debug(&format!("Drag-out swap_to_host failed: {e}"));
                                state.is_dragging = false;
                                let _ = ReleaseCapture();
                                return LRESULT(0);
                            }
                        } else {
                            // Elevate temporarily above Shell_TrayWnd while dragging so dragging
                            // onto the taskbar stays visible even when Always on Top is OFF.
                            if !state.applied_topmost {
                                state.raise_topmost_no_activate();
                            }
                            SetTimer(Some(state.hwnd), TIMER_DRAG_ID, 15, None);
                        }
                    }
                    state.update_drag_position();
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
                // If Shell_TrayWnd was destroyed by an Explorer restart while we were hosted as its
                // child, recover onto a fresh hidden HWND instead of terminating the widget!
                if !state.docked_parent.is_invalid() && state.recover_after_parent_destroy() {
                    return LRESULT(0);
                }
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
