use crate::config::{BackdropMode, ThemePreset};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use window_vibrancy::{apply_acrylic, apply_mica, clear_acrylic, clear_mica};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_BB_ENABLE,
    DWM_BLURBEHIND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromWindow, HRGN, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, VK_F4};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABM_GETSTATE,
    ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetCursorPos, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsZoomed, PostMessageW, SetForegroundWindow,
    SetWindowLongW, SetWindowPos, ShowWindow, GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT,
    HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_NOTOPMOST,
    HWND_TOPMOST, MINMAXINFO, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
    SM_CYSIZEFRAME, STYLESTRUCT, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, WM_CLOSE, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN,
    WM_NCPAINT, WM_SETICON, WM_SETTEXT, WM_STYLECHANGING, WM_SYNCPAINT, WM_SYSKEYDOWN, WS_CAPTION,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};

const FRAMELESS_SUBCLASS_ID: usize = 0x4E53_4D01;
static SUBCLASSED_HWND: AtomicIsize = AtomicIsize::new(0);
/// Tracks whether the active backdrop uses DWM alpha transparency (`Mica` / `Acrylic`) so
/// `WM_ERASEBKGND` can let Slint's transparent-black erase clear newly exposed resize margins
/// without flashing white, while `Solid` skips redundant GDI erases.
static CURRENT_BACKDROP_IS_GLASS: AtomicBool = AtomicBool::new(false);

/// Computes the exact frameless Windows 11 style bits for the Dashboard HWND:
/// - Keeps `WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX` so Windows 11 grants
///   native `DWMWCP_ROUND` rounded corners, DWM drop shadow, Aero Snap, maximize/minimize
///   animations, and `DWMWA_SYSTEMBACKDROP_TYPE` (Mica / Acrylic).
/// - Strips `WS_POPUP` (which disables Aero Snap and system backdrops) AND strips `WS_SYSMENU`:
///   on Windows 11, whenever `WS_CAPTION | WS_SYSMENU` is combined with
///   `DwmExtendFrameIntoClientArea(-1)` and a translucent client surface (Acrylic/Mica), DWM
///   composites faint ghost native `— □ ✕` caption buttons behind the custom Slint titlebar.
///   Removing `WS_SYSMENU` eliminates those ghost buttons 100% at the compositor level while
///   `WM_SYSKEYDOWN(VK_F4)` preserves `Alt+F4` closing cleanly.
#[inline]
fn normalize_frameless_style(style: u32) -> u32 {
    (style & !(WS_POPUP.0 | WS_SYSMENU.0))
        | WS_CAPTION.0
        | WS_THICKFRAME.0
        | WS_MINIMIZEBOX.0
        | WS_MAXIMIZEBOX.0
}

unsafe extern "system" fn frameless_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid: usize,
    _ref_data: usize,
) -> LRESULT {
    match msg {
        // Suppress legacy Win32/UXTheme non-client frame painting.
        WM_NCPAINT | WM_SYNCPAINT => LRESULT(0),

        // In Mica/Acrylic modes, delegate WM_ERASEBKGND to Slint's own `erase_background` subclass
        // which clears newly exposed resize regions with BLACK_BRUSH (`0x00000000` = transparent in
        // DWM alpha) so resizing never flashes white. In opaque Solid mode, skip GDI erase.
        WM_ERASEBKGND => {
            if CURRENT_BACKDROP_IS_GLASS.load(Ordering::Acquire) {
                DefSubclassProc(hwnd, msg, wparam, lparam)
            } else {
                LRESULT(1)
            }
        }

        // Guard against winit ever re-injecting WS_SYSMENU or WS_POPUP after initial creation
        // (e.g. during window flag diffs), keeping ghost DWM caption buttons permanently gone.
        WM_STYLECHANGING => {
            if wparam.0 == (GWL_STYLE.0 as usize) && lparam.0 != 0 {
                let ss = &mut *(lparam.0 as *mut STYLESTRUCT);
                ss.styleNew = normalize_frameless_style(ss.styleNew);
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }

        // Preserve standard Alt+F4 close shortcut when WS_SYSMENU is stripped.
        WM_SYSKEYDOWN => {
            if wparam.0 == (VK_F4.0 as usize) {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }

        WM_NCACTIVATE => {
            if IsIconic(hwnd).as_bool() {
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
            // Return TRUE (1) directly without calling DefWindowProcW: calling DefWindowProcW
            // on Windows 11 + WS_CAPTION + softbuffer GDI causes uxtheme to paint a classic
            // Windows 7 Basic frame & 3D caption border on top of the client area on focus loss.
            LRESULT(1)
        }

        WM_SETTEXT | WM_SETICON => {
            // DefWindowProc paints a classic caption bar during WM_SETTEXT/WM_SETICON whenever
            // WS_VISIBLE and WS_CAPTION are both set; temporarily strip WS_VISIBLE to suppress it.
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_VISIBLE.0) != 0 {
                SetWindowLongW(hwnd, GWL_STYLE, (style & !WS_VISIBLE.0) as i32);
                let res = DefSubclassProc(hwnd, msg, wparam, lparam);
                SetWindowLongW(hwnd, GWL_STYLE, style as i32);
                return res;
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }

        WM_GETMINMAXINFO => {
            if lparam.0 != 0 {
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                    let work = mi.rcWork;
                    let mon = mi.rcMonitor;
                    mmi.ptMaxPosition.x = work.left - mon.left;
                    mmi.ptMaxPosition.y = work.top - mon.top;
                    mmi.ptMaxSize.x = work.right - work.left;
                    mmi.ptMaxSize.y = work.bottom - work.top;
                    return LRESULT(0);
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }

        WM_NCCALCSIZE => {
            if wparam.0 != 0 && lparam.0 != 0 {
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                if IsZoomed(hwnd).as_bool() {
                    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                        let mut work = mi.rcWork;
                        let mut abd = APPBARDATA {
                            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
                            ..Default::default()
                        };
                        if (SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 & ABS_AUTOHIDE) != 0
                            && work.bottom == mi.rcMonitor.bottom
                        {
                            work.bottom -= 2;
                        }
                        params.rgrc[0] = work;
                    } else {
                        let dpi = GetDpiForWindow(hwnd).max(96);
                        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                        let bx = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + pad;
                        let by = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + pad;
                        params.rgrc[0].left += bx;
                        params.rgrc[0].top += by;
                        params.rgrc[0].right -= bx;
                        params.rgrc[0].bottom -= by;
                    }
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }

        WM_NCHITTEST => {
            if IsZoomed(hwnd).as_bool() {
                return LRESULT(HTCLIENT as isize);
            }
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let grip = ((6.0 * (dpi as f32 / 96.0)).round() as i32).max(5);
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let left = x < rc.left + grip;
                let right = x >= rc.right - grip;
                let top = y < rc.top + grip;
                let bottom = y >= rc.bottom - grip;
                let hit = match (top, bottom, left, right) {
                    (true, _, true, _) => HTTOPLEFT,
                    (true, _, _, true) => HTTOPRIGHT,
                    (_, true, true, _) => HTBOTTOMLEFT,
                    (_, true, _, true) => HTBOTTOMRIGHT,
                    (true, _, _, _) => HTTOP,
                    (_, true, _, _) => HTBOTTOM,
                    (_, _, true, _) => HTLEFT,
                    (_, _, _, true) => HTRIGHT,
                    _ => HTCLIENT,
                };
                return LRESULT(hit as isize);
            }
            LRESULT(HTCLIENT as isize)
        }

        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(frameless_subclass_proc), uid);
            SUBCLASSED_HWND.store(0, Ordering::Release);
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }

        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

unsafe fn ensure_frameless_subclass(hwnd: HWND) {
    let already_installed = SUBCLASSED_HWND.swap(hwnd.0 as isize, Ordering::AcqRel) == hwnd.0 as isize;

    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    let cleaned = normalize_frameless_style(style);
    if cleaned != style {
        SetWindowLongW(hwnd, GWL_STYLE, cleaned as i32);
    }

    if !already_installed {
        let _ = SetWindowSubclass(
            hwnd,
            Some(frameless_subclass_proc),
            FRAMELESS_SUBCLASS_ID,
            0,
        );
    }
}

/// Centers the window cleanly inside the monitor work area (`rcWork`) on initial display so
/// 1080p@125% displays never cascade the bottom edge behind the Windows 11 taskbar.
pub fn center_window_on_work_area(window: &slint::Window) {
    let Some(hwnd) = extract_hwnd(window) else {
        return;
    };
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        let mut wr = RECT::default();
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return;
        }
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let work = mi.rcWork;
            let win_w = (wr.right - wr.left).max(1);
            let win_h = (wr.bottom - wr.top).max(1);
            let work_w = (work.right - work.left).max(1);
            let work_h = (work.bottom - work.top).max(1);
            let cx = work.left + ((work_w - win_w) / 2).max(0);
            let cy = work.top + ((work_h - win_h) / 2).max(0);
            let _ = SetWindowPos(
                hwnd,
                None,
                cx,
                cy,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

pub fn extract_hwnd(window: &slint::Window) -> Option<HWND> {
    let handle = window.window_handle();
    let raw = handle.window_handle().ok()?.as_raw();
    match raw {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// Applies Windows 11 frameless chrome, rounded corners, immersive dark mode, and DWM System
/// Backdrop (`Solid`, `Mica`, or `Acrylic`) to a live Dashboard `HWND`.
///
/// Returns `true` when the native `HWND` existed and styles were applied, or `false` if winit has
/// not yet realized the window (callers must NOT cache style state on `false`).
pub fn apply_window_style(window: &slint::Window, backdrop: BackdropMode, theme: &ThemePreset) -> bool {
    let handle = window.window_handle();
    let Some(hwnd) = extract_hwnd(window) else {
        return false;
    };

    CURRENT_BACKDROP_IS_GLASS.store(backdrop != BackdropMode::VibrantSolid, Ordering::Release);

    unsafe {
        // 1. Install frameless subclass & strip WS_SYSMENU/WS_POPUP so DWM never draws ghost
        //    native `— □ ✕` caption buttons behind translucent Acrylic/Mica headers.
        ensure_frameless_subclass(hwnd);

        // 2. Explicitly disable winit's legacy `DwmEnableBlurBehindWindow(TRUE, empty_rgn)`.
        //    When `Window { background: transparent; }` is set, winit 0.30 enables legacy DWM
        //    blur-behind with an empty region (`CreateRectRgn(0, 0, -1, -1)`), which overrides
        //    `DWMSBT_MAINWINDOW` (Mica) on Windows 11 and punches a sharp, unblurred transparency
        //    hole straight to the desktop wallpaper. Disabling it lets official DWM System
        //    Backdrops (Mica & Acrylic) composite cleanly via `DwmExtendFrameIntoClientArea`.
        let disable_bb = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE,
            fEnable: BOOL(0),
            hRgnBlur: HRGN::default(),
            fTransitionOnMaximized: BOOL(0),
        };
        let _ = DwmEnableBlurBehindWindow(hwnd, &disable_bb);

        // 3. Hardware Windows 11 rounded corners + matching Dark/Light DWM material polarity
        //    (must precede DWMWA_SYSTEMBACKDROP_TYPE so Mica/Acrylic initializes in the right tone).
        let corner_pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const c_void,
            std::mem::size_of_val(&corner_pref) as u32,
        );
        let dark_val = BOOL(if theme.is_dark { 1 } else { 0 });
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as *const c_void,
            std::mem::size_of_val(&dark_val) as u32,
        );

        // 4. Extend DWM glass sheet into client area ONLY for Mica/Acrylic.
        //    For Solid, keep a 1px bottom-only margin (zero top-edge caption strip) so DWM
        //    preserves full drop shadows while keeping the client area 100% opaque.
        let margins = match backdrop {
            BackdropMode::VibrantSolid => MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 1,
            },
            BackdropMode::Mica | BackdropMode::Acrylic => MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            },
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        // 5. Apply official Windows 11 DWM System Backdrop Type (with pre-22621 fallback).
        let sbt = match backdrop {
            BackdropMode::Mica => DWMSBT_MAINWINDOW,
            BackdropMode::Acrylic => DWMSBT_TRANSIENTWINDOW,
            BackdropMode::VibrantSolid => DWMSBT_NONE,
        };

        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &sbt as *const _ as *const c_void,
            std::mem::size_of_val(&sbt) as u32,
        )
        .is_err()
        {
            // Fallback for older Windows builds (< 22621)
            match backdrop {
                BackdropMode::Mica => {
                    let _ = clear_acrylic(&handle);
                    let _ = apply_mica(&handle, Some(theme.is_dark));
                }
                BackdropMode::Acrylic => {
                    let _ = clear_mica(&handle);
                    let _ = apply_acrylic(
                        &handle,
                        Some((theme.window_bg.r, theme.window_bg.g, theme.window_bg.b, 215)),
                    );
                }
                BackdropMode::VibrantSolid => {
                    let _ = clear_mica(&handle);
                    let _ = clear_acrylic(&handle);
                }
            }
        }

        // 6. Commit non-client frame & backdrop changes immediately so Frame 1 reflects them.
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    window.request_redraw();
    true
}

pub fn drag_window(window: &slint::Window) {
    // Ensure Slint releases its internal pointer-down grab BEFORE handing drag to Windows.
    let _ = window.dispatch_event_with_result(slint::platform::WindowEvent::PointerExited);

    let handled = window
        .with_winit_window(|winit_win| winit_win.drag_window().is_ok())
        .unwrap_or(false);

    if !handled {
        if let Some(hwnd) = extract_hwnd(window) {
            unsafe {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let lparam = ((pt.y as i16 as i32) << 16) | ((pt.x as i16 as i32) & 0xFFFF);
                let _ = ReleaseCapture();
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_NCLBUTTONDOWN,
                    WPARAM(HTCAPTION as usize),
                    LPARAM(lparam as isize),
                );
            }
        }
    }
}

pub fn minimize_window(window: &slint::Window) {
    if let Some(hwnd) = extract_hwnd(window) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

pub fn toggle_maximize_window(window: &slint::Window) -> bool {
    if let Some(hwnd) = extract_hwnd(window) {
        unsafe {
            let zoomed = IsZoomed(hwnd).as_bool();
            if zoomed {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                return false;
            } else {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                return true;
            }
        }
    }
    false
}

pub fn focus_window(window: &slint::Window) {
    if let Some(hwnd) = extract_hwnd(window) {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }

            let fg = GetForegroundWindow();
            let fg_tid = if !fg.is_invalid() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let my_tid = GetCurrentThreadId();
            let attached =
                fg_tid != 0 && fg_tid != my_tid && AttachThreadInput(my_tid, fg_tid, true).as_bool();

            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);

            if attached {
                let _ = AttachThreadInput(my_tid, fg_tid, false);
            }

            if GetForegroundWindow() != hwnd {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE,
                );
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE,
                );
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}
