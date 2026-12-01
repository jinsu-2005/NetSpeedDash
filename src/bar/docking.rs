use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetAncestor, GetClassNameW, GetForegroundWindow, GetSystemMetrics,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    PostMessageW, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GA_ROOT, GWL_EXSTYLE, GW_HWNDPREV, OBJID_WINDOW, SM_CXSCREEN,
    SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT,
};

pub const WM_APP_REDOCK: u32 = WM_APP + 101;

static HOOK_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
/// Coalesces rapid bursts of WinEvent callbacks into a single queued `WM_APP_REDOCK` message
/// so Z-order / flyout animations never flood the widget message loop.
static REDOCK_Z_QUEUED: AtomicBool = AtomicBool::new(false);
static REDOCK_GEOM_QUEUED: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn clear_redock_queued_flags() {
    REDOCK_Z_QUEUED.store(false, Ordering::Release);
    REDOCK_GEOM_QUEUED.store(false, Ordering::Release);
}

#[inline]
pub fn set_hook_target_hwnd(target_hwnd: HWND) {
    HOOK_TARGET_HWND.store(target_hwnd.0 as isize, Ordering::Release);
    clear_redock_queued_flags();
}

pub struct WinEventHookGuard(HWINEVENTHOOK);

impl Drop for WinEventHookGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Hook was created by SetWinEventHook on the message thread.
            let _ = unsafe { UnhookWinEvent(self.0) };
        }
    }
}

unsafe extern "system" fn win_event_callback(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    let target = HOOK_TARGET_HWND.load(Ordering::Relaxed);
    if target == 0 {
        return;
    }
    let target_hwnd = HWND(target as *mut _);

    if event == EVENT_SYSTEM_FOREGROUND
        || event == EVENT_SYSTEM_MINIMIZESTART
        || event == EVENT_SYSTEM_MINIMIZEEND
    {
        if !REDOCK_Z_QUEUED.swap(true, Ordering::AcqRel) {
            // LPARAM(1) signals a real foreground/minimize transition so any elevated-shell-band
            // suppression clears immediately when Start/Search/Quick Settings closes.
            let _ = unsafe { PostMessageW(Some(target_hwnd), WM_APP_REDOCK, WPARAM(0), LPARAM(1)) };
        }
        return;
    }

    if event == EVENT_OBJECT_LOCATIONCHANGE && id_object == OBJID_WINDOW.0 && !hwnd.is_invalid() {
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len > 0 {
            let cls = String::from_utf16_lossy(&buf[..len as usize]);
            if cls == "Shell_TrayWnd"
                || cls == "TrayNotifyWnd"
                || cls == "ReBarWindow32"
                || cls == "MSTaskSwWClass"
                || cls.contains("SystemTray")
            {
                if !REDOCK_GEOM_QUEUED.swap(true, Ordering::AcqRel) {
                    let _ = unsafe {
                        PostMessageW(Some(target_hwnd), WM_APP_REDOCK, WPARAM(1), LPARAM(0))
                    };
                }
            }
        }
    }
}

pub fn install_dock_event_hooks(target_hwnd: HWND) -> Vec<WinEventHookGuard> {
    HOOK_TARGET_HWND.store(target_hwnd.0 as isize, Ordering::Relaxed);
    clear_redock_queued_flags();
    let mut guards = Vec::new();
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;

    // Strictly high-signal hooks only: NEVER hook desktop-wide EVENT_OBJECT_REORDER,
    // EVENT_OBJECT_SHOW/HIDE, or EVENT_SYSTEM_CAPTURE*, which fire hundreds of times per second
    // during Start/Search/Quick Settings animations and create Z-order feedback storms.
    for (min_ev, max_ev) in [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
    ] {
        let h = unsafe {
            SetWinEventHook(min_ev, max_ev, None, Some(win_event_callback), 0, 0, flags)
        };
        if !h.is_invalid() {
            guards.push(WinEventHookGuard(h));
        }
    }

    guards
}

struct HandleGuard(windows::Win32::Foundation::HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Returns true for Windows 11 shell / flyout / input / overlay processes whose windows must
/// NEVER be misclassified as fullscreen games or fullscreen apps.
#[inline]
pub fn is_windows_shell_exe_name(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "explorer.exe"
            | "shellexperiencehost.exe"
            | "shellhost.exe"
            | "startmenuexperiencehost.exe"
            | "searchhost.exe"
            | "searchapp.exe"
            | "textinputhost.exe"
            | "widgets.exe"
            | "widgetboard.exe"
            | "widgetservice.exe"
            | "lockapp.exe"
            | "screenclippinghost.exe"
            | "gamebar.exe"
            | "gamebarftserver.exe"
    )
}

/// PID-reuse-safe cache `(pid, creation_time_100ns) -> is_shell_exe` so checking foreground/Z-order
/// windows never allocates strings or queries kernel image paths repeatedly.
static SHELL_PID_CACHE: OnceLock<Mutex<HashMap<(u32, u64), bool>>> = OnceLock::new();

fn is_hwnd_owned_by_shell_process(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return false;
    }

    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let _guard = HandleGuard(handle);

    let mut create_ft = FILETIME::default();
    let mut exit_ft = FILETIME::default();
    let mut kern_ft = FILETIME::default();
    let mut user_ft = FILETIME::default();
    let start_key = if unsafe {
        GetProcessTimes(
            handle,
            &mut create_ft,
            &mut exit_ft,
            &mut kern_ft,
            &mut user_ft,
        )
    }
    .is_ok()
    {
        ((create_ft.dwHighDateTime as u64) << 32) | (create_ft.dwLowDateTime as u64)
    } else {
        0
    };

    let cache_mutex = SHELL_PID_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(64)));
    if let Ok(cache) = cache_mutex.lock() {
        if let Some(&cached) = cache.get(&(pid, start_key)) {
            return cached;
        }
    }

    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let is_shell = if unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok()
    {
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit('\\')
            .next()
            .map(|s| is_windows_shell_exe_name(&s.trim().to_ascii_lowercase()))
            .unwrap_or(false)
    } else {
        false
    };

    if let Ok(mut cache) = cache_mutex.lock() {
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert((pid, start_key), is_shell);
    }

    is_shell
}

/// Checks whether a window class/process belongs to Windows 11 shell chrome, Start, Search,
/// Quick Settings, Notification Center, Action Center, Task View, or XAML light-dismiss islands.
#[inline]
pub fn is_shell_overlay_for_process(cls: &str, proc_exe_lower: Option<&str>) -> bool {
    if let Some(exe) = proc_exe_lower {
        if is_windows_shell_exe_name(exe) {
            return true;
        }
    }
    matches!(
        cls,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "XamlExplorerHostIslandWindow"
            | "Xaml_WindowedPopupClass"
            | "PopupHost"
            | "Windows.UI.Input.InputSite.WindowClass"
            | "TopLevelWindowForOverflowXamlIsland"
            | "NotifyIconOverflowWindow"
            | "TaskListThumbnailWnd"
            | "ControlCenterWindow"
            | "Shell_InputSwitchTopLevelWindow"
            | "Shell_LightDismissOverlay"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
            | "Progman"
            | "WorkerW"
    )
}

/// Windows 11 shell / Quick Settings / Start / Tray popup window classes that must NEVER
/// trigger fullscreen auto-hide when clicked or focused.
#[inline]
pub fn is_shell_overlay_class(cls: &str) -> bool {
    cls == "Windows.UI.Core.CoreWindow" || is_shell_overlay_for_process(cls, None)
}

#[inline]
pub fn should_hide_for_network_state(
    hide_when_network_off: bool,
    has_active_network: bool,
) -> bool {
    hide_when_network_off && !has_active_network
}

/// Fast `<0.002ms` Z-order check returning `true` if `own_hwnd` currently sits above `shell_tray`
/// in the `TOPMOST` window band.
pub fn is_hwnd_above_shell_tray(own_hwnd: HWND, shell_tray: HWND) -> bool {
    if own_hwnd.is_invalid() || shell_tray.is_invalid() {
        return true;
    }
    if !unsafe { IsWindowVisible(own_hwnd) }.as_bool() {
        return false;
    }
    let mut cur = unsafe { GetWindow(shell_tray, GW_HWNDPREV) }.unwrap_or(HWND::default());
    let mut hops = 0usize;
    while !cur.is_invalid() && hops < 128 {
        if cur == own_hwnd {
            return true;
        }
        cur = unsafe { GetWindow(cur, GW_HWNDPREV) }.unwrap_or(HWND::default());
        hops += 1;
    }
    false
}

#[inline]
pub fn current_foreground_hwnd_raw() -> isize {
    unsafe { GetForegroundWindow() }.0 as isize
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZOrderAction {
    /// Already above `Shell_TrayWnd`, rate-limited, or suppressed while Windows 11's shell
    /// holds `Shell_TrayWnd` in an elevated Z-band (Start, Search, Quick Settings, Tray flyout).
    Skip,
    /// Issue ONE single non-activating `SetWindowPos(HWND_TOPMOST)` call (never `HWND_NOTOPMOST`).
    RaiseSingleTopmost,
}

/// Bounded, shell-band-aware Z-order controller preventing Win32 `SetWindowPos` fighting loops
/// and CPU spikes when Windows 11 elevates `Shell_TrayWnd` above `ZBID_DESKTOP` during Start,
/// Search, Quick Settings, or System Tray interactions.
#[derive(Debug, Default)]
pub struct DockedZOrderPolicy {
    shell_band_obscured: bool,
    obscured_fg_hwnd: isize,
    last_attempt: Option<Instant>,
}

impl DockedZOrderPolicy {
    const MIN_RETRY_INTERVAL: Duration = Duration::from_millis(150);
    const OBSCURED_PROBE_INTERVAL: Duration = Duration::from_millis(2000);

    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.shell_band_obscured = false;
        self.obscured_fg_hwnd = 0;
        self.last_attempt = None;
    }

    pub fn is_shell_band_obscured(&self) -> bool {
        self.shell_band_obscured
    }

    pub fn decide(
        &mut self,
        now: Instant,
        above_tray: bool,
        fg_hwnd: isize,
        foreground_changed: bool,
    ) -> ZOrderAction {
        if above_tray {
            self.shell_band_obscured = false;
            self.obscured_fg_hwnd = 0;
            return ZOrderAction::Skip;
        }

        if self.shell_band_obscured {
            let fg_shifted = foreground_changed || fg_hwnd != self.obscured_fg_hwnd;
            if !fg_shifted {
                let due = self
                    .last_attempt
                    .is_none_or(|t| now.saturating_duration_since(t) >= Self::OBSCURED_PROBE_INTERVAL);
                if !due {
                    return ZOrderAction::Skip;
                }
            } else {
                self.shell_band_obscured = false;
            }
        } else if !foreground_changed {
            if let Some(prev) = self.last_attempt {
                if now.saturating_duration_since(prev) < Self::MIN_RETRY_INTERVAL {
                    return ZOrderAction::Skip;
                }
            }
        }

        self.last_attempt = Some(now);
        ZOrderAction::RaiseSingleTopmost
    }

    pub fn record_result(&mut self, above_tray_after: bool, fg_hwnd: isize) {
        if above_tray_after {
            self.shell_band_obscured = false;
            self.obscured_fg_hwnd = 0;
        } else {
            self.shell_band_obscured = true;
            self.obscured_fg_hwnd = fg_hwnd;
        }
    }
}

#[derive(Debug, Clone)]
pub struct TaskbarGeometry {
    pub shell_tray: HWND,
    pub taskbar_rect: RECT,
    pub monitor_rect: RECT,
    pub anchor_x: i32,
    pub anchor_y: i32,
    pub taskbar_height: i32,
    pub dpi: u32,
    pub should_hide: bool,
}

/// Pure-Win32 zero-COM, zero-UIAutomation taskbar dock tracker (`< 0.01 ms` per query, 0 extra DLLs).
pub struct TaskbarDockTracker {
    cached_shell_tray: HWND,
    cached_tray_notify: HWND,
    cached_rebar: HWND,
}

impl Default for TaskbarDockTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskbarDockTracker {
    pub fn new() -> Self {
        Self {
            cached_shell_tray: HWND::default(),
            cached_tray_notify: HWND::default(),
            cached_rebar: HWND::default(),
        }
    }

    /// Resets cached child HWNDs cleanly after `TaskbarCreated` / Explorer restart.
    pub fn reset_after_explorer_restart(&mut self) {
        self.cached_shell_tray = HWND::default();
        self.cached_tray_notify = HWND::default();
        self.cached_rebar = HWND::default();
    }

    pub fn shell_tray_hwnd(&mut self) -> Option<HWND> {
        if !self.cached_shell_tray.is_invalid()
            && unsafe { IsWindowVisible(self.cached_shell_tray) }.as_bool()
        {
            return Some(self.cached_shell_tray);
        }
        let tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.ok()?;
        if tray.is_invalid() {
            return None;
        }
        if tray != self.cached_shell_tray {
            self.cached_shell_tray = tray;
            self.cached_tray_notify = HWND::default();
            self.cached_rebar = HWND::default();
        }
        Some(tray)
    }

    pub fn compute_geometry(
        &mut self,
        own_hwnd: HWND,
        widget_w: i32,
        widget_h: i32,
        offset_x: i32,
        offset_y: i32,
        auto_hide_fullscreen: bool,
        force_refresh_children: bool,
    ) -> Option<TaskbarGeometry> {
        if force_refresh_children {
            self.cached_tray_notify = HWND::default();
            self.cached_rebar = HWND::default();
        }
        let shell_tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.ok()?;
        if shell_tray.is_invalid() {
            self.reset_after_explorer_restart();
            return None;
        }
        if shell_tray != self.cached_shell_tray {
            self.cached_shell_tray = shell_tray;
            self.cached_tray_notify = HWND::default();
            self.cached_rebar = HWND::default();
        }

        let mut taskbar_rect = RECT::default();
        unsafe { GetWindowRect(shell_tray, &mut taskbar_rect) }.ok()?;
        let taskbar_height = (taskbar_rect.bottom - taskbar_rect.top).max(24);
        let taskbar_width = taskbar_rect.right - taskbar_rect.left;
        if taskbar_width <= 0 {
            return None;
        }

        let dpi = unsafe { GetDpiForWindow(shell_tray) }.max(96);
        let scale = dpi as f32 / 96.0;

        let hmon = unsafe { MonitorFromWindow(shell_tray, MONITOR_DEFAULTTONEAREST) };
        let mut mon_info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(hmon, &mut mon_info) }.as_bool() {
            let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1024);
            let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(768);
            mon_info.rcMonitor = RECT {
                left: 0,
                top: 0,
                right: sw,
                bottom: sh,
            };
        }
        let mon = mon_info.rcMonitor;

        let should_hide = should_hide_docked_widget(
            own_hwnd,
            shell_tray,
            &taskbar_rect,
            &mon,
            auto_hide_fullscreen,
        );

        // Locate TrayNotifyWnd (Windows 11 Explorer synchronizes TrayNotifyWnd.left with the exact
        // left edge of the XAML System Tray including the `^` overflow chevron and tray icons).
        if self.cached_tray_notify.is_invalid() {
            if let Ok(tn) =
                unsafe { FindWindowExW(Some(shell_tray), None, w!("TrayNotifyWnd"), None) }
            {
                self.cached_tray_notify = tn;
            }
        }
        if self.cached_rebar.is_invalid() {
            if let Ok(rb) =
                unsafe { FindWindowExW(Some(shell_tray), None, w!("ReBarWindow32"), None) }
            {
                self.cached_rebar = rb;
            }
        }

        let mut tray_left = taskbar_rect.right - (180.0 * scale) as i32;
        if !self.cached_tray_notify.is_invalid() {
            let mut tray_rect = RECT::default();
            if unsafe { GetWindowRect(self.cached_tray_notify, &mut tray_rect) }.is_ok()
                && tray_rect.left > taskbar_rect.left + 80
                && tray_rect.left <= taskbar_rect.right
            {
                tray_left = tray_rect.left;
            } else {
                self.cached_tray_notify = HWND::default();
            }
        }

        // Cross-check ReBarWindow32.right (taskband boundary) if Explorer updated it slightly further left
        if !self.cached_rebar.is_invalid() {
            let mut rebar_rect = RECT::default();
            if unsafe { GetWindowRect(self.cached_rebar, &mut rebar_rect) }.is_ok()
                && rebar_rect.right > taskbar_rect.left + 120
                && rebar_rect.right <= tray_left + 16
                && rebar_rect.right >= tray_left - (96.0 * scale) as i32
            {
                tray_left = tray_left.min(rebar_rect.right);
            }
        }

        let (anchor_x, anchor_y) = compute_dock_anchor_coords(
            &taskbar_rect,
            tray_left,
            widget_w,
            widget_h,
            scale,
            offset_x,
            offset_y,
        );

        Some(TaskbarGeometry {
            shell_tray,
            taskbar_rect,
            monitor_rect: mon,
            anchor_x,
            anchor_y,
            taskbar_height,
            dpi,
            should_hide,
        })
    }
}

/// Pure coordinate math separated for deterministic unit testing across Centered/Left taskbars,
/// overflow chevrons, multi-monitor negative coordinates, and DPI scales.
#[inline]
pub fn compute_dock_anchor_coords(
    taskbar_rect: &RECT,
    tray_left: i32,
    widget_w: i32,
    widget_h: i32,
    scale: f32,
    offset_x: i32,
    offset_y: i32,
) -> (i32, i32) {
    let taskbar_height = (taskbar_rect.bottom - taskbar_rect.top).max(24);
    let gap = (6.0 * scale).round() as i32;
    let raw_x = tray_left - widget_w - gap + offset_x;
    let min_x = taskbar_rect.left + 4;
    let max_x = (taskbar_rect.right - widget_w - 4).max(min_x);
    let anchor_x = raw_x.clamp(min_x, max_x);

    let raw_y = taskbar_rect.top + (taskbar_height - widget_h) / 2 + offset_y;
    let min_y = taskbar_rect.top;
    let max_y = (taskbar_rect.bottom - widget_h).max(min_y);
    let anchor_y = raw_y.clamp(min_y, max_y);
    (anchor_x, anchor_y)
}

fn should_hide_docked_widget(
    own_hwnd: HWND,
    shell_tray: HWND,
    taskbar_rect: &RECT,
    mon: &RECT,
    auto_hide_fullscreen: bool,
) -> bool {
    if !unsafe { IsWindowVisible(shell_tray) }.as_bool() {
        return true;
    }

    // Pure non-blocking monitor intersection check (`<0.001ms`, zero `SHAppBarMessage` cross-process
    // SendMessage to Explorer and zero `shell32.dll` dependency): when an auto-hide taskbar slides
    // off-screen, its visible overlap with `mon` shrinks to `<= 2px`.
    if mon.right > mon.left && mon.bottom > mon.top {
        let vis_h = taskbar_rect.bottom.min(mon.bottom) - taskbar_rect.top.max(mon.top);
        let vis_w = taskbar_rect.right.min(mon.right) - taskbar_rect.left.max(mon.left);
        if vis_h < 10 || vis_w < 10 {
            return true;
        }
    }

    auto_hide_fullscreen && is_fullscreen_active(own_hwnd, shell_tray, mon)
}

/// Fast visibility check for `reassert_z_order_only()` so focus/reorder events never trigger
/// unnecessary repaints or taskbar flickering.
pub fn should_hide_for_occlusion_fast(
    own_hwnd: HWND,
    docked: bool,
    auto_hide_fullscreen: bool,
    last_mon: &RECT,
) -> bool {
    let shell_tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.unwrap_or(HWND::default());
    if docked {
        if shell_tray.is_invalid() {
            return false;
        }
        let mut taskbar_rect = RECT::default();
        if unsafe { GetWindowRect(shell_tray, &mut taskbar_rect) }.is_err() {
            return false;
        }
        let hmon = unsafe { MonitorFromWindow(shell_tray, MONITOR_DEFAULTTONEAREST) };
        let mut mon_info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mon = if unsafe { GetMonitorInfoW(hmon, &mut mon_info) }.as_bool() {
            mon_info.rcMonitor
        } else if last_mon.right > last_mon.left && last_mon.bottom > last_mon.top {
            *last_mon
        } else {
            RECT {
                left: 0,
                top: 0,
                right: unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1024),
                bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(768),
            }
        };
        should_hide_docked_widget(
            own_hwnd,
            shell_tray,
            &taskbar_rect,
            &mon,
            auto_hide_fullscreen,
        )
    } else {
        auto_hide_fullscreen && is_fullscreen_active(own_hwnd, shell_tray, last_mon)
    }
}

fn window_is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

fn effective_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rc = RECT::default();
    let ext = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if ext.is_ok() && rc.right > rc.left && rc.bottom > rc.top {
        return Some(rc);
    }
    unsafe { GetWindowRect(hwnd, &mut rc) }.ok()?;
    Some(rc)
}

fn window_covers_monitor(hwnd: HWND, mon: &RECT, strict_non_overlay: bool) -> bool {
    if hwnd.is_invalid()
        || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || unsafe { IsIconic(hwnd) }.as_bool()
        || window_is_cloaked(hwnd)
    {
        return false;
    }
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0)) != 0 {
        return false;
    }
    if strict_non_overlay && (ex_style & WS_EX_NOACTIVATE.0) != 0 {
        return false;
    }
    let Some(rc) = effective_window_rect(hwnd) else {
        return false;
    };
    rc.left <= mon.left + 2
        && rc.top <= mon.top + 2
        && rc.right >= mon.right - 2
        && rc.bottom >= mon.bottom - 2
}

fn is_shell_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let mut cls_buf = [0u16; 96];
    let len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
    if len > 0 {
        let cls = String::from_utf16_lossy(&cls_buf[..len as usize]);
        if is_shell_overlay_for_process(&cls, None) {
            return true;
        }
    }
    // Always verify process image name (cached by `(pid, start_time)`) across ALL window classes
    // so Start (`StartMenuExperienceHost.exe`), Search (`SearchHost.exe`), Quick Settings
    // (`ShellExperienceHost.exe`), and Explorer flyouts NEVER trigger false fullscreen hiding!
    is_hwnd_owned_by_shell_process(hwnd)
}

fn is_fullscreen_active(own_hwnd: HWND, shell_tray: HWND, mon: &RECT) -> bool {
    // 1. Inspect foreground root window FIRST: if the user is interacting with the Windows taskbar,
    // Start Menu, Search, Quick Settings, Notification Center, or Desktop, the taskbar is actively
    // visible in front — NEVER auto-hide!
    let raw_fg = unsafe { GetForegroundWindow() };
    let fg = if !raw_fg.is_invalid() {
        let root = unsafe { GetAncestor(raw_fg, GA_ROOT) };
        if !root.is_invalid() {
            root
        } else {
            raw_fg
        }
    } else {
        raw_fg
    };

    if !fg.is_invalid() && fg != own_hwnd {
        if fg == shell_tray || is_shell_window(fg) {
            return false;
        }
        if window_covers_monitor(fg, mon, false) {
            return true;
        }
    }

    // 2. Multi-monitor edge case: if focus moved to Monitor 2 while a true non-shell, non-overlay
    // fullscreen window remains above `Shell_TrayWnd` on the taskbar monitor, keep it hidden cleanly.
    if !shell_tray.is_invalid() {
        let tray_mon = unsafe { MonitorFromWindow(shell_tray, MONITOR_DEFAULTTONULL) };
        let mut cur = unsafe { GetWindow(shell_tray, GW_HWNDPREV) }.unwrap_or(HWND::default());
        let mut hops = 0usize;
        while !cur.is_invalid() && hops < 24 {
            hops += 1;
            if cur != own_hwnd && cur != shell_tray && window_covers_monitor(cur, mon, true) {
                let cur_mon = unsafe { MonitorFromWindow(cur, MONITOR_DEFAULTTONULL) };
                if (tray_mon.is_invalid() || cur_mon == tray_mon) && !is_shell_window(cur) {
                    return true;
                }
            }
            cur = unsafe { GetWindow(cur, GW_HWNDPREV) }.unwrap_or(HWND::default());
        }
    }

    false
}

/// Returns virtual desktop bounds across all active monitors so the Floating Widget can be
/// positioned anywhere on screen, including directly over the Windows 11 taskbar.
pub fn virtual_desktop_bounds() -> RECT {
    let x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    if w > 0 && h > 0 {
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    }
}

/// Snaps a floating widget rectangle magnetically within `6px` of the bounds edges.
pub fn snap_floating_pos(raw_x: i32, raw_y: i32, w: i32, h: i32, bounds: &RECT) -> (i32, i32) {
    const SNAP_PX: i32 = 6;
    let min_x = bounds.left;
    let max_x = (bounds.right - w).max(min_x);
    let min_y = bounds.top;
    let max_y = (bounds.bottom - h).max(min_y);

    let mut x = raw_x.clamp(min_x, max_x);
    let mut y = raw_y.clamp(min_y, max_y);

    if (x - min_x).abs() <= SNAP_PX {
        x = min_x;
    } else if (max_x - x).abs() <= SNAP_PX {
        x = max_x;
    }

    if (y - min_y).abs() <= SNAP_PX {
        y = min_y;
    } else if (max_y - y).abs() <= SNAP_PX {
        y = max_y;
    }

    (x, y)
}

/// Gentle, non-sticky taskbar-aware magnetic snap for Floating mode:
/// - Horizontally snaps within `6px` of monitor edges.
/// - Vertically, when the widget fits inside the taskbar height (`h <= taskbar_h`):
///   - Snaps gently within `±8px` of the exact vertical center of the taskbar (`tb.top + (tb_h - h) / 2`),
///     so centering on the taskbar is effortless while dragging out remains completely smooth.
///   - Snaps gently within `±6px` right above the taskbar top edge (`tb.top - h`).
///   - Skips the bottom screen-edge yank whenever horizontally overlapping the taskbar, preventing
///     the widget from being pulled flush to the bottom pixel with an uneven top gap.
/// - Pass `bypass_snap = true` (e.g. while holding `Shift`) for raw pixel-by-pixel placement.
pub fn snap_floating_pos_with_taskbar(
    raw_x: i32,
    raw_y: i32,
    w: i32,
    h: i32,
    bounds: &RECT,
    taskbar_rect: Option<&RECT>,
    bypass_snap: bool,
) -> (i32, i32) {
    const EDGE_SNAP_PX: i32 = 6;
    const TB_CENTER_SNAP_PX: i32 = 8;
    const TB_ABOVE_SNAP_PX: i32 = 6;

    let min_x = bounds.left;
    let max_x = (bounds.right - w).max(min_x);
    let min_y = bounds.top;
    let max_y = (bounds.bottom - h).max(min_y);

    let mut x = raw_x.clamp(min_x, max_x);
    let mut y = raw_y.clamp(min_y, max_y);

    if bypass_snap {
        return (x, y);
    }

    if (x - min_x).abs() <= EDGE_SNAP_PX {
        x = min_x;
    } else if (max_x - x).abs() <= EDGE_SNAP_PX {
        x = max_x;
    }

    if let Some(tb) = taskbar_rect {
        let tb_h = tb.bottom - tb.top;
        let tb_w = tb.right - tb.left;
        let horiz_overlaps_tb = tb_w > 0 && x + w > tb.left && x < tb.right;
        if tb_h >= 24 && horiz_overlaps_tb {
            let above_tb_y = (tb.top - h).clamp(min_y, max_y);
            if h <= tb_h {
                let tb_center_y = (tb.top + (tb_h - h) / 2).clamp(min_y, max_y);
                if (y - tb_center_y).abs() <= TB_CENTER_SNAP_PX {
                    return (x, tb_center_y);
                }
                if (y - above_tb_y).abs() <= TB_ABOVE_SNAP_PX {
                    return (x, above_tb_y);
                }
                if (y - min_y).abs() <= EDGE_SNAP_PX {
                    y = min_y;
                }
                // Deliberately do NOT snap to `max_y` over the taskbar so the user can align
                // freely or stay dead-center without being pulled flush to the bottom pixel.
                return (x, y);
            } else if (y - above_tb_y).abs() <= TB_ABOVE_SNAP_PX {
                return (x, above_tb_y);
            }
        }
    }

    if (y - min_y).abs() <= EDGE_SNAP_PX {
        y = min_y;
    } else if (max_y - y).abs() <= EDGE_SNAP_PX {
        y = max_y;
    }

    (x, y)
}

/// Returns `true` when a compact floating widget sits cleanly inside the taskbar bounds and can
/// be hosted on a fresh virgin `WS_CHILD | WS_EX_LAYERED` HWND inside `Shell_TrayWnd` so Start,
/// Search, System Tray, Quick Settings, and Show Desktop never hide or clip it.
#[inline]
pub fn floating_fits_inside_taskbar(x: i32, y: i32, w: i32, h: i32, tb: &RECT) -> bool {
    let tb_w = tb.right - tb.left;
    let tb_h = tb.bottom - tb.top;
    if tb_w <= 0 || tb_h < 24 || h > tb_h {
        return false;
    }
    x >= tb.left - 4 && x + w <= tb.right + 4 && y >= tb.top - 2 && y + h <= tb.bottom + 2
}

/// Locates the Windows Desktop icon host (`WorkerW` hosting `SHELLDLL_DefView`, or `Progman`).
fn find_desktop_defview_owner() -> HWND {
    let progman = unsafe { FindWindowW(w!("Progman"), None) }.unwrap_or(HWND::default());
    if !progman.is_invalid()
        && unsafe { FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None) }
            .is_ok_and(|h| !h.is_invalid())
    {
        return progman;
    }
    let mut worker = HWND::default();
    for _ in 0..64 {
        match unsafe { FindWindowExW(None, Some(worker), w!("WorkerW"), None) } {
            Ok(w) if !w.is_invalid() => {
                if unsafe { FindWindowExW(Some(w), None, w!("SHELLDLL_DefView"), None) }
                    .is_ok_and(|h| !h.is_invalid())
                {
                    return w;
                }
                worker = w;
            }
            _ => break,
        }
    }
    progman
}

/// Returns `true` when Windows Show Desktop (`Win+D` or bottom-right Show Desktop button) has
/// raised the Desktop window (`WorkerW` hosting `SHELLDLL_DefView`, or `Progman` on Win11 24H2+)
/// above our non-topmost floating widget.
pub fn is_desktop_raised_above(own_hwnd: HWND) -> bool {
    if own_hwnd.is_invalid() {
        return false;
    }
    let desktop = find_desktop_defview_owner();
    let progman = unsafe { FindWindowW(w!("Progman"), None) }.unwrap_or(HWND::default());
    if desktop.is_invalid() && progman.is_invalid() {
        return false;
    }
    let mut cur = unsafe { GetWindow(own_hwnd, GW_HWNDPREV) }.unwrap_or(HWND::default());
    let mut hops = 0usize;
    while !cur.is_invalid() && hops < 256 {
        if (!desktop.is_invalid() && cur == desktop) || (!progman.is_invalid() && cur == progman) {
            return true;
        }
        cur = unsafe { GetWindow(cur, GW_HWNDPREV) }.unwrap_or(HWND::default());
        hops += 1;
    }
    false
}

/// Returns `true` when at least one visible, non-iconic, non-topmost normal application window
/// sits above the Desktop host (`WorkerW`/`Progman`), indicating Windows Show Desktop has ended
/// (even if focus briefly stayed on `Shell_TrayWnd` after clicking the Show Desktop button).
pub fn has_normal_window_above_desktop(own_hwnd: HWND) -> bool {
    let desktop = find_desktop_defview_owner();
    if desktop.is_invalid() {
        return false;
    }
    const WS_EX_TOPMOST_BIT: u32 = 0x0000_0008;
    let mut cur = unsafe { GetWindow(desktop, GW_HWNDPREV) }.unwrap_or(HWND::default());
    let mut hops = 0usize;
    while !cur.is_invalid() && hops < 256 {
        if cur != own_hwnd
            && unsafe { IsWindowVisible(cur) }.as_bool()
            && !unsafe { IsIconic(cur) }.as_bool()
            && !window_is_cloaked(cur)
        {
            let ex = unsafe { GetWindowLongW(cur, GWL_EXSTYLE) } as u32;
            if (ex & (WS_EX_TOPMOST_BIT | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) == 0
                && !is_shell_window(cur)
            {
                return true;
            }
        }
        cur = unsafe { GetWindow(cur, GW_HWNDPREV) }.unwrap_or(HWND::default());
        hops += 1;
    }
    false
}

/// Returns the monitor resolution key (`"{width}x{height}"`) for the monitor containing `hwnd`.
pub fn resolution_key_for_hwnd(hwnd: HWND) -> String {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mon_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut mon_info) }.as_bool() {
        let mon_w = (mon_info.rcMonitor.right - mon_info.rcMonitor.left).max(640);
        let mon_h = (mon_info.rcMonitor.bottom - mon_info.rcMonitor.top).max(480);
        format!("{mon_w}x{mon_h}")
    } else {
        "1920x1080".to_string()
    }
}

/// Returns `true` when the active foreground window is a normal user application (i.e. NOT the
/// Windows Desktop, taskbar, or our own widget), indicating Show Desktop mode is no longer active.
pub fn is_foreground_normal_app(own_hwnd: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() || fg == own_hwnd {
        return false;
    }
    !is_shell_window(fg)
}

#[derive(Debug, Clone)]
pub struct FloatingGeometry {
    pub shell_tray: HWND,
    pub taskbar_rect: Option<RECT>,
    pub monitor_rect: RECT,
    pub work_rect: RECT,
    pub drag_bounds: RECT,
    pub resolution_key: String,
    pub anchor_x: i32,
    pub anchor_y: i32,
    pub dpi: u32,
    pub should_hide: bool,
}

pub fn compute_floating_geometry(
    own_hwnd: HWND,
    widget_w: i32,
    widget_h: i32,
    saved_positions: &HashMap<String, (i32, i32)>,
    hide_in_fullscreen: bool,
) -> FloatingGeometry {
    let hmon = unsafe { MonitorFromWindow(own_hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mon_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmon, &mut mon_info) }.as_bool() {
        mon_info.rcMonitor = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        mon_info.rcWork = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
    }

    let mon = mon_info.rcMonitor;
    let work = mon_info.rcWork;
    let drag_bounds = virtual_desktop_bounds();
    let mon_w = (mon.right - mon.left).max(640);
    let mon_h = (mon.bottom - mon.top).max(480);
    let res_key = format!("{mon_w}x{mon_h}");

    let shell_tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.unwrap_or(HWND::default());
    let taskbar_rect = if !shell_tray.is_invalid() && unsafe { IsWindowVisible(shell_tray) }.as_bool() {
        let mut tr = RECT::default();
        if unsafe { GetWindowRect(shell_tray, &mut tr) }.is_ok()
            && tr.right > tr.left
            && tr.bottom > tr.top
        {
            Some(tr)
        } else {
            None
        }
    } else {
        None
    };

    let dpi = if !own_hwnd.is_invalid() {
        unsafe { GetDpiForWindow(own_hwnd) }.max(96)
    } else if !shell_tray.is_invalid() {
        unsafe { GetDpiForWindow(shell_tray) }.max(96)
    } else {
        96
    };

    let should_hide = hide_in_fullscreen && is_fullscreen_active(own_hwnd, shell_tray, &mon);

    let (anchor_x, anchor_y) = if let Some(&(sx, sy)) = saved_positions.get(&res_key) {
        // Clamp saved coordinates inside the virtual desktop without altering custom user offsets.
        snap_floating_pos_with_taskbar(
            sx,
            sy,
            widget_w,
            widget_h,
            &drag_bounds,
            taskbar_rect.as_ref(),
            true,
        )
    } else {
        let margin = ((24.0 * (dpi as f32 / 96.0)).round() as i32).max(16);
        let raw_x = (work.right - widget_w - margin).max(work.left);
        let raw_y = (work.bottom - widget_h - margin).max(work.top);
        snap_floating_pos(raw_x, raw_y, widget_w, widget_h, &work)
    };

    FloatingGeometry {
        shell_tray,
        taskbar_rect,
        monitor_rect: mon,
        work_rect: work,
        drag_bounds,
        resolution_key: res_key,
        anchor_x,
        anchor_y,
        dpi,
        should_hide,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_overlay_whitelist_covers_all_win11_flyouts_start_search_and_tray_islands() {
        for cls in [
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Windows.UI.Core.CoreWindow",
            "XamlExplorerHostIslandWindow",
            "Xaml_WindowedPopupClass",
            "PopupHost",
            "Windows.UI.Input.InputSite.WindowClass",
            "TopLevelWindowForOverflowXamlIsland",
            "NotifyIconOverflowWindow",
            "TaskListThumbnailWnd",
            "ControlCenterWindow",
            "Shell_InputSwitchTopLevelWindow",
            "Shell_LightDismissOverlay",
            "MultitaskingViewFrame",
            "Progman",
            "WorkerW",
        ] {
            assert!(is_shell_overlay_class(cls), "{cls} should be whitelisted");
        }
        assert!(!is_shell_overlay_class("Chrome_WidgetWin_1"));
        assert!(!is_shell_overlay_class("UnrealWindow"));
    }

    #[test]
    fn shell_process_whitelist_covers_any_window_class_for_start_search_and_quick_settings() {
        for exe in [
            "startmenuexperiencehost.exe",
            "searchhost.exe",
            "shellexperiencehost.exe",
            "shellhost.exe",
            "explorer.exe",
            "widgets.exe",
            "widgetboard.exe",
            "textinputhost.exe",
        ] {
            // Even when Start/Search/Quick Settings uses ApplicationFrameWindow or an arbitrary custom class:
            assert!(
                is_shell_overlay_for_process("ApplicationFrameWindow", Some(exe)),
                "{exe} must always be treated as shell overlay"
            );
            assert!(is_shell_overlay_for_process("CustomShellHost", Some(exe)));
        }
        assert!(!is_shell_overlay_for_process(
            "Windows.UI.Core.CoreWindow",
            Some("zunevideo.exe")
        ));
        assert!(!is_shell_overlay_for_process(
            "Chrome_WidgetWin_1",
            Some("msedge.exe")
        ));
    }

    #[test]
    fn dock_anchor_coords_work_across_dpi_multimonitor_and_offsets() {
        let tb = RECT {
            left: 0,
            top: 1020,
            right: 1920,
            bottom: 1080,
        };
        let (ax, ay) = compute_dock_anchor_coords(&tb, 1560, 92, 40, 1.25, 0, 0);
        // 1560 - 92 - round(6 * 1.25 = 8) = 1460; centered vertically at 1020 + (60 - 40)/2 = 1030
        assert_eq!(ax, 1460);
        assert_eq!(ay, 1030);

        // Negative secondary monitor coordinates clamp safely inside monitor taskbar bounds
        let tb_left_mon = RECT {
            left: -1920,
            top: 1032,
            right: 0,
            bottom: 1080,
        };
        let (ax2, ay2) = compute_dock_anchor_coords(&tb_left_mon, -210, 88, 34, 1.0, 0, 0);
        assert_eq!(ax2, -210 - 88 - 6);
        assert_eq!(ay2, 1032 + (48 - 34) / 2);
    }

    #[test]
    fn floating_bounds_allow_positioning_over_taskbar() {
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let tb = RECT {
            left: 0,
            top: 1020,
            right: 1920,
            bottom: 1080,
        };
        let (x, y) = snap_floating_pos(1600, 1050, 110, 36, &monitor);
        assert_eq!(x, 1600);
        assert_eq!(y, 1044); // Bottom edge of monitor (over the taskbar!)

        // Smart taskbar center snap centers a 40px widget inside a 60px taskbar (1020 + 10 = 1030)
        let (cx, cy) =
            snap_floating_pos_with_taskbar(1400, 1034, 110, 40, &monitor, Some(&tb), false);
        assert_eq!(cx, 1400);
        assert_eq!(cy, 1030);
        assert!(floating_fits_inside_taskbar(cx, cy, 110, 40, &tb));

        // Moving smoothly out of the ±8px center zone MUST NOT trap the widget inside the taskbar!
        let (_, moved_up) =
            snap_floating_pos_with_taskbar(1400, 1015, 110, 40, &monitor, Some(&tb), false);
        assert_eq!(moved_up, 1015);
        assert!(!floating_fits_inside_taskbar(1400, moved_up, 110, 40, &tb));

        // Tall Glass Card (108px > 60px taskbar) must never attach inside taskbar
        assert!(!floating_fits_inside_taskbar(1400, 972, 258, 108, &tb));

        // Holding Shift (bypass_snap = true) preserves exact pixel coordinates
        let (_, raw_y) =
            snap_floating_pos_with_taskbar(1400, 1034, 110, 40, &monitor, Some(&tb), true);
        assert_eq!(raw_y, 1034);
    }

    #[test]
    fn network_off_auto_hide_respects_toggle() {
        assert!(should_hide_for_network_state(true, false));
        assert!(!should_hide_for_network_state(true, true));
        assert!(!should_hide_for_network_state(false, false));
        assert!(!should_hide_for_network_state(false, true));
    }

    #[test]
    fn z_order_policy_breaks_start_menu_fighting_loop_and_recovers_immediately_on_close() {
        let mut policy = DockedZOrderPolicy::new();
        let t0 = Instant::now();
        let start_fg: isize = 0x1001;
        let app_fg: isize = 0x2002;

        // Already above tray -> Skip (zero SetWindowPos)
        assert_eq!(policy.decide(t0, true, app_fg, false), ZOrderAction::Skip);

        // Start opens -> shell elevates tray above ZBID_DESKTOP -> single attempt allowed
        assert_eq!(
            policy.decide(t0, false, start_fg, true),
            ZOrderAction::RaiseSingleTopmost
        );
        // SetWindowPos(HWND_TOPMOST) could not climb above elevated shell band -> record obscured
        policy.record_result(false, start_fg);
        assert!(policy.is_shell_band_obscured());

        // Subsequent ticks while Start remains open MUST skip (breaks 5% CPU loop!)
        for ms in [50u64, 200, 500, 1000, 1500] {
            assert_eq!(
                policy.decide(t0 + Duration::from_millis(ms), false, start_fg, false),
                ZOrderAction::Skip,
                "must suppress fighting at +{ms}ms while Start is open"
            );
        }

        // Slow 2s gentle fallback probe still works if a tray popup closes without fg shift
        assert_eq!(
            policy.decide(t0 + Duration::from_millis(2050), false, start_fg, false),
            ZOrderAction::RaiseSingleTopmost
        );
        policy.record_result(false, start_fg);

        // The instant Start closes (foreground shifts back to app), recover IMMEDIATELY!
        assert_eq!(
            policy.decide(t0 + Duration::from_millis(2080), false, app_fg, true),
            ZOrderAction::RaiseSingleTopmost
        );
        policy.record_result(true, app_fg);
        assert!(!policy.is_shell_band_obscured());
    }
}
