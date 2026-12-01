use crate::bar::renderer::{CpuSurface, CpuTextEngine};
use crate::config::{AdapterFilterMode, AppConfig, RgbaColor, ThemePreset, UnitMode, WidgetMode};
use crate::i18n::Strings;
use crate::network::speed::AdapterInfo;
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::core::{w, BOOL, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, PtInRect,
    UpdateWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, LoadCursorW, PostMessageW, RegisterClassExW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
    WA_INACTIVE, WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NULL, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const POPUP_CLASS: &str = "NetSpeedDashGlassPopupClass";
static POPUP_CLASS_REG: OnceLock<()> = OnceLock::new();

const ID_OPEN_MONITOR: u32 = 1001;
const ID_OPEN_USAGE: u32 = 1002;
const ID_OPEN_SPEEDTEST: u32 = 1003;
const ID_OPEN_APPEARANCE: u32 = 1004;
const ID_TOGGLE_WIDGET_MODE: u32 = 1005;
const ID_TOGGLE_LOCK_POS: u32 = 1006;
const ID_START_WINDOWS: u32 = 1007;
const ID_EXIT_APP: u32 = 1008;
const ID_TOGGLE_ALWAYS_TOP: u32 = 1009;

const ID_UNIT_BASE: u32 = 2000;
const ID_THEME_BASE: u32 = 3000;
const ID_ADAPTER_AUTO_PHYS: u32 = 4000;
const ID_ADAPTER_ALL: u32 = 4001;
const ID_ADAPTER_PIN_BASE: u32 = 4100;

pub enum MenuAction {
    OpenMonitor,
    OpenUsage,
    OpenSpeedTest,
    OpenAppearance,
    ToggleWidgetMode,
    ToggleFloatingLock,
    ToggleAlwaysOnTop,
    SwitchUnit(UnitMode),
    SwitchTheme(String),
    SelectAdapter(AdapterFilterMode),
    ToggleStartWithWindows,
    Exit,
}

#[derive(Clone, Copy)]
enum MenuIcon {
    Monitor,
    Usage,
    SpeedTest,
    Appearance,
    FloatDock,
    Lock,
    Units,
    Themes,
    Adapter,
    Startup,
    Exit,
    SubCheck,
}

#[derive(Clone)]
enum EntryKind {
    Action {
        id: u32,
        label: String,
        checked: bool,
        icon: MenuIcon,
    },
    Submenu {
        label: String,
        icon: MenuIcon,
        items: Vec<(u32, String, bool)>,
    },
    Separator,
}

#[derive(Clone)]
struct LayoutRow {
    kind: EntryKind,
    y: i32,
    h: i32,
}

struct PopupPanelState {
    hwnd: HWND,
    is_submenu: bool,
    parent_hwnd: HWND,
    rows: Vec<LayoutRow>,
    width: i32,
    height: i32,
    hovered_idx: Option<usize>,
    open_sub_idx: Option<usize>,
    tracking_leave: bool,
    surface: Option<CpuSurface>,
    text_engine: CpuTextEngine,
    font_family: String,
    theme: ThemePreset,
    dpi: u32,
    shared: *mut SharedPopupResult,
}

struct SharedPopupResult {
    chosen_id: Option<u32>,
    done: bool,
    sub_hwnd: HWND,
    sub_panel: *mut PopupPanelState,
}

struct WindowGuard(HWND);
impl Drop for WindowGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
}

fn ensure_popup_class_registered() -> Result<(), String> {
    if POPUP_CLASS_REG.get().is_some() {
        return Ok(());
    }
    let hmod = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let cls_name = HSTRING::from(POPUP_CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(popup_wnd_proc),
        hInstance: windows::Win32::Foundation::HINSTANCE(hmod.0),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: windows::core::PCWSTR(cls_name.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
    let _ = POPUP_CLASS_REG.set(());
    Ok(())
}

/// Applies genuine Windows 11 Fluent 2 Acrylic (`DWMSBT_TRANSIENTWINDOW`) + native rounded corners
/// + elevation shadow over non-layered `WS_POPUP` menu windows.
fn apply_fluent_menu_backdrop(hwnd: HWND, is_dark: bool) {
    unsafe {
        let corner_pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const c_void,
            std::mem::size_of_val(&corner_pref) as u32,
        );
        let dark_val = BOOL(if is_dark { 1 } else { 0 });
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as *const c_void,
            std::mem::size_of_val(&dark_val) as u32,
        );
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let sbt = DWMSBT_TRANSIENTWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &sbt as *const _ as *const c_void,
            std::mem::size_of_val(&sbt) as u32,
        );
    }
}

pub fn show_context_menu(
    owner_hwnd: HWND,
    taskbar_top: i32,
    dpi: u32,
    config: &AppConfig,
    adapters: &[AdapterInfo],
    strings: &Strings,
) -> Option<MenuAction> {
    if ensure_popup_class_registered().is_err() {
        return None;
    }

    let units = [
        (UnitMode::AutoBits, strings.unit_auto_bits),
        (UnitMode::AutoBytes, strings.unit_auto_bytes),
        (UnitMode::FixedMbps, "Mbps"),
        (UnitMode::FixedMBps, "MB/s"),
        (UnitMode::FixedKbps, "Kbps"),
        (UnitMode::FixedKBps, "KB/s"),
    ];
    let themes = config.all_themes();
    let visible_adapters: Vec<&AdapterInfo> = adapters
        .iter()
        .filter(|a| {
            let is_pinned = matches!(
                &config.adapter_filter,
                AdapterFilterMode::Pinned(g) if g.eq_ignore_ascii_case(&a.guid) || *g == a.alias
            );
            config.show_virtual_adapters || !a.is_vpn_or_virtual || is_pinned
        })
        .collect();

    let mut entries = vec![
        EntryKind::Action {
            id: ID_OPEN_MONITOR,
            label: strings.menu_open_monitor.to_string(),
            checked: false,
            icon: MenuIcon::Monitor,
        },
        EntryKind::Action {
            id: ID_OPEN_USAGE,
            label: strings.menu_data_usage.to_string(),
            checked: false,
            icon: MenuIcon::Usage,
        },
        EntryKind::Action {
            id: ID_OPEN_SPEEDTEST,
            label: strings.menu_speed_test.to_string(),
            checked: false,
            icon: MenuIcon::SpeedTest,
        },
        EntryKind::Action {
            id: ID_OPEN_APPEARANCE,
            label: strings.menu_appearance.to_string(),
            checked: false,
            icon: MenuIcon::Appearance,
        },
        EntryKind::Separator,
        EntryKind::Action {
            id: ID_TOGGLE_WIDGET_MODE,
            label: if config.widget_mode == WidgetMode::DockedTaskbar {
                strings.menu_switch_floating.to_string()
            } else {
                strings.menu_switch_docked.to_string()
            },
            checked: false,
            icon: MenuIcon::FloatDock,
        },
    ];

    if config.widget_mode == WidgetMode::Floating {
        entries.push(EntryKind::Action {
            id: ID_TOGGLE_ALWAYS_TOP,
            label: strings.always_on_top.to_string(),
            checked: config.floating.always_on_top,
            icon: MenuIcon::FloatDock,
        });
        entries.push(EntryKind::Action {
            id: ID_TOGGLE_LOCK_POS,
            label: strings.menu_lock_position.to_string(),
            checked: config.floating.locked,
            icon: MenuIcon::Lock,
        });
    }

    entries.push(EntryKind::Submenu {
        label: strings.menu_units.to_string(),
        icon: MenuIcon::Units,
        items: units
            .iter()
            .enumerate()
            .map(|(i, (m, lbl))| (ID_UNIT_BASE + i as u32, lbl.to_string(), config.unit_mode == *m))
            .collect(),
    });
    entries.push(EntryKind::Submenu {
        label: strings.menu_themes.to_string(),
        icon: MenuIcon::Themes,
        items: themes
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    ID_THEME_BASE + i as u32,
                    t.name.clone(),
                    config.active_theme_id == t.id,
                )
            })
            .collect(),
    });

    let mut ad_items = vec![
        (
            ID_ADAPTER_AUTO_PHYS,
            strings.auto_label.to_string(),
            config.adapter_filter == AdapterFilterMode::VpnAwarePhysical,
        ),
        (
            ID_ADAPTER_ALL,
            strings.all_active_adapters.to_string(),
            config.adapter_filter == AdapterFilterMode::AllActive,
        ),
    ];
    for (i, a) in visible_adapters.iter().enumerate() {
        let checked = matches!(
            &config.adapter_filter,
            AdapterFilterMode::Pinned(g) if g.eq_ignore_ascii_case(&a.guid) || *g == a.alias
        );
        ad_items.push((ID_ADAPTER_PIN_BASE + i as u32, a.alias.clone(), checked));
    }
    entries.push(EntryKind::Submenu {
        label: strings.menu_adapter.to_string(),
        icon: MenuIcon::Adapter,
        items: ad_items,
    });
    entries.push(EntryKind::Separator);
    entries.push(EntryKind::Action {
        id: ID_START_WINDOWS,
        label: strings.menu_start_windows.to_string(),
        checked: config.start_with_windows,
        icon: MenuIcon::Startup,
    });
    entries.push(EntryKind::Action {
        id: ID_EXIT_APP,
        label: strings.menu_exit.to_string(),
        checked: false,
        icon: MenuIcon::Exit,
    });

    let lang = crate::i18n::Language::from_id(&config.language);
    let menu_font = crate::fonts::resolve_ui_font_for_language("Segoe UI Variable", lang);

    let mut main_text_engine = CpuTextEngine::new().ok()?;
    let mut sub_text_engine = CpuTextEngine::new().ok()?;
    main_text_engine.set_ultra_ram_mode(config.ultra_widget_ram_mode);
    sub_text_engine.set_ultra_ram_mode(config.ultra_widget_ram_mode);
    main_text_engine.set_locale(lang.dwrite_locale());
    sub_text_engine.set_locale(lang.dwrite_locale());

    let theme = config.resolve_theme();
    let scale = (dpi as f32 / 96.0).clamp(1.0, 2.5);
    let (rows, width, height) = layout_entries(&mut main_text_engine, &entries, scale, &menu_font);

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mon_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if unsafe { GetMonitorInfoW(hmon, &mut mon_info) }.as_bool() {
        mon_info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        }
    };

    let x = pt
        .x
        .clamp(work.left + 8, (work.right - width - 8).max(work.left + 8));
    let mut y = if config.widget_mode == WidgetMode::DockedTaskbar && taskbar_top > height + 16 {
        taskbar_top - height - 6
    } else if pt.y - height - 6 >= work.top + 8 {
        pt.y - height - 6
    } else {
        pt.y + 4
    };
    y = y.clamp(work.top + 8, (work.bottom - height - 8).max(work.top + 8));

    let Ok(hmod) = (unsafe { GetModuleHandleW(None) }) else {
        return None;
    };
    let hinst = windows::Win32::Foundation::HINSTANCE(hmod.0);
    let cls_name = HSTRING::from(POPUP_CLASS);

    // Non-layered WS_POPUP windows so Windows 11 DWM Acrylic + native shadow work authentically.
    let main_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            windows::core::PCWSTR(cls_name.as_ptr()),
            w!("NetSpeedDash Menu"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinst),
            None,
        )
    }
    .ok()?;
    let _main_guard = WindowGuard(main_hwnd);
    apply_fluent_menu_backdrop(main_hwnd, theme.is_dark);

    let sub_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            windows::core::PCWSTR(cls_name.as_ptr()),
            w!("NetSpeedDash Submenu"),
            WS_POPUP,
            0,
            0,
            200,
            100,
            Some(main_hwnd),
            None,
            Some(hinst),
            None,
        )
    }
    .ok()?;
    let _sub_guard = WindowGuard(sub_hwnd);
    apply_fluent_menu_backdrop(sub_hwnd, theme.is_dark);

    let mut shared = Box::new(SharedPopupResult {
        chosen_id: None,
        done: false,
        sub_hwnd,
        sub_panel: std::ptr::null_mut(),
    });
    let shared_ptr = &mut *shared as *mut SharedPopupResult;

    let sub_state = Box::new(PopupPanelState {
        hwnd: sub_hwnd,
        is_submenu: true,
        parent_hwnd: main_hwnd,
        rows: Vec::new(),
        width: 200,
        height: 100,
        hovered_idx: None,
        open_sub_idx: None,
        tracking_leave: false,
        surface: None,
        text_engine: sub_text_engine,
        font_family: menu_font.clone(),
        theme: theme.clone(),
        dpi,
        shared: shared_ptr,
    });
    let sub_ptr = Box::into_raw(sub_state);
    shared.sub_panel = sub_ptr;

    let main_state = Box::new(PopupPanelState {
        hwnd: main_hwnd,
        is_submenu: false,
        parent_hwnd: HWND::default(),
        rows,
        width,
        height,
        hovered_idx: None,
        open_sub_idx: None,
        tracking_leave: false,
        surface: None,
        text_engine: main_text_engine,
        font_family: menu_font,
        theme,
        dpi,
        shared: shared_ptr,
    });
    let main_ptr = Box::into_raw(main_state);

    unsafe {
        SetWindowLongPtrW(sub_hwnd, GWLP_USERDATA, sub_ptr as isize);
        SetWindowLongPtrW(main_hwnd, GWLP_USERDATA, main_ptr as isize);

        let _ = SetWindowPos(
            main_hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(Some(main_hwnd), None, false);
        let _ = UpdateWindow(main_hwnd);
        let _ = SetForegroundWindow(main_hwnd);
    }

    let mut msg = MSG::default();
    unsafe {
        while !(*shared_ptr).done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = ShowWindow(sub_hwnd, SW_HIDE);
        let _ = ShowWindow(main_hwnd, SW_HIDE);
        SetWindowLongPtrW(main_hwnd, GWLP_USERDATA, 0);
        SetWindowLongPtrW(sub_hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(main_ptr));
        drop(Box::from_raw(sub_ptr));

        let _ = PostMessageW(Some(owner_hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }

    let id = shared.chosen_id?;
    match id {
        ID_OPEN_MONITOR => Some(MenuAction::OpenMonitor),
        ID_OPEN_USAGE => Some(MenuAction::OpenUsage),
        ID_OPEN_SPEEDTEST => Some(MenuAction::OpenSpeedTest),
        ID_OPEN_APPEARANCE => Some(MenuAction::OpenAppearance),
        ID_TOGGLE_WIDGET_MODE => Some(MenuAction::ToggleWidgetMode),
        ID_TOGGLE_ALWAYS_TOP => Some(MenuAction::ToggleAlwaysOnTop),
        ID_TOGGLE_LOCK_POS => Some(MenuAction::ToggleFloatingLock),
        ID_START_WINDOWS => Some(MenuAction::ToggleStartWithWindows),
        ID_EXIT_APP => Some(MenuAction::Exit),
        ID_ADAPTER_AUTO_PHYS => Some(MenuAction::SelectAdapter(AdapterFilterMode::VpnAwarePhysical)),
        ID_ADAPTER_ALL => Some(MenuAction::SelectAdapter(AdapterFilterMode::AllActive)),
        id if id >= ID_UNIT_BASE && id < ID_UNIT_BASE + units.len() as u32 => {
            Some(MenuAction::SwitchUnit(units[(id - ID_UNIT_BASE) as usize].0))
        }
        id if id >= ID_THEME_BASE && id < ID_THEME_BASE + themes.len() as u32 => Some(
            MenuAction::SwitchTheme(themes[(id - ID_THEME_BASE) as usize].id.clone()),
        ),
        id if id >= ID_ADAPTER_PIN_BASE
            && id < ID_ADAPTER_PIN_BASE + visible_adapters.len() as u32 =>
        {
            let a = visible_adapters[(id - ID_ADAPTER_PIN_BASE) as usize];
            Some(MenuAction::SelectAdapter(AdapterFilterMode::Pinned(
                a.guid.clone(),
            )))
        }
        _ => None,
    }
}

fn layout_entries(
    text_engine: &mut CpuTextEngine,
    entries: &[EntryKind],
    scale: f32,
    font_family: &str,
) -> (Vec<LayoutRow>, i32, i32) {
    let pad_y = (6.0 * scale).round() as i32;
    let item_h = (32.0 * scale).round() as i32;
    let sep_h = (9.0 * scale).round() as i32;
    text_engine.select_font(font_family, 600, 12.5 * scale);

    let mut max_text_w = 135.0 * scale;
    for e in entries {
        let lbl = match e {
            EntryKind::Action { label, .. } | EntryKind::Submenu { label, .. } => label.as_str(),
            EntryKind::Separator => continue,
        };
        max_text_w = max_text_w.max(text_engine.measure_text_width(lbl, false));
    }

    let width = (max_text_w + 80.0 * scale).ceil() as i32;
    let mut rows = Vec::with_capacity(entries.len());
    let mut cur_y = pad_y;
    for e in entries {
        let h = match e {
            EntryKind::Separator => sep_h,
            _ => item_h,
        };
        rows.push(LayoutRow {
            kind: e.clone(),
            y: cur_y,
            h,
        });
        cur_y += h;
    }
    let height = cur_y + pad_y;
    (rows, width.max(216), height)
}

impl PopupPanelState {
    fn render_to_surface(&mut self) -> bool {
        let recreate = match &self.surface {
            Some(s) => s.cap_w != self.width || s.cap_h != self.height,
            None => true,
        };
        if recreate {
            self.surface = CpuSurface::create(self.width, self.height).ok();
        }
        if self.surface.is_none() {
            return false;
        }

        let scale = (self.dpi as f32 / 96.0).clamp(1.0, 2.5);
        let radius = 8.0 * scale;
        let pad_x = 5.0 * scale;

        // Calibrated Fluent 2 translucent Acrylic surface tint & whisper-thin border
        let bg = if self.theme.is_dark {
            RgbaColor::new(22, 26, 36, 192)
        } else {
            RgbaColor::new(250, 251, 254, 212)
        };
        let border = if self.theme.is_dark {
            RgbaColor::new(255, 255, 255, 20)
        } else {
            RgbaColor::new(0, 0, 0, 20)
        };
        let divider = if self.theme.is_dark {
            RgbaColor::new(255, 255, 255, 16)
        } else {
            RgbaColor::new(15, 23, 42, 18)
        };
        let hover_fill = if self.theme.is_dark {
            RgbaColor::new(255, 255, 255, 22)
        } else {
            RgbaColor::new(15, 23, 42, 16)
        };

        let text_col = self.theme.text_primary;
        let icon_rest_col = self.theme.text_secondary;
        let accent = self.theme.accent_primary;

        let premul_bg = {
            let a = bg.a as u32;
            let r = (bg.r as u32 * a + 127) / 255;
            let g = (bg.g as u32 * a + 127) / 255;
            let b = (bg.b as u32 * a + 127) / 255;
            (a << 24) | (r << 16) | (g << 8) | b
        };

        {
            let surf = self.surface.as_mut().unwrap();
            surf.clear_active_rect(self.width, self.height, premul_bg);
            surf.stroke_rounded_rect(
                0.5,
                0.5,
                self.width as f32 - 0.5,
                self.height as f32 - 0.5,
                radius,
                1.0,
                border,
            );
        }

        self.text_engine.begin_text_batch();

        let icon_size = 15.0 * scale;
        let icon_x = 12.0 * scale;
        let text_x = 36.0 * scale;
        let font_px = 12.5 * scale;

        for idx in 0..self.rows.len() {
            let row = self.rows[idx].clone();
            let ry = row.y as f32;
            let rh = row.h as f32;

            match &row.kind {
                EntryKind::Separator => {
                    let sep_y = (ry + rh * 0.5).round() + 0.5;
                    self.surface.as_mut().unwrap().draw_line_aa(
                        10.0 * scale,
                        sep_y,
                        self.width as f32 - 10.0 * scale,
                        sep_y,
                        1.0,
                        divider,
                    );
                }
                EntryKind::Action {
                    label,
                    checked,
                    icon,
                    ..
                } => {
                    let is_hov = self.hovered_idx == Some(idx);
                    if is_hov {
                        self.surface.as_mut().unwrap().fill_rounded_rect(
                            pad_x,
                            ry + 1.0,
                            self.width as f32 - pad_x,
                            ry + rh - 1.0,
                            6.0 * scale,
                            hover_fill,
                        );
                    }

                    let icon_col = if *checked || is_hov {
                        accent
                    } else {
                        icon_rest_col
                    };
                    let icon_y = ry + (rh - icon_size) * 0.5;
                    draw_menu_icon(
                        self.surface.as_mut().unwrap(),
                        *icon,
                        *checked,
                        icon_x,
                        icon_y,
                        icon_size,
                        icon_col,
                        accent,
                    );

                    let weight = if *checked || is_hov { 600 } else { 400 };
                    self.text_engine
                        .select_font(&self.font_family, weight, font_px);
                    self.text_engine.draw_text_line(
                        self.surface.as_mut().unwrap(),
                        text_x,
                        ry,
                        (self.width as f32 - text_x - 12.0 * scale).max(40.0),
                        rh,
                        label,
                        text_col,
                        false,
                        false,
                        false,
                    );
                }
                EntryKind::Submenu { label, icon, .. } => {
                    let is_hov = self.hovered_idx == Some(idx) || self.open_sub_idx == Some(idx);
                    if is_hov {
                        self.surface.as_mut().unwrap().fill_rounded_rect(
                            pad_x,
                            ry + 1.0,
                            self.width as f32 - pad_x,
                            ry + rh - 1.0,
                            6.0 * scale,
                            hover_fill,
                        );
                    }

                    let icon_col = if is_hov { accent } else { icon_rest_col };
                    let icon_y = ry + (rh - icon_size) * 0.5;
                    draw_menu_icon(
                        self.surface.as_mut().unwrap(),
                        *icon,
                        false,
                        icon_x,
                        icon_y,
                        icon_size,
                        icon_col,
                        accent,
                    );

                    let weight = if is_hov { 600 } else { 400 };
                    self.text_engine
                        .select_font(&self.font_family, weight, font_px);
                    self.text_engine.draw_text_line(
                        self.surface.as_mut().unwrap(),
                        text_x,
                        ry,
                        (self.width as f32 - text_x - 24.0 * scale).max(40.0),
                        rh,
                        label,
                        text_col,
                        false,
                        false,
                        false,
                    );

                    // Crisp vector submenu chevron `›`
                    let cx = self.width as f32 - 15.0 * scale;
                    let cy = ry + rh * 0.5;
                    let cs = 3.5 * scale;
                    let surf = self.surface.as_mut().unwrap();
                    surf.draw_line_aa(cx - cs * 0.5, cy - cs, cx + cs * 0.5, cy, 1.4 * scale, icon_rest_col);
                    surf.draw_line_aa(cx + cs * 0.5, cy, cx - cs * 0.5, cy + cs, 1.4 * scale, icon_rest_col);
                }
            }
        }

        if let Some(ref mut surf) = self.surface {
            self.text_engine.flush_text_batch(surf, self.width, self.height);
        }

        true
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = UpdateWindow(self.hwnd);
        }
    }

    fn open_submenu_for(&mut self, row_idx: usize) {
        if self.is_submenu || self.open_sub_idx == Some(row_idx) {
            return;
        }
        let Some(row) = self.rows.get(row_idx).cloned() else {
            return;
        };
        let EntryKind::Submenu { items, .. } = row.kind else {
            self.close_submenu();
            return;
        };

        self.open_sub_idx = Some(row_idx);
        let sub_entries: Vec<EntryKind> = items
            .into_iter()
            .map(|(id, label, checked)| EntryKind::Action {
                id,
                label,
                checked,
                icon: MenuIcon::SubCheck,
            })
            .collect();

        let scale = (self.dpi as f32 / 96.0).clamp(1.0, 2.5);
        let (sub_rows, sub_w, sub_h) =
            layout_entries(&mut self.text_engine, &sub_entries, scale, &self.font_family);

        let mut main_rc = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut main_rc) }.is_err() {
            return;
        }
        let pt = POINT {
            x: main_rc.left,
            y: main_rc.top,
        };
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let mut mon_info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if unsafe { GetMonitorInfoW(hmon, &mut mon_info) }.as_bool() {
            mon_info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032,
            }
        };

        let mut sx = if main_rc.right + sub_w + 4 <= work.right {
            main_rc.right + 4
        } else {
            (main_rc.left - sub_w - 4).max(work.left + 8)
        };
        sx = sx.clamp(work.left + 8, (work.right - sub_w - 8).max(work.left + 8));

        let mut sy = main_rc.top + row.y - 4;
        sy = sy.clamp(work.top + 8, (work.bottom - sub_h - 8).max(work.top + 8));

        unsafe {
            let sub_ptr = (*self.shared).sub_panel;
            if !sub_ptr.is_null() {
                let sub = &mut *sub_ptr;
                sub.rows = sub_rows;
                sub.width = sub_w;
                sub.height = sub_h;
                sub.hovered_idx = None;
                let _ = SetWindowPos(
                    sub.hwnd,
                    Some(HWND_TOPMOST),
                    sx,
                    sy,
                    sub_w,
                    sub_h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                sub.invalidate();
            }
        }
    }

    fn close_submenu(&mut self) {
        if self.is_submenu || self.open_sub_idx.is_none() {
            return;
        }
        self.open_sub_idx = None;
        unsafe {
            let _ = ShowWindow((*self.shared).sub_hwnd, SW_HIDE);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_menu_icon(
    surf: &mut CpuSurface,
    icon: MenuIcon,
    checked: bool,
    x: f32,
    y: f32,
    s: f32,
    color: RgbaColor,
    accent: RgbaColor,
) {
    let px = |nx: f32| x + nx * s;
    let py = |ny: f32| y + ny * s;
    let sw = (1.45 * (s / 15.0)).max(1.2);

    match icon {
        MenuIcon::SubCheck => {
            if checked {
                surf.draw_line_aa(px(0.20), py(0.54), px(0.42), py(0.76), sw + 0.35, accent);
                surf.draw_line_aa(px(0.42), py(0.76), px(0.82), py(0.28), sw + 0.35, accent);
            }
        }
        MenuIcon::Monitor => {
            surf.stroke_rounded_rect(
                px(0.08),
                py(0.16),
                px(0.92),
                py(0.84),
                s * 0.16,
                sw * 0.85,
                color,
            );
            surf.draw_line_aa(px(0.18), py(0.52), px(0.35), py(0.52), sw, color);
            surf.draw_line_aa(px(0.35), py(0.52), px(0.46), py(0.30), sw, color);
            surf.draw_line_aa(px(0.46), py(0.30), px(0.58), py(0.72), sw, color);
            surf.draw_line_aa(px(0.58), py(0.72), px(0.68), py(0.52), sw, color);
            surf.draw_line_aa(px(0.68), py(0.52), px(0.82), py(0.52), sw, color);
        }
        MenuIcon::Usage => {
            for (bx, top_y) in [(0.18, 0.52), (0.45, 0.24), (0.72, 0.38)] {
                surf.fill_rounded_rect(
                    px(bx),
                    py(top_y),
                    px(bx + 0.14),
                    py(0.86),
                    s * 0.06,
                    color,
                );
            }
        }
        MenuIcon::SpeedTest => {
            surf.stroke_circle(px(0.50), py(0.54), s * 0.38, sw * 0.9, color);
            surf.draw_line_aa(px(0.50), py(0.56), px(0.73), py(0.34), sw, color);
            surf.fill_circle(px(0.50), py(0.56), s * 0.08, color);
        }
        MenuIcon::Appearance => {
            surf.stroke_rounded_rect(
                px(0.10),
                py(0.20),
                px(0.90),
                py(0.80),
                s * 0.16,
                sw * 0.9,
                color,
            );
            surf.draw_line_aa(px(0.24), py(0.44), px(0.76), py(0.44), sw, color);
            surf.draw_line_aa(px(0.24), py(0.62), px(0.58), py(0.62), sw, color);
        }
        MenuIcon::FloatDock => {
            surf.stroke_rounded_rect(
                px(0.12),
                py(0.26),
                px(0.68),
                py(0.84),
                s * 0.12,
                sw * 0.85,
                color,
            );
            surf.stroke_rounded_rect(
                px(0.36),
                py(0.14),
                px(0.88),
                py(0.64),
                s * 0.12,
                sw * 0.9,
                color,
            );
        }
        MenuIcon::Lock => {
            if checked {
                surf.fill_rounded_rect(px(0.20), py(0.44), px(0.80), py(0.88), s * 0.12, accent);
                surf.draw_line_aa(px(0.32), py(0.44), px(0.32), py(0.24), sw, accent);
                surf.draw_line_aa(px(0.32), py(0.24), px(0.68), py(0.24), sw, accent);
                surf.draw_line_aa(px(0.68), py(0.24), px(0.68), py(0.44), sw, accent);
            } else {
                surf.stroke_rounded_rect(
                    px(0.20),
                    py(0.44),
                    px(0.80),
                    py(0.88),
                    s * 0.12,
                    sw,
                    color,
                );
                surf.draw_line_aa(px(0.32), py(0.44), px(0.32), py(0.24), sw, color);
                surf.draw_line_aa(px(0.32), py(0.24), px(0.68), py(0.24), sw, color);
                surf.draw_line_aa(px(0.68), py(0.24), px(0.68), py(0.44), sw, color);
            }
        }
        MenuIcon::Units => {
            surf.draw_line_aa(px(0.32), py(0.20), px(0.32), py(0.78), sw, color);
            surf.draw_line_aa(px(0.18), py(0.36), px(0.32), py(0.20), sw, color);
            surf.draw_line_aa(px(0.46), py(0.36), px(0.32), py(0.20), sw, color);
            surf.draw_line_aa(px(0.68), py(0.22), px(0.68), py(0.80), sw, color);
            surf.draw_line_aa(px(0.54), py(0.64), px(0.68), py(0.80), sw, color);
            surf.draw_line_aa(px(0.82), py(0.64), px(0.68), py(0.80), sw, color);
        }
        MenuIcon::Themes => {
            surf.stroke_circle(px(0.50), py(0.50), s * 0.38, sw * 0.9, color);
            surf.fill_circle(px(0.50), py(0.50), s * 0.14, color);
        }
        MenuIcon::Adapter => {
            surf.stroke_rounded_rect(
                px(0.34),
                py(0.14),
                px(0.66),
                py(0.42),
                s * 0.08,
                sw * 0.9,
                color,
            );
            surf.draw_line_aa(px(0.50), py(0.42), px(0.50), py(0.60), sw, color);
            surf.draw_line_aa(px(0.18), py(0.60), px(0.82), py(0.60), sw, color);
            surf.draw_line_aa(px(0.24), py(0.60), px(0.24), py(0.84), sw, color);
            surf.draw_line_aa(px(0.76), py(0.60), px(0.76), py(0.84), sw, color);
        }
        MenuIcon::Startup => {
            if checked {
                surf.draw_line_aa(px(0.20), py(0.54), px(0.42), py(0.76), sw + 0.35, accent);
                surf.draw_line_aa(px(0.42), py(0.76), px(0.82), py(0.28), sw + 0.35, accent);
            } else {
                surf.draw_line_aa(px(0.56), py(0.14), px(0.28), py(0.54), sw, color);
                surf.draw_line_aa(px(0.28), py(0.54), px(0.54), py(0.54), sw, color);
                surf.draw_line_aa(px(0.54), py(0.54), px(0.42), py(0.86), sw, color);
                surf.draw_line_aa(px(0.42), py(0.86), px(0.74), py(0.44), sw, color);
            }
        }
        MenuIcon::Exit => {
            surf.draw_line_aa(px(0.22), py(0.22), px(0.78), py(0.78), sw, color);
            surf.draw_line_aa(px(0.78), py(0.22), px(0.22), py(0.78), sw, color);
        }
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PopupPanelState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if st.render_to_surface() {
                if let Some(ref surf) = st.surface {
                    let _ = BitBlt(
                        hdc,
                        0,
                        0,
                        st.width,
                        st.height,
                        Some(surf.hdc),
                        0,
                        0,
                        SRCCOPY,
                    );
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !st.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tme).is_ok() {
                    st.tracking_leave = true;
                }
            }
            let y_local = (lparam.0 >> 16) as i16 as i32;
            let hit = st.rows.iter().position(|r| {
                !matches!(r.kind, EntryKind::Separator) && y_local >= r.y && y_local < r.y + r.h
            });

            if hit != st.hovered_idx {
                st.hovered_idx = hit;
                if !st.is_submenu {
                    if let Some(idx) = hit {
                        if matches!(st.rows[idx].kind, EntryKind::Submenu { .. }) {
                            st.open_submenu_for(idx);
                        } else {
                            st.close_submenu();
                        }
                    }
                }
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            st.tracking_leave = false;
            if st.hovered_idx.is_some() {
                st.hovered_idx = None;
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => LRESULT(0),
        WM_LBUTTONUP => {
            let y_local = (lparam.0 >> 16) as i16 as i32;
            let hit = st.rows.iter().position(|r| {
                !matches!(r.kind, EntryKind::Separator) && y_local >= r.y && y_local < r.y + r.h
            });
            if let Some(idx) = hit {
                match &st.rows[idx].kind {
                    EntryKind::Action { id, .. } => {
                        (*st.shared).chosen_id = Some(*id);
                        (*st.shared).done = true;
                    }
                    EntryKind::Submenu { .. } => {
                        st.open_submenu_for(idx);
                        st.invalidate();
                    }
                    EntryKind::Separator => {}
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                (*st.shared).done = true;
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active_flag = (wparam.0 & 0xFFFF) as u32;
            if active_flag == WA_INACTIVE && !st.is_submenu {
                let mut cur = POINT::default();
                let _ = GetCursorPos(&mut cur);
                let mut sub_rc = RECT::default();
                let over_sub = GetWindowRect((*st.shared).sub_hwnd, &mut sub_rc).is_ok()
                    && PtInRect(&sub_rc, cur).as_bool();
                let other_hwnd = HWND(lparam.0 as *mut _);
                if !over_sub && other_hwnd != (*st.shared).sub_hwnd {
                    (*st.shared).done = true;
                } else {
                    let _ = SetForegroundWindow(st.hwnd);
                }
            }
            let _ = st.parent_hwnd;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_directwrite_and_ultra_ram_render_premultiplied_text() {
        let entries = vec![
            EntryKind::Action {
                id: ID_OPEN_MONITOR,
                label: "Open Monitor".to_string(),
                checked: false,
                icon: MenuIcon::Monitor,
            },
            EntryKind::Action {
                id: ID_OPEN_USAGE,
                label: "Data Usage".to_string(),
                checked: false,
                icon: MenuIcon::Usage,
            },
            EntryKind::Action {
                id: ID_TOGGLE_WIDGET_MODE,
                label: "Switch to Floating Widget".to_string(),
                checked: false,
                icon: MenuIcon::FloatDock,
            },
            EntryKind::Submenu {
                label: "Units".to_string(),
                icon: MenuIcon::Units,
                items: vec![(ID_UNIT_BASE, "Auto (Bits)".to_string(), true)],
            },
            EntryKind::Separator,
            EntryKind::Action {
                id: ID_START_WINDOWS,
                label: "Start with Windows".to_string(),
                checked: true,
                icon: MenuIcon::Startup,
            },
            EntryKind::Action {
                id: ID_EXIT_APP,
                label: "Exit".to_string(),
                checked: false,
                icon: MenuIcon::Exit,
            },
        ];

        for ultra_mode in [false, true] {
            let mut text_engine = CpuTextEngine::new().expect("CpuTextEngine");
            text_engine.set_ultra_ram_mode(ultra_mode);
            let dpi = 120u32;
            let scale = (dpi as f32 / 96.0).clamp(1.0, 2.5);
            let font_family = "Segoe UI Variable".to_string();
            let (rows, width, height) =
                layout_entries(&mut text_engine, &entries, scale, &font_family);
            assert!(width >= 216 && height > 180);

            let cfg = AppConfig::default();
            let mut panel = PopupPanelState {
                hwnd: HWND::default(),
                is_submenu: false,
                parent_hwnd: HWND::default(),
                rows,
                width,
                height,
                hovered_idx: Some(0),
                open_sub_idx: None,
                tracking_leave: false,
                surface: None,
                text_engine,
                font_family,
                theme: cfg.resolve_theme(),
                dpi,
                shared: std::ptr::null_mut(),
            };
            assert!(panel.render_to_surface());

            let surf = panel.surface.as_mut().expect("rendered surface");
            let cw = surf.cap_w as usize;
            let active_w = width as usize;
            let active_h = height as usize;
            let buf = surf.pixels_mut();
            let mut bright = 0usize;
            for y in 0..active_h {
                for x in 0..active_w {
                    let px = buf[y * cw + x];
                    let a = (px >> 24) & 0xFF;
                    let r = (px >> 16) & 0xFF;
                    let g = (px >> 8) & 0xFF;
                    let b = px & 0xFF;
                    assert!(
                        r <= a && g <= a && b <= a,
                        "Menu premultiplied invariant violated at ({x},{y}) ultra={ultra_mode}: a={a} r={r} g={g} b={b}"
                    );
                    if r > 170 && g > 170 && b > 170 {
                        bright += 1;
                    }
                }
            }
            assert!(
                bright > 400,
                "Menu text must render legible bright pixels (ultra={ultra_mode}, bright={bright})"
            );
        }
    }

    #[test]
    fn menu_renders_non_latin_and_ce_locales_without_empty_glyphs() {
        use crate::fonts::resolve_ui_font_for_language;
        use crate::i18n::{strings_for, Language};

        let target_langs = [
            Language::ZhCn,
            Language::ZhTw,
            Language::JaJp,
            Language::KoKr,
            Language::TaIn,
            Language::HiIn,
            Language::HuHu,
            Language::SlSi,
            Language::RuRu,
        ];
        let cfg = AppConfig::default();
        let dpi = 120u32;
        let scale = (dpi as f32 / 96.0).clamp(1.0, 2.5);

        for lang in target_langs {
            let s = strings_for(lang);
            let font_family = resolve_ui_font_for_language("Segoe UI Variable", lang);
            let entries = vec![
                EntryKind::Action {
                    id: ID_OPEN_MONITOR,
                    label: s.menu_open_monitor.to_string(),
                    checked: false,
                    icon: MenuIcon::Monitor,
                },
                EntryKind::Action {
                    id: ID_OPEN_USAGE,
                    label: s.menu_data_usage.to_string(),
                    checked: false,
                    icon: MenuIcon::Usage,
                },
                EntryKind::Action {
                    id: ID_OPEN_SPEEDTEST,
                    label: s.menu_speed_test.to_string(),
                    checked: false,
                    icon: MenuIcon::SpeedTest,
                },
                EntryKind::Action {
                    id: ID_OPEN_APPEARANCE,
                    label: s.menu_appearance.to_string(),
                    checked: false,
                    icon: MenuIcon::Appearance,
                },
                EntryKind::Submenu {
                    label: s.menu_units.to_string(),
                    icon: MenuIcon::Units,
                    items: vec![(ID_UNIT_BASE, s.unit_auto_bits.to_string(), true)],
                },
                EntryKind::Action {
                    id: ID_EXIT_APP,
                    label: s.menu_exit.to_string(),
                    checked: false,
                    icon: MenuIcon::Exit,
                },
            ];

            for ultra_mode in [false, true] {
                let mut text_engine = CpuTextEngine::new().expect("CpuTextEngine");
                text_engine.set_ultra_ram_mode(ultra_mode);
                text_engine.set_locale(lang.dwrite_locale());
                let (rows, width, height) =
                    layout_entries(&mut text_engine, &entries, scale, &font_family);
                assert!(width >= 200 && height > 160);

                let mut panel = PopupPanelState {
                    hwnd: HWND::default(),
                    is_submenu: false,
                    parent_hwnd: HWND::default(),
                    rows,
                    width,
                    height,
                    hovered_idx: Some(1),
                    open_sub_idx: None,
                    tracking_leave: false,
                    surface: None,
                    text_engine,
                    font_family: font_family.clone(),
                    theme: cfg.resolve_theme(),
                    dpi,
                    shared: std::ptr::null_mut(),
                };
                assert!(panel.render_to_surface());

                let surf = panel.surface.as_mut().expect("rendered surface");
                let cw = surf.cap_w as usize;
                let active_w = width as usize;
                let active_h = height as usize;
                let buf = surf.pixels_mut();
                let mut bright = 0usize;
                for y in 0..active_h {
                    for x in 0..active_w {
                        let px = buf[y * cw + x];
                        let a = (px >> 24) & 0xFF;
                        let r = (px >> 16) & 0xFF;
                        let g = (px >> 8) & 0xFF;
                        let b = px & 0xFF;
                        assert!(
                            r <= a && g <= a && b <= a,
                            "Premultiplied invariant failed for {} (ultra={ultra_mode})",
                            lang.id()
                        );
                        if r > 170 && g > 170 && b > 170 {
                            bright += 1;
                        }
                    }
                }
                assert!(
                    bright > 250,
                    "Locale `{}` font `{font_family}` must render bright glyph pixels (ultra={ultra_mode}, bright={bright})",
                    lang.id()
                );
            }
        }
    }
}
