pub mod chart_render;
pub mod egui_graph;
pub mod vibrancy;

use crate::config::{
    AdapterFilterMode, AppConfig, ArrowPack, BackdropMode, DateFormat, FloatingStyle,
    FontWeightOption, LayoutMode, RgbaColor, TaskbarColorPalette, ThemePreset, TimeFormat,
    UnitMode, WidgetMode,
};
use crate::db::network_db::{
    bucket_time_range, drill_down_period, period_time_range, step_next_anchor, step_prev_anchor,
    PeriodNavState,
};
use crate::db::{
    AppTimeframe, AppUsageRow, AppsUsageDb, LiveHistoryDb, NetworkUsageDb, SpeedTestRecord,
    UsageViewResult, WindowsUsageDb, WindowsWindow,
};
use crate::elevated::{
    launch_bar_widget_smart, query_elevated_task_info, resolve_elevated_service_state,
    run_restart_elevated_bar, stop_bar_widget_reliably, trigger_remove_elevated_task_uac,
    trigger_setup_elevated_task_uac, ElevatedServiceState, ElevatedSetupResult, ElevatedTaskInfo,
};
use crate::export::export_usage_report_csv;
use crate::fonts::{
    enumerate_installed_fonts, native_font_for_language_label, resolve_ui_font_for_language,
};
use crate::format::{
    format_bytes, format_bytes_split, format_date, format_hour_range, format_speed,
    format_speed_with_options, format_timestamp, SpeedFormatOptions,
};
use crate::i18n::{extra_strings_for, strings_for, Language};
use crate::icons::{builtin_arrow_svg, IconBitmapCache};
use crate::ipc::{
    send_ipc_message, send_show_tab_to_dashboard, IpcMessage, PipeServer, BAR_PIPE_NAME,
    DASHBOARD_PIPE_NAME,
};
use crate::network::etw_tracker::BarRuntimeStatus;
use crate::network::speed::{
    enumerate_adapters, get_local_ipv4_map, measure_ping_ms, AdapterInfo, SpeedMonitor, SpeedSample,
};
use crate::network::speedtest::{run_speed_test, SpeedTestPhase, SpeedTestProgress};
use crate::network::winrt_usage::{get_active_wifi_snapshot, sync_windows_30day_to_db};
use crate::single_instance::{
    is_bar_running, is_process_elevated, is_start_with_windows_enabled, set_start_with_windows,
    SingleInstanceGuard, DASHBOARD_MUTEX_NAME,
};
use crate::updater::{self, ReleaseInfo, UpdateCheckResult};
use chart_render::{
    render_alpha_checkerboard, render_arrow_icon_image, render_mini_sparkline,
    render_mini_vertical_bars, render_speed_gauge, render_speedtest_waveform,
    render_usage_bar_area_chart, PlotRect,
};
use chrono::{Local, NaiveDate, TimeZone, Timelike};
use egui_graph::{EguiLiveGraphRenderer, LiveGraphRange};
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode,
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use vibrancy::{
    apply_window_style, center_window_on_work_area, drag_window, focus_window, minimize_window,
    toggle_maximize_window,
};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

slint::include_modules!();

const FAVORITE_PACKS: &[ArrowPack] = &[
    ArrowPack::ClassicThin,
    ArrowPack::BoldArrows,
    ArrowPack::SleekTriangles,
    ArrowPack::HollowTriangles,
    ArrowPack::LightningBolt,
    ArrowPack::SignalBars,
    ArrowPack::SparkPulse,
    ArrowPack::TextUpDn,
];

fn normalize_tab(tab: &str) -> &'static str {
    match tab.trim().to_ascii_lowercase().as_str() {
        "usage" | "wifi" => "usage",
        "speedtest" | "speed" => "speedtest",
        "taskbar" | "icons" | "appearance" | "settings" => "taskbar",
        "themes" | "glass" => "themes",
        "system" | "alerts" => "system",
        "about" => "about",
        _ => "overview",
    }
}

fn to_slint_color(c: RgbaColor) -> Color {
    Color::from_argb_u8(c.a, c.r, c.g, c.b)
}

fn shell_open(target: &str) {
    let wide = HSTRING::from(target);
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

struct IpcDispatcher {
    tx: Option<mpsc::Sender<IpcCmd>>,
    handle: Option<JoinHandle<()>>,
}

enum IpcCmd {
    Publish(Box<AppConfig>),
    Stop,
}

impl IpcDispatcher {
    fn start() -> Self {
        let (tx, rx) = mpsc::channel::<IpcCmd>();
        let handle = thread::Builder::new()
            .name("dashboard-config-ipc".to_string())
            .spawn(move || {
                let mut pending_ipc: Option<Box<AppConfig>> = None;
                let mut dirty_disk: Option<Box<AppConfig>> = None;
                let mut last_ipc = Instant::now() - Duration::from_secs(1);
                let mut last_disk = Instant::now() - Duration::from_secs(1);
                loop {
                    let timeout = if pending_ipc.is_some() {
                        Duration::from_millis(20)
                    } else if dirty_disk.is_some() {
                        Duration::from_millis(120)
                    } else {
                        Duration::from_secs(60)
                    };
                    match rx.recv_timeout(timeout) {
                        Ok(IpcCmd::Publish(cfg)) => {
                            pending_ipc = Some(cfg.clone());
                            dirty_disk = Some(cfg);
                            if last_ipc.elapsed() >= Duration::from_millis(33) {
                                if let Some(c) = pending_ipc.take() {
                                    let _ = send_ipc_message(
                                        BAR_PIPE_NAME,
                                        &IpcMessage::ConfigUpdated(c),
                                    );
                                    last_ipc = Instant::now();
                                }
                            }
                            if last_disk.elapsed() >= Duration::from_millis(250) {
                                if let Some(c) = dirty_disk.take() {
                                    let _ = c.save_atomic();
                                    last_disk = Instant::now();
                                }
                            }
                        }
                        Ok(IpcCmd::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            if let Some(c) = dirty_disk.take().or_else(|| pending_ipc.take()) {
                                let _ = c.save_atomic();
                                let _ =
                                    send_ipc_message(BAR_PIPE_NAME, &IpcMessage::ConfigUpdated(c));
                            }
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(c) = pending_ipc.take() {
                                let _ =
                                    send_ipc_message(BAR_PIPE_NAME, &IpcMessage::ConfigUpdated(c));
                                last_ipc = Instant::now();
                            }
                            if last_disk.elapsed() >= Duration::from_millis(250) {
                                if let Some(c) = dirty_disk.take() {
                                    let _ = c.save_atomic();
                                    last_disk = Instant::now();
                                }
                            }
                        }
                    }
                }
            })
            .ok();
        Self {
            tx: Some(tx),
            handle,
        }
    }

    fn publish(&self, cfg: &AppConfig) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(IpcCmd::Publish(Box::new(cfg.clone())));
        }
    }

    fn stop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(IpcCmd::Stop);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for IpcDispatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

struct LiveGraphShared {
    rx_hist: VecDeque<f64>,
    tx_hist: VecDeque<f64>,
    hover_norm: Option<(f32, f32)>,
    range: LiveGraphRange,
    unit_mode: UnitMode,
    theme: ThemePreset,
    language: Language,
    dirty: bool,
    stop: bool,
}

struct GraphWorkerHandle {
    shared: Arc<(Mutex<LiveGraphShared>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl GraphWorkerHandle {
    fn new(shared: Arc<(Mutex<LiveGraphShared>, Condvar)>) -> Self {
        Self {
            shared,
            worker: None,
        }
    }

    fn ensure_started(&mut self, win: &DashboardWindow, global_stop: &Arc<AtomicBool>) {
        if self.worker.is_some() || global_stop.load(Ordering::Acquire) {
            return;
        }
        {
            let (lock, cvar) = &*self.shared;
            if let Ok(mut g) = lock.lock() {
                g.stop = false;
                g.dirty = true;
                cvar.notify_one();
            }
        }
        let weak_for_graph = win.as_weak();
        let graph_shared_worker = Arc::clone(&self.shared);
        let stop_for_graph = Arc::clone(global_stop);
        self.worker = thread::Builder::new()
            .name("egui-graph-worker".to_string())
            .spawn(move || {
                let mut renderer = EguiLiveGraphRenderer::new();
                let (lock, cvar) = &*graph_shared_worker;
                'outer: while !stop_for_graph.load(Ordering::Acquire) {
                    let snapshot = {
                        let mut guard = match lock.lock() {
                            Ok(g) => g,
                            Err(_) => break,
                        };
                        while !guard.dirty && !guard.stop && !stop_for_graph.load(Ordering::Acquire)
                        {
                            guard = match cvar.wait(guard) {
                                Ok(g) => g,
                                Err(_) => break 'outer,
                            };
                        }
                        if guard.stop || stop_for_graph.load(Ordering::Acquire) {
                            break;
                        }
                        guard.dirty = false;
                        (
                            guard.rx_hist.clone(),
                            guard.tx_hist.clone(),
                            guard.hover_norm,
                            guard.range,
                            guard.unit_mode,
                            guard.theme.clone(),
                            guard.language,
                        )
                    };

                    let (rx_h, tx_h, hover, range, unit_m, theme, graph_lang) = snapshot;
                    let buf = renderer.render_live_plot_buffer(
                        720, 290, &rx_h, &tx_h, hover, range, unit_m, &theme, graph_lang,
                    );
                    let weak = weak_for_graph.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            if w.global::<AppState>().get_active_tab().as_str() == "overview" {
                                w.global::<AppState>()
                                    .set_spline_chart(Image::from_rgba8(buf));
                            }
                        }
                    });
                    thread::sleep(Duration::from_millis(24));
                }
            })
            .ok();
    }

    fn stop_and_join(&mut self, win: Option<&DashboardWindow>) {
        if let Some(w) = win {
            w.global::<AppState>().set_spline_chart(Image::default());
        }
        if self.worker.is_none() {
            return;
        }
        {
            let (lock, cvar) = &*self.shared;
            if let Ok(mut g) = lock.lock() {
                g.stop = true;
                cvar.notify_all();
            }
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

struct TelemetryConfig {
    adapter_filter: AdapterFilterMode,
    refresh_interval_ms: u64,
    unit_mode: UnitMode,
    decimals: u8,
    idle_lt_01: bool,
    hide_kbps: bool,
    show_raw_bytes: bool,
    hide_kbytes: bool,
}

struct DashState {
    config: AppConfig,
    available_fonts: Vec<String>,
    adapters: Vec<AdapterInfo>,
    latest_sample: SpeedSample,
    peak_rx: f64,
    peak_tx: f64,
    editing_light_palette: bool,
    last_applied_style: Option<(BackdropMode, bool)>,
    last_sys_light: bool,
    elevated_task_info: ElevatedTaskInfo,
    net_db: Option<NetworkUsageDb>,
    apps_db: Option<AppsUsageDb>,
    win_db: Option<WindowsUsageDb>,
    usage_period_nav: Option<PeriodNavState>,
    prev_tab: String,
    usage_tracker_mode: String,
    usage_win_window: WindowsWindow,
    usage_app_tf: AppTimeframe,
    usage_app_anchor: NaiveDate,
    usage_selected_ssid: Option<String>,
    usage_view: UsageViewResult,
    usage_selected_bucket_idx: i32,
    usage_selected_bucket_label: String,
    usage_selected_bucket_profiles: Option<Vec<crate::network::winrt_usage::WifiUsageSummary>>,
    usage_app_rows: Vec<AppUsageRow>,
    usage_app_notice: String,
    usage_sync_in_flight: bool,
    show_idle_live_apps: bool,
    icon_cache: IconBitmapCache,
    toast_timer: Timer,
    backdrop_timer: Timer,
    usage_auto_timer: Timer,
    live_apps_timer: Timer,
    latest_release: Option<ReleaseInfo>,
    st_cancel: Option<Arc<AtomicBool>>,
    st_run_id: Arc<AtomicU64>,
    st_running: bool,
    st_live_mbps: f64,
    st_progress: f32,
    st_is_upload: bool,
    st_phase_accent: RgbaColor,
    st_waveform: Vec<f64>,
    ipc: IpcDispatcher,
    stop_flag: Arc<AtomicBool>,
    shared_telemetry: Arc<Mutex<TelemetryConfig>>,
    shared_graph: Arc<(Mutex<LiveGraphShared>, Condvar)>,
    graph_worker: GraphWorkerHandle,
}

thread_local! {
    static UI_DASH_STATE: RefCell<Option<Rc<RefCell<DashState>>>> = const { RefCell::new(None) };
}

fn with_ui_state<F: FnOnce(&Rc<RefCell<DashState>>)>(f: F) {
    UI_DASH_STATE.with(|slot| {
        let state_opt = slot.borrow().clone();
        if let Some(rc) = state_opt {
            f(&rc);
        }
    });
}

fn trim_dashboard_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn format_tested_at(ts: i64, date_fmt: DateFormat, time_fmt: TimeFormat) -> String {
    if ts <= 0 {
        return "—".to_string();
    }
    format_timestamp(ts, date_fmt, time_fmt)
}

fn reset_speedtest_live_panel(win: &DashboardWindow, st: &mut DashState) {
    let theme = st.config.resolve_theme();
    let s = strings_for(Language::from_id(&st.config.language));
    st.st_live_mbps = 0.0;
    st.st_progress = 0.0;
    st.st_is_upload = false;
    st.st_phase_accent = RgbaColor::new(0, 0, 0, 0);
    st.st_waveform.clear();

    let app = win.global::<AppState>();
    app.set_st_running(false);
    app.set_st_phase(SharedString::from("idle"));
    app.set_st_phase_label(SharedString::from(s.phase_idle));
    app.set_st_live_mbps(SharedString::from("0.0"));
    app.set_st_progress(0.0);
    app.set_st_ping(SharedString::from("— ms"));
    app.set_st_jitter(SharedString::from("— ms"));
    app.set_st_download(SharedString::from("— Mbps"));
    app.set_st_upload(SharedString::from("— Mbps"));
    app.set_st_has_waveform(false);
    app.set_st_waveform_img(Image::default());
    app.set_st_gauge_img(render_speed_gauge(
        230,
        230,
        0.0,
        0.0,
        theme.accent_primary,
        &theme,
    ));
}

fn sync_speedtest_visuals_on_enter(win: &DashboardWindow, st: &mut DashState) {
    let theme = st.config.resolve_theme();
    let app = win.global::<AppState>();
    if st.st_running {
        let accent = if st.st_phase_accent.a > 0 {
            st.st_phase_accent
        } else {
            theme.accent_primary
        };
        app.set_st_gauge_img(render_speed_gauge(
            230,
            230,
            st.st_live_mbps,
            st.st_progress,
            accent,
            &theme,
        ));
        if st.st_waveform.len() >= 2 {
            app.set_st_waveform_img(render_speedtest_waveform(
                440,
                44,
                &st.st_waveform,
                st.st_is_upload,
                &theme,
            ));
            app.set_st_has_waveform(true);
        }
    } else if app.get_st_phase().as_str() != "idle" {
        reset_speedtest_live_panel(win, st);
    } else {
        app.set_st_gauge_img(render_speed_gauge(
            230,
            230,
            0.0,
            0.0,
            theme.accent_primary,
            &theme,
        ));
    }
    load_speedtest_history_ui(win, st);
}

fn on_before_tab_change(win: &DashboardWindow, next_tab: &str, st: &mut DashState) {
    let prev = std::mem::replace(&mut st.prev_tab, next_tab.to_string());
    if prev == next_tab {
        return;
    }
    let app = win.global::<AppState>();
    match prev.as_str() {
        "overview" => {
            app.set_dl_sparkline_img(Image::default());
            app.set_ul_sparkline_img(Image::default());
            app.set_today_bars_img(Image::default());
        }
        "usage" => {
            app.set_usage_chart(Image::default());
        }
        "speedtest" => {
            if !st.st_running && app.get_st_phase().as_str() != "idle" {
                reset_speedtest_live_panel(win, st);
            }
            app.set_st_gauge_img(Image::default());
            app.set_st_waveform_img(Image::default());
        }
        _ => {}
    }
    trim_dashboard_working_set();
}

fn show_toast(win: &DashboardWindow, st: &DashState, msg: &str) {
    let app = win.global::<AppState>();
    app.set_toast_message(SharedString::from(msg));
    app.set_toast_visible(true);
    let weak = win.as_weak();
    st.toast_timer
        .start(TimerMode::SingleShot, Duration::from_millis(2500), move || {
            if let Some(w) = weak.upgrade() {
                w.global::<AppState>().set_toast_visible(false);
            }
        });
}

fn apply_l10n(win: &DashboardWindow, lang: Language) {
    let s = strings_for(lang);
    let l10n = win.global::<L10n>();
    l10n.set_tab_overview(SharedString::from(s.tab_overview));
    l10n.set_tab_usage(SharedString::from(s.tab_usage));
    l10n.set_tab_speedtest(SharedString::from(s.tab_speedtest));
    l10n.set_tab_taskbar(SharedString::from(s.tab_taskbar));
    l10n.set_tab_themes(SharedString::from(s.tab_themes));
    l10n.set_tab_settings(SharedString::from(s.tab_settings));
    l10n.set_tab_about(SharedString::from(s.tab_about));

    l10n.set_download(SharedString::from(s.download));
    l10n.set_upload(SharedString::from(s.upload));
    l10n.set_live_speed(SharedString::from(s.live_speed));
    l10n.set_wifi(SharedString::from(s.wifi));
    l10n.set_link(SharedString::from(s.link));
    l10n.set_local_ip(SharedString::from(s.local_ip));
    l10n.set_ping(SharedString::from(s.ping));

    l10n.set_windows_tracker_30d(SharedString::from(s.windows_tracker_30d));
    l10n.set_app_tracker(SharedString::from(s.app_tracker));
    l10n.set_today(SharedString::from(s.today));
    l10n.set_seven_days(SharedString::from(s.seven_days));
    l10n.set_thirty_days(SharedString::from(s.thirty_days));
    l10n.set_day(SharedString::from(s.day));
    l10n.set_week(SharedString::from(s.week));
    l10n.set_month(SharedString::from(s.month));
    l10n.set_year(SharedString::from(s.year));
    l10n.set_all_networks(SharedString::from(s.all_networks));
    l10n.set_wifi_networks(SharedString::from(s.wifi_networks));
    l10n.set_export_csv(SharedString::from(s.export_csv));
    l10n.set_total(SharedString::from(s.total));
    l10n.set_tracker_paused(SharedString::from(s.tracker_paused));
    l10n.set_enable_tracker(SharedString::from(s.enable_tracker));
    l10n.set_loading_usage(SharedString::from(s.loading_usage));

    l10n.set_speed_test(SharedString::from(s.speed_test));
    l10n.set_start_test(SharedString::from(s.start_test));
    l10n.set_stop_test(SharedString::from(s.stop_test));
    l10n.set_jitter(SharedString::from(s.jitter));
    l10n.set_server(SharedString::from(s.server));
    l10n.set_recent_tests(SharedString::from(s.recent_tests));

    l10n.set_taskbar_preview(SharedString::from(s.taskbar_preview));
    l10n.set_dark_taskbar(SharedString::from(s.dark_taskbar));
    l10n.set_light_taskbar(SharedString::from(s.light_taskbar));
    l10n.set_arrow_icons(SharedString::from(s.arrow_icons));
    l10n.set_more_icons(SharedString::from(s.more_icons));
    l10n.set_less_icons(SharedString::from(s.less_icons));
    l10n.set_colors_style(SharedString::from(s.colors_style));
    l10n.set_units_layout_position(SharedString::from(s.units_layout_position));
    l10n.set_unit(SharedString::from(s.unit));
    l10n.set_decimals(SharedString::from(s.decimals));
    l10n.set_idle_threshold(SharedString::from(s.idle_threshold));
    l10n.set_layout(SharedString::from(s.layout));
    l10n.set_weight(SharedString::from(s.weight));
    l10n.set_font(SharedString::from(s.font));
    l10n.set_font_scale(SharedString::from(s.font_scale));
    l10n.set_dpi_override(SharedString::from(s.dpi_override));
    l10n.set_reset(SharedString::from(s.reset));
    l10n.set_reset_defaults(SharedString::from(s.reset_defaults));

    l10n.set_backdrop(SharedString::from(s.backdrop));
    l10n.set_surface_opacity(SharedString::from(s.surface_opacity));
    l10n.set_custom_theme(SharedString::from(s.custom_theme));
    l10n.set_save(SharedString::from(s.save));
    l10n.set_export_lbl(SharedString::from(s.export));
    l10n.set_import_lbl(SharedString::from(s.import));
    l10n.set_light_themes(SharedString::from(s.light_themes));
    l10n.set_dark_themes(SharedString::from(s.dark_themes));
    l10n.set_custom_themes(SharedString::from(s.custom_themes));
    l10n.set_active(SharedString::from(s.active));

    l10n.set_app_font(SharedString::from(s.app_font));
    l10n.set_language(SharedString::from(s.language));
    l10n.set_start_with_windows(SharedString::from(s.start_with_windows));
    l10n.set_hide_fullscreen(SharedString::from(s.hide_fullscreen));
    l10n.set_refresh_rate(SharedString::from(s.refresh_rate));
    l10n.set_enable_app_tracker(SharedString::from(s.enable_app_tracker));
    l10n.set_network_adapter(SharedString::from(s.network_adapter));
    l10n.set_show_virtual_adapters(SharedString::from(s.show_virtual_adapters));
    l10n.set_export_usage_report(SharedString::from(s.export_usage_report));
    l10n.set_updates(SharedString::from(s.updates));
    l10n.set_check_updates(SharedString::from(s.check_updates));
    l10n.set_update_now(SharedString::from(s.update_now));
    l10n.set_auto_check_updates(SharedString::from(s.auto_check_updates));

    l10n.set_creator(SharedString::from(s.creator));
    l10n.set_license(SharedString::from(s.license));
    l10n.set_data_folder(SharedString::from(s.data_folder));
    l10n.set_open_data_folder(SharedString::from(s.open_data_folder));
    l10n.set_github_profile(SharedString::from(s.github_profile));
    l10n.set_about_summary(SharedString::from(s.about_summary));
    l10n.set_launch_widget(SharedString::from(s.launch_widget));
    l10n.set_close_widget(SharedString::from(s.close_widget));
    l10n.set_clear_history(SharedString::from(s.clear_history));
    l10n.set_app_usage(SharedString::from(s.app_usage));
    l10n.set_per_app_tracking(SharedString::from(s.per_app_tracking));
    l10n.set_enable_elevated_task(SharedString::from(s.enable_elevated_task));
    l10n.set_elevated_task_subtitle(SharedString::from(s.elevated_task_subtitle));
    l10n.set_click_bar_hint(SharedString::from(s.click_bar_hint));
    l10n.set_live_active_apps(SharedString::from(s.live_active_apps));
    l10n.set_hide_when_network_off(SharedString::from(s.hide_when_network_off));
    l10n.set_ultra_widget_ram(SharedString::from(s.ultra_widget_ram));
    l10n.set_ultra_widget_ram_subtitle(SharedString::from(s.ultra_widget_ram_subtitle));
    l10n.set_sync_widget_colors(SharedString::from(s.sync_widget_colors));
    l10n.set_click_through_locked(SharedString::from(s.click_through_locked));
    l10n.set_app_theme(SharedString::from(s.app_theme));
    l10n.set_system_default(SharedString::from(s.system_default));
    l10n.set_theme_light(SharedString::from(s.theme_light));
    l10n.set_theme_dark(SharedString::from(s.theme_dark));
    l10n.set_more_themes(SharedString::from(s.more_themes));
    l10n.set_icon_style(SharedString::from(s.icon_style));
    l10n.set_colorful(SharedString::from(s.colorful));
    l10n.set_monochrome(SharedString::from(s.monochrome));
    l10n.set_dynamic_arrow_spacing(SharedString::from(s.dynamic_arrow_spacing));
    l10n.set_arrow_gap(SharedString::from(s.arrow_gap));
    l10n.set_hide_floating_fullscreen(SharedString::from(s.hide_floating_fullscreen));
    l10n.set_time_format(SharedString::from(s.time_format));
    l10n.set_date_format(SharedString::from(s.date_format));
    l10n.set_website(SharedString::from(s.website));
    l10n.set_issues_support(SharedString::from(s.issues_support));
    l10n.set_total_today(SharedString::from(s.total_today));
    l10n.set_peak(SharedString::from(s.peak));
    l10n.set_range_last_60s(SharedString::from(s.range_last_60s));
    l10n.set_range_last_3m(SharedString::from(s.range_last_3m));
    l10n.set_range_last_5m(SharedString::from(s.range_last_5m));
    l10n.set_range_last_60m(SharedString::from(s.range_last_60m));
    l10n.set_range_custom(SharedString::from(s.range_custom));
    l10n.set_min_short(SharedString::from(s.min_short));
    l10n.set_apply(SharedString::from(s.apply));
    l10n.set_full_screen(SharedString::from(s.full_screen));
    l10n.set_compact(SharedString::from(s.compact));
    l10n.set_show_idle_apps(SharedString::from(s.show_idle_apps));
    l10n.set_turn_on_per_app(SharedString::from(s.turn_on_per_app));
    l10n.set_col_application(SharedString::from(s.col_application));
    l10n.set_col_network(SharedString::from(s.col_network));
    l10n.set_col_live_total(SharedString::from(s.col_live_total));
    l10n.set_col_session_total(SharedString::from(s.col_session_total));
    l10n.set_clear(SharedString::from(s.clear));
    l10n.set_no_app_traffic(SharedString::from(s.no_app_traffic));
    l10n.set_dblclick_day_hint(SharedString::from(s.dblclick_day_hint));
    l10n.set_dblclick_month_hint(SharedString::from(s.dblclick_month_hint));
    l10n.set_info_app_tracker_desc(SharedString::from(s.info_app_tracker_desc));
    l10n.set_info_windows_tracker_desc(SharedString::from(s.info_windows_tracker_desc));
    l10n.set_info_live_apps_desc(SharedString::from(s.info_live_apps_desc));
    l10n.set_info_all_networks_desc(SharedString::from(s.info_all_networks_desc));
    l10n.set_custom_network(SharedString::from(s.custom_network));
    l10n.set_info_custom_network_desc(SharedString::from(s.info_custom_network_desc));
    l10n.set_sec_widget_mode(SharedString::from(s.sec_widget_mode));
    l10n.set_display_mode(SharedString::from(s.display_mode));
    l10n.set_taskbar_dock(SharedString::from(s.taskbar_dock));
    l10n.set_floating_widget(SharedString::from(s.floating_widget));
    l10n.set_floating_style(SharedString::from(s.floating_style));
    l10n.set_always_on_top(SharedString::from(s.always_on_top));
    l10n.set_lock_floating_pos(SharedString::from(s.lock_floating_pos));
    l10n.set_click_through_subtitle(SharedString::from(s.click_through_subtitle));
    l10n.set_floating_opacity(SharedString::from(s.floating_opacity));
    l10n.set_floating_radius(SharedString::from(s.floating_radius));
    l10n.set_floating_scale(SharedString::from(s.floating_scale));
    l10n.set_upload_up_icon(SharedString::from(s.upload_up_icon));
    l10n.set_upload_down_icon(SharedString::from(s.upload_down_icon));
    l10n.set_sec_typography_colors(SharedString::from(s.sec_typography_colors));
    l10n.set_font_size_pt(SharedString::from(s.font_size_pt));
    l10n.set_weight_light(SharedString::from(s.weight_light));
    l10n.set_weight_regular(SharedString::from(s.weight_regular));
    l10n.set_weight_medium(SharedString::from(s.weight_medium));
    l10n.set_weight_semibold(SharedString::from(s.weight_semibold));
    l10n.set_weight_bold(SharedString::from(s.weight_bold));
    l10n.set_adapt_dark_light_taskbar(SharedString::from(s.adapt_dark_light_taskbar));
    l10n.set_editing_light_palette(SharedString::from(s.editing_light_palette));
    l10n.set_editing_dark_palette(SharedString::from(s.editing_dark_palette));
    l10n.set_up_arrow(SharedString::from(s.up_arrow));
    l10n.set_up_text(SharedString::from(s.up_text));
    l10n.set_down_arrow(SharedString::from(s.down_arrow));
    l10n.set_down_text(SharedString::from(s.down_text));
    l10n.set_pill_fill(SharedString::from(s.pill_fill));
    l10n.set_pill_border(SharedString::from(s.pill_border));
    l10n.set_glow_color(SharedString::from(s.glow_color));
    l10n.set_pill_opacity(SharedString::from(s.pill_opacity));
    l10n.set_glow_intensity(SharedString::from(s.glow_intensity));
    l10n.set_corner_radius(SharedString::from(s.corner_radius));
    l10n.set_border_width(SharedString::from(s.border_width));
    l10n.set_speed_reactive_glow(SharedString::from(s.speed_reactive_glow));
    l10n.set_sec_display_format(SharedString::from(s.sec_display_format));
    l10n.set_unit_type(SharedString::from(s.unit_type));
    l10n.set_hide_kbps(SharedString::from(s.hide_kbps));
    l10n.set_hide_kbps_subtitle(SharedString::from(s.hide_kbps_subtitle));
    l10n.set_show_raw_bytes(SharedString::from(s.show_raw_bytes));
    l10n.set_show_raw_bytes_subtitle(SharedString::from(s.show_raw_bytes_subtitle));
    l10n.set_hide_kbytes(SharedString::from(s.hide_kbytes));
    l10n.set_hide_kbytes_subtitle(SharedString::from(s.hide_kbytes_subtitle));
    l10n.set_decimal_places(SharedString::from(s.decimal_places));
    l10n.set_sec_layout_position(SharedString::from(s.sec_layout_position));
    l10n.set_swap_ul_dl(SharedString::from(s.swap_ul_dl));
    l10n.set_hide_arrows(SharedString::from(s.hide_arrows));
    l10n.set_hide_unit_suffix(SharedString::from(s.hide_unit_suffix));
    l10n.set_short_unit_labels(SharedString::from(s.short_unit_labels));
    l10n.set_line_spacing(SharedString::from(s.line_spacing));
    l10n.set_auto_label(SharedString::from(s.auto_label));
    l10n.set_offset_x(SharedString::from(s.offset_x));
    l10n.set_offset_y(SharedString::from(s.offset_y));
    l10n.set_sec_speed_color_coding(SharedString::from(s.sec_speed_color_coding));
    l10n.set_enable_speed_color_coding(SharedString::from(s.enable_speed_color_coding));
    l10n.set_speed_color_coding_subtitle(SharedString::from(s.speed_color_coding_subtitle));
    l10n.set_low_idle_threshold(SharedString::from(s.low_idle_threshold));
    l10n.set_high_speed_threshold(SharedString::from(s.high_speed_threshold));
    l10n.set_low_idle(SharedString::from(s.low_idle));
    l10n.set_medium_speed(SharedString::from(s.medium_speed));
    l10n.set_high_speed(SharedString::from(s.high_speed));
    l10n.set_hide_presets(SharedString::from(s.hide_presets));
    l10n.set_presets_and_custom(SharedString::from(s.presets_and_custom));
    l10n.set_theme_name_placeholder(SharedString::from(s.theme_name_placeholder));
    l10n.set_backdrop_mica(SharedString::from(s.backdrop_mica));
    l10n.set_backdrop_acrylic(SharedString::from(s.backdrop_acrylic));
    l10n.set_backdrop_solid(SharedString::from(s.backdrop_solid));
    l10n.set_time_fmt_24h(SharedString::from(s.time_fmt_24h));
    l10n.set_time_fmt_12h(SharedString::from(s.time_fmt_12h));
    l10n.set_sec_interface_language(SharedString::from(s.sec_interface_language));
    l10n.set_sec_behavior_sampling(SharedString::from(s.sec_behavior_sampling));
    l10n.set_sec_data_usage(SharedString::from(s.sec_data_usage));
    l10n.set_sec_network_adapter(SharedString::from(s.sec_network_adapter));
    l10n.set_sec_updates_data(SharedString::from(s.sec_updates_data));
    l10n.set_sec_data_export(SharedString::from(s.sec_data_export));
    l10n.set_updating(SharedString::from(s.updating));
    l10n.set_status_connected(SharedString::from(s.status_connected));
    l10n.set_per_app_active_desc(SharedString::from(s.per_app_active_desc));
    l10n.set_per_app_off_desc(SharedString::from(s.per_app_off_desc));
    l10n.set_issues_subtitle(SharedString::from(s.issues_subtitle));
    l10n.set_privacy_policy(SharedString::from(s.privacy_policy));
    l10n.set_update_available(SharedString::from(s.update_available));
    l10n.set_skip_this_version(SharedString::from(s.skip_this_version));
    l10n.set_remind_me_later(SharedString::from(s.remind_me_later));

    let app = win.global::<AppState>();
    if !app.get_update_available() && !app.get_update_downloading() {
        app.set_update_status(SharedString::from(s.up_to_date));
    }
}

fn sync_today_total_card(win: &DashboardWindow, st: &DashState) {
    let s = strings_for(Language::from_id(&st.config.language));
    let theme = st.config.resolve_theme();
    let (mut today_b, mut yest_b, mut bars) = st
        .net_db
        .as_ref()
        .map(|db| db.today_and_yesterday_totals())
        .unwrap_or((0, 0, [0; 4]));

    // Fallback to Windows Tracker today/yesterday when App Tracker has not accumulated data yet
    if today_b == 0 {
        if let Some(wdb) = st.win_db.as_ref() {
            let (wt, wy, wb) = wdb.today_and_yesterday_totals();
            if wt > 0 {
                today_b = wt;
                yest_b = wy;
                bars = wb;
            }
        }
    }

    let (val, unit) = format_bytes_split(today_b);
    let (delta_str, delta_pos) = if yest_b > 0 && today_b > 0 {
        let pct = ((today_b as f64 - yest_b as f64) / yest_b as f64) * 100.0;
        if pct >= 0.5 {
            (format!("↑ +{pct:.0}% {}", s.vs_yesterday), true)
        } else if pct <= -0.5 {
            (format!("↓ {:.0}% {}", pct, s.vs_yesterday), false)
        } else {
            (format!("≈ {}", s.same_as_yesterday), true)
        }
    } else {
        (s.today_combined.to_string(), true)
    };

    let app = win.global::<AppState>();
    app.set_live_today_value(SharedString::from(val));
    app.set_live_today_unit(SharedString::from(unit));
    app.set_live_today_delta(SharedString::from(delta_str));
    app.set_live_today_delta_positive(delta_pos);
    app.set_today_bars_img(render_mini_vertical_bars(
        108,
        68,
        &bars,
        theme.success_color,
    ));
}

#[allow(dead_code)]
fn resolve_per_app_status_display(
    app_tracker_enabled: bool,
    per_app_enabled: bool,
    bar_up: bool,
    bar_elevated: bool,
    etw_active: bool,
    etw_err: &str,
    task_info: &ElevatedTaskInfo,
) -> (&'static str, &'static str, &'static str) {
    resolve_per_app_status_display_for(
        Language::En,
        app_tracker_enabled,
        per_app_enabled,
        bar_up,
        bar_elevated,
        etw_active,
        etw_err,
        task_info,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_per_app_status_display_for(
    lang: Language,
    app_tracker_enabled: bool,
    per_app_enabled: bool,
    bar_up: bool,
    bar_elevated: bool,
    etw_active: bool,
    etw_err: &str,
    task_info: &ElevatedTaskInfo,
) -> (&'static str, &'static str, &'static str) {
    let s = strings_for(lang);
    let ex = extra_strings_for(lang);
    if !app_tracker_enabled || !per_app_enabled {
        return ("off", s.per_app_off, s.per_app_off_desc);
    }
    let svc_state = resolve_elevated_service_state(
        bar_up,
        bar_elevated,
        etw_active,
        per_app_enabled,
        task_info,
    );
    if svc_state == ElevatedServiceState::ActiveRunning {
        return ("active", s.active, s.per_app_active_desc);
    }
    if !bar_up {
        return ("paused", ex.paused_badge, ex.widget_closed_resume);
    }
    if updater::is_msstore_build() && !bar_elevated {
        return ("paused", s.per_app_admin_required, ex.admin_or_github_desc);
    }
    if !bar_elevated && task_info.exists {
        if task_info.exe_matches_current && task_info.is_highest_available {
            return ("paused", ex.pending_badge, ex.pending_next_signin);
        }
        return ("paused", ex.needs_setup_badge, ex.needs_setup_refresh);
    }
    if !etw_err.is_empty() {
        ("starting", s.per_app_starting, ex.waiting_admin)
    } else {
        ("starting", s.per_app_starting, s.per_app_starting_desc)
    }
}

fn sync_bar_runtime_status_ui(win: &DashboardWindow, st: &DashState) {
    let bar_up = is_bar_running();
    let app = win.global::<AppState>();
    app.set_bar_running(bar_up);
    app.set_elevated_task_registered(st.elevated_task_info.exists);

    let now_ts = Local::now().timestamp();
    let runtime = BarRuntimeStatus::read_latest().filter(|s| {
        bar_up && (now_ts - s.updated_at_ts).abs() <= 30
    });

    let (bar_elevated, etw_active, etw_err, live_apps) = match runtime {
        Some(r) => (r.is_elevated, r.etw_active, r.etw_error, r.live_top_apps),
        None => (is_process_elevated(), false, String::new(), Vec::new()),
    };

    app.set_is_elevated(bar_elevated || is_process_elevated());
    app.set_etw_active(etw_active);

    let (state_id, badge, detail) = resolve_per_app_status_display_for(
        Language::from_id(&st.config.language),
        st.config.enable_app_tracker,
        st.config.enable_per_app_tracker,
        bar_up,
        bar_elevated,
        etw_active,
        &etw_err,
        &st.elevated_task_info,
    );

    app.set_elevated_service_state(SharedString::from(state_id));
    app.set_etw_diag_badge(SharedString::from(badge));
    app.set_etw_diag_detail(SharedString::from(detail));

    let live_items: Vec<LiveAppSpeedItem> = live_apps
        .into_iter()
        .filter(|a| st.show_idle_live_apps || (a.rx_bps + a.tx_bps >= 1.0))
        .map(|a| {
            let is_active = a.rx_bps + a.tx_bps >= 1.0;
            let dl = format_speed(a.rx_bps, st.config.unit_mode, 1, false).compact();
            let ul = format_speed(a.tx_bps, st.config.unit_mode, 1, false).compact();
            let tot = format_speed(a.rx_bps + a.tx_bps, st.config.unit_mode, 1, false).compact();
            let sess_tot = format_bytes(a.session_rx_bytes.saturating_add(a.session_tx_bytes));
            let ssid = if a.active_ssid.trim().is_empty() {
                "—".to_string()
            } else {
                a.active_ssid
            };
            LiveAppSpeedItem {
                exe_name: SharedString::from(a.exe_name),
                display_name: SharedString::from(a.display_name),
                active_ssid: SharedString::from(ssid),
                download_text: SharedString::from(dl),
                upload_text: SharedString::from(ul),
                total_text: SharedString::from(tot),
                session_total_text: SharedString::from(sess_tot),
                is_active,
            }
        })
        .collect();
    app.set_live_active_apps(ModelRc::from(live_items.as_slice()));
}

fn spawn_elevated_task_probe(win: &DashboardWindow) {
    let weak = win.as_weak();
    let _ = thread::Builder::new()
        .name("elevated-task-probe".to_string())
        .spawn(move || {
            let info = query_elevated_task_info();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    with_ui_state(|st_rc| {
                        let mut st = st_rc.borrow_mut();
                        st.elevated_task_info = info;
                        #[cfg(not(feature = "msstore"))]
                        {
                            let bar_up = is_bar_running();
                            let now_ts = Local::now().timestamp();
                            let bar_elevated = bar_up
                                && BarRuntimeStatus::read_latest()
                                    .filter(|s| (now_ts - s.updated_at_ts).abs() <= 30)
                                    .is_some_and(|s| s.is_elevated);
                            if st.config.enable_per_app_tracker
                                && !st.elevated_task_info.exists
                                && !bar_elevated
                            {
                                // Scheduled task is missing (e.g., after uninstall + reinstall over kept data);
                                // reset to Off so user explicitly grants one-time admin permission again.
                                st.config.enable_per_app_tracker = false;
                                let _ = st.config.save_atomic();
                                w.global::<AppState>().set_per_app_tracker_enabled(false);
                                push_telemetry_config(&st);
                                let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::StopEtw);
                            }
                        }
                        sync_bar_runtime_status_ui(&w, &st);
                    });
                }
            });
        });
}

fn sync_color_picker_quick_swatches(win: &DashboardWindow, theme: &ThemePreset) {
    let raw = [
        theme.accent_primary.with_alpha(255),
        theme.accent_secondary.with_alpha(255),
        theme.download_color.with_alpha(255),
        theme.upload_color.with_alpha(255),
        theme.text_primary.with_alpha(255),
        theme.success_color.with_alpha(255),
    ];
    let cols: Vec<Color> = raw.iter().copied().map(to_slint_color).collect();
    let hexes: Vec<SharedString> = raw
        .iter()
        .map(|c| SharedString::from(c.to_hex_rgba()))
        .collect();
    let app = win.global::<AppState>();
    app.set_cp_quick_swatches(ModelRc::from(cols.as_slice()));
    app.set_cp_quick_hexes(ModelRc::from(hexes.as_slice()));
}

fn sync_theme_tokens_and_vibrancy(win: &DashboardWindow, st: &mut DashState) {
    let lang = Language::from_id(&st.config.language);
    let effective_font = resolve_ui_font_for_language(&st.config.app_font_family, lang);
    let theme = st.config.resolve_theme();
    let op = st.config.effective_surface_opacity(&theme);
    let tokens = win.global::<ThemeTokens>();
    tokens.set_is_dark(theme.is_dark);
    tokens.set_app_font_family(SharedString::from(effective_font.as_str()));
    tokens.set_window_bg(to_slint_color(theme.window_bg.with_alpha(255)));
    tokens.set_window_bg_2(to_slint_color(theme.window_bg_secondary.with_alpha(255)));
    tokens.set_card_bg(to_slint_color(theme.card_bg));
    tokens.set_card_border(to_slint_color(theme.card_border));
    tokens.set_sidebar_bg(to_slint_color(theme.sidebar_bg));
    tokens.set_text_primary(to_slint_color(theme.text_primary));
    tokens.set_text_secondary(to_slint_color(theme.text_secondary));
    tokens.set_accent_primary(to_slint_color(theme.accent_primary));
    tokens.set_accent_secondary(to_slint_color(theme.accent_secondary));
    tokens.set_download_color(to_slint_color(theme.download_color));
    tokens.set_upload_color(to_slint_color(theme.upload_color));
    tokens.set_success_color(to_slint_color(theme.success_color));
    tokens.set_warning_color(to_slint_color(theme.warning_color));
    tokens.set_window_opacity(op);

    let app = win.global::<AppState>();
    let theme_mode_idx = match st.config.theme_mode.as_str() {
        "system" => 0,
        "light" => 1,
        "dark" => 2,
        _ => 3,
    };
    app.set_theme_mode_idx(theme_mode_idx);
    app.set_show_titlebar_theme_toggle(st.config.uses_flagship_theme_mode());
    app.set_icon_style(SharedString::from(st.config.icon_style.as_str()));

    let style_key = (st.config.backdrop_mode, theme.is_dark);
    if st.last_applied_style != Some(style_key) {
        if apply_window_style(win.window(), st.config.backdrop_mode, &theme) {
            st.last_applied_style = Some(style_key);
        }
    }
    sync_color_picker_quick_swatches(win, &theme);

    {
        let (lock, cvar) = &*st.shared_graph;
        if let Ok(mut g) = lock.lock() {
            g.theme = theme.clone();
            g.unit_mode = st.config.unit_mode;
            g.language = lang;
            g.dirty = true;
            cvar.notify_one();
        }
    }

    if !st.st_running {
        let accent = if st.st_is_upload {
            theme.upload_color
        } else if st.st_phase_accent.a > 0 {
            st.st_phase_accent
        } else {
            theme.accent_primary
        };
        let gauge = render_speed_gauge(230, 230, st.st_live_mbps, st.st_progress, accent, &theme);
        let wave = render_speedtest_waveform(440, 44, &st.st_waveform, st.st_is_upload, &theme);
        let app = win.global::<AppState>();
        app.set_st_gauge_img(gauge);
        app.set_st_waveform_img(wave);
        app.set_st_has_waveform(st.st_waveform.len() >= 2);
    }

    sync_today_total_card(win, st);
    sync_theme_cards(win, st);
    sync_arrow_pack_rows(win, st);
    sync_usage_chart_visuals(win, st);
}

fn chunk_theme_cards(items: Vec<ThemeCardItem>) -> ModelRc<ThemeCardRow> {
    let rows: Vec<ThemeCardRow> = items
        .chunks(4)
        .map(|chunk| ThemeCardRow {
            items: ModelRc::from(chunk.to_vec().as_slice()),
        })
        .collect();
    ModelRc::from(rows.as_slice())
}

fn build_theme_card(t: &ThemePreset, active_id: &str) -> ThemeCardItem {
    ThemeCardItem {
        id: SharedString::from(t.id.as_str()),
        name: SharedString::from(t.name.as_str()),
        is_dark: t.is_dark,
        bg_color: to_slint_color(t.window_bg.with_alpha(255)),
        bg2_color: to_slint_color(t.window_bg_secondary.with_alpha(255)),
        accent_color: to_slint_color(t.accent_primary.with_alpha(255)),
        dl_color: to_slint_color(t.download_color.with_alpha(255)),
        ul_color: to_slint_color(t.upload_color.with_alpha(255)),
        active: t.id == active_id,
    }
}

fn sync_theme_cards(win: &DashboardWindow, st: &DashState) {
    let active_id = st.config.active_theme_id.as_str();
    let presets = ThemePreset::more_themes_presets();
    let light: Vec<ThemeCardItem> = presets
        .iter()
        .filter(|t| !t.is_dark)
        .map(|t| build_theme_card(t, active_id))
        .collect();
    let dark: Vec<ThemeCardItem> = presets
        .iter()
        .filter(|t| t.is_dark)
        .map(|t| build_theme_card(t, active_id))
        .collect();
    let custom: Vec<ThemeCardItem> = st
        .config
        .custom_themes
        .iter()
        .map(|t| build_theme_card(t, active_id))
        .collect();

    let app = win.global::<AppState>();
    app.set_light_theme_rows(chunk_theme_cards(light));
    app.set_dark_theme_rows(chunk_theme_cards(dark));
    app.set_custom_theme_rows(chunk_theme_cards(custom));
    app.set_backdrop_mode(SharedString::from(st.config.backdrop_mode.id()));
}

fn build_arrow_tile(pack: ArrowPack, st: &mut DashState, theme: &ThemePreset) -> ArrowPackItem {
    let use_bitmap = builtin_arrow_svg(pack, true).is_some();
    let (up_icon, down_icon) = if use_bitmap {
        (
            render_arrow_icon_image(
                &mut st.icon_cache,
                pack,
                true,
                None,
                theme.upload_color.with_alpha(255),
                24,
            ),
            render_arrow_icon_image(
                &mut st.icon_cache,
                pack,
                false,
                None,
                theme.download_color.with_alpha(255),
                24,
            ),
        )
    } else {
        (Image::default(), Image::default())
    };

    // Eliminate any duplicated text labels inside non-bitmap pack tiles
    let badge_text = if !use_bitmap && pack == ArrowPack::BracketArrows {
        "[↑↓]"
    } else {
        ""
    };

    ArrowPackItem {
        id: SharedString::from(pack.id()),
        label: SharedString::from(pack.label()),
        badge_text: SharedString::from(badge_text),
        up_icon,
        down_icon,
        use_bitmap,
        active: st.config.taskbar.arrow_pack == pack,
    }
}

fn chunk_arrow_rows(items: Vec<ArrowPackItem>) -> ModelRc<ArrowPackRow> {
    let rows: Vec<ArrowPackRow> = items
        .chunks(4)
        .map(|chunk| ArrowPackRow {
            items: ModelRc::from(chunk.to_vec().as_slice()),
        })
        .collect();
    ModelRc::from(rows.as_slice())
}

fn sync_arrow_pack_rows(win: &DashboardWindow, st: &mut DashState) {
    let theme = st.config.resolve_theme();
    let fav: Vec<ArrowPackItem> = FAVORITE_PACKS
        .iter()
        .map(|&p| build_arrow_tile(p, st, &theme))
        .collect();
    let extra_packs: Vec<ArrowPack> = ArrowPack::BUILTINS
        .iter()
        .copied()
        .filter(|p| !FAVORITE_PACKS.contains(p))
        .collect();
    let extra_count = extra_packs.len() as i32;

    let app = win.global::<AppState>();
    let show_extra = app.get_show_extra_arrows();
    app.set_favorite_arrow_rows(chunk_arrow_rows(fav));
    if show_extra {
        let extra: Vec<ArrowPackItem> = extra_packs
            .into_iter()
            .map(|p| build_arrow_tile(p, st, &theme))
            .collect();
        app.set_extra_arrow_rows(chunk_arrow_rows(extra));
    } else {
        app.set_extra_arrow_rows(ModelRc::default());
    }
    app.set_extra_arrow_count(extra_count);
}

fn read_target_color(st: &DashState, target: &str) -> RgbaColor {
    match target {
        "low_speed" => st.config.taskbar.color_low,
        "med_speed" => st.config.taskbar.color_medium,
        "high_speed" => st.config.taskbar.color_high,
        _ => {
            let pal: TaskbarColorPalette = if st.config.taskbar.auto_dark_light_taskbar {
                st.config.taskbar.effective_palette(st.editing_light_palette)
            } else {
                st.config.taskbar.as_palette()
            };
            match target {
                "up_arrow" => pal.upload_arrow_color,
                "up_text" => pal.upload_text_color,
                "dn_arrow" => pal.download_arrow_color,
                "dn_text" => pal.download_text_color,
                "pill_bg" => pal.pill_bg_color,
                "border" => pal.border_color,
                "glow" => pal.glow_color,
                _ => pal.upload_arrow_color,
            }
        }
    }
}

fn write_target_color(st: &mut DashState, target: &str, col: RgbaColor) -> bool {
    match target {
        "low_speed" => {
            st.config.taskbar.color_low = col;
            return true;
        }
        "med_speed" => {
            st.config.taskbar.color_medium = col;
            return true;
        }
        "high_speed" => {
            st.config.taskbar.color_high = col;
            return true;
        }
        _ => {}
    }

    if st.config.taskbar.auto_dark_light_taskbar {
        let mut pal = st
            .config
            .taskbar
            .effective_palette(st.editing_light_palette);
        match target {
            "up_arrow" => pal.upload_arrow_color = col,
            "up_text" => pal.upload_text_color = col,
            "dn_arrow" => pal.download_arrow_color = col,
            "dn_text" => pal.download_text_color = col,
            "pill_bg" => pal.pill_bg_color = col,
            "border" => pal.border_color = col,
            "glow" => pal.glow_color = col,
            _ => return false,
        }
        st.config.sync_widget_colors_with_theme = false;
        if st.editing_light_palette {
            st.config.taskbar.light_palette = Some(pal);
        } else {
            st.config.taskbar.dark_palette = Some(pal.clone());
            st.config.taskbar.apply_palette(&pal);
        }
        true
    } else {
        match target {
            "up_arrow" => st.config.taskbar.upload_arrow_color = col,
            "up_text" => st.config.taskbar.upload_text_color = col,
            "dn_arrow" => st.config.taskbar.download_arrow_color = col,
            "dn_text" => st.config.taskbar.download_text_color = col,
            "pill_bg" => st.config.taskbar.pill_bg_color = col,
            "border" => st.config.taskbar.border_color = col,
            "glow" => st.config.taskbar.glow_color = col,
            _ => return false,
        }
        st.config.sync_widget_colors_with_theme = false;
        true
    }
}

fn sync_picker_preview_fields(win: &DashboardWindow, col: RgbaColor, hsva: Option<(f32, f32, f32, f32)>) {
    let (h, s, v, a) = hsva.unwrap_or_else(|| col.to_hsva());
    let hue_pure = RgbaColor::from_hsva(h, 1.0, 1.0, 1.0);
    let app = win.global::<AppState>();
    app.set_cp_hue(h);
    app.set_cp_sat(s);
    app.set_cp_val(v);
    app.set_cp_alpha(a);
    app.set_cp_hue_color(to_slint_color(hue_pure));
    app.set_cp_opaque_color(to_slint_color(col.with_alpha(255)));
    app.set_cp_preview_color(to_slint_color(col));
    app.set_cp_hex(SharedString::from(col.to_hex_rgba()));
}

fn sync_appearance_ui(win: &DashboardWindow, st: &mut DashState) {
    let cfg = &st.config;
    let tb = &cfg.taskbar;
    let custom_up = tb.custom_up_icon_path.as_deref();
    let custom_dn = tb.custom_down_icon_path.as_deref();

    let eff_pal = if tb.auto_dark_light_taskbar {
        tb.effective_palette(st.editing_light_palette)
    } else {
        tb.as_palette()
    };

    let tb_font_idx = st
        .available_fonts
        .iter()
        .position(|f| f.eq_ignore_ascii_case(&tb.font_family))
        .unwrap_or(0) as i32;

    let unit_idx = match cfg.unit_mode {
        UnitMode::AutoBits => 0,
        UnitMode::AutoBytes => 1,
        UnitMode::FixedKbps => 2,
        UnitMode::FixedMbps => 3,
        UnitMode::FixedKBps => 4,
        UnitMode::FixedMBps => 5,
    };
    let fl_style_idx = match cfg.floating.style {
        FloatingStyle::CompactPill => 0,
        FloatingStyle::HorizontalBar => 1,
        FloatingStyle::GlassCard => 2,
    };

    let app = win.global::<AppState>();
    app.set_bar_running(is_bar_running());
    app.set_widget_mode(SharedString::from(cfg.widget_mode.id()));
    app.set_floating_style(SharedString::from(cfg.floating.style.id()));
    app.set_floating_style_idx(fl_style_idx);
    app.set_floating_always_on_top(cfg.floating.always_on_top);
    app.set_floating_locked(cfg.floating.locked);
    app.set_floating_click_through(cfg.floating.click_through_when_locked);
    app.set_floating_hide_fullscreen(cfg.floating.hide_in_fullscreen);
    app.set_floating_opacity(cfg.floating.opacity);
    app.set_floating_corner_radius(cfg.floating.corner_radius);
    app.set_floating_scale(cfg.floating.scale);

    app.set_sync_widget_colors_with_theme(cfg.sync_widget_colors_with_theme);
    app.set_tb_editing_light_palette(st.editing_light_palette);

    app.set_tb_up_arrow_color(to_slint_color(eff_pal.upload_arrow_color));
    app.set_tb_up_text_color(to_slint_color(eff_pal.upload_text_color));
    app.set_tb_dn_arrow_color(to_slint_color(eff_pal.download_arrow_color));
    app.set_tb_dn_text_color(to_slint_color(eff_pal.download_text_color));
    app.set_tb_pill_bg_color(to_slint_color(eff_pal.pill_bg_color));
    app.set_tb_border_color(to_slint_color(eff_pal.border_color));
    app.set_tb_glow_color(to_slint_color(eff_pal.glow_color));

    app.set_tb_up_arrow_hex(SharedString::from(eff_pal.upload_arrow_color.to_hex_rgba()));
    app.set_tb_up_text_hex(SharedString::from(eff_pal.upload_text_color.to_hex_rgba()));
    app.set_tb_dn_arrow_hex(SharedString::from(eff_pal.download_arrow_color.to_hex_rgba()));
    app.set_tb_dn_text_hex(SharedString::from(eff_pal.download_text_color.to_hex_rgba()));
    app.set_tb_pill_bg_hex(SharedString::from(eff_pal.pill_bg_color.to_hex_rgba()));
    app.set_tb_border_hex(SharedString::from(eff_pal.border_color.to_hex_rgba()));
    app.set_tb_glow_hex(SharedString::from(eff_pal.glow_color.to_hex_rgba()));

    app.set_tb_pill_opacity(tb.pill_opacity);
    app.set_tb_corner_radius(tb.corner_radius);
    app.set_tb_border_width(tb.border_width);
    app.set_tb_glow_intensity(tb.glow_intensity);
    app.set_tb_speed_reactive_glow(tb.speed_reactive_glow);
    app.set_tb_layout_mode(SharedString::from(tb.layout_mode.id()));
    app.set_tb_font_family(SharedString::from(tb.font_family.as_str()));
    app.set_tb_font_weight(SharedString::from(tb.font_weight.id()));
    app.set_tb_font_size_pt(tb.font_size_pt);
    app.set_tb_font_scale(tb.font_size_scale);
    app.set_tb_dpi_override(tb.dpi_scale_override);
    app.set_tb_offset_x(tb.offset_x);
    app.set_tb_offset_y(tb.offset_y);
    app.set_tb_unit_mode(SharedString::from(cfg.unit_mode.id()));
    app.set_tb_unit_idx(unit_idx);
    app.set_tb_decimals(cfg.decimal_precision as i32);
    app.set_tb_idle_lt_01(cfg.show_idle_lt_point_one);
    app.set_tb_hide_kbps(tb.hide_kbps);
    app.set_tb_show_raw_bytes(tb.show_raw_bytes && !tb.hide_kbytes);
    app.set_tb_hide_kbytes(tb.hide_kbytes);
    app.set_tb_swap_order(tb.swap_order);
    app.set_tb_hide_arrows(tb.hide_arrows);
    app.set_tb_hide_unit_suffix(tb.hide_unit_suffix);
    app.set_tb_short_unit_labels(tb.short_unit_labels);
    app.set_tb_line_spacing_px(tb.line_spacing_px);
    app.set_tb_dynamic_arrow_spacing(tb.dynamic_arrow_spacing);
    app.set_tb_arrow_speed_gap_px(tb.active_arrow_speed_gap_px());
    app.set_tb_auto_dark_light(tb.auto_dark_light_taskbar);
    app.set_tb_color_coding(tb.enable_color_coding);
    app.set_tb_speed_low_mbps(tb.speed_low_mbps as f32);
    app.set_tb_speed_high_mbps(tb.speed_high_mbps as f32);
    app.set_tb_color_low(to_slint_color(tb.color_low));
    app.set_tb_color_medium(to_slint_color(tb.color_medium));
    app.set_tb_color_high(to_slint_color(tb.color_high));
    app.set_tb_color_low_hex(SharedString::from(tb.color_low.to_hex_rgba()));
    app.set_tb_color_medium_hex(SharedString::from(tb.color_medium.to_hex_rgba()));
    app.set_tb_color_high_hex(SharedString::from(tb.color_high.to_hex_rgba()));
    app.set_tb_font_idx(tb_font_idx);
    app.set_custom_up_path(SharedString::from(custom_up.unwrap_or("")));
    app.set_custom_dn_path(SharedString::from(custom_dn.unwrap_or("")));
    sync_arrow_pack_rows(win, st);
}

fn sync_fonts_languages_and_settings_ui(win: &DashboardWindow, st: &DashState) {
    let app = win.global::<AppState>();

    let font_models: Vec<SharedString> = st
        .available_fonts
        .iter()
        .map(|s| SharedString::from(s.as_str()))
        .collect();
    app.set_available_fonts(ModelRc::from(font_models.as_slice()));
    let app_font_idx = st
        .available_fonts
        .iter()
        .position(|f| f.eq_ignore_ascii_case(&st.config.app_font_family))
        .unwrap_or(0) as i32;
    let tb_font_idx = st
        .available_fonts
        .iter()
        .position(|f| f.eq_ignore_ascii_case(&st.config.taskbar.font_family))
        .unwrap_or(0) as i32;
    app.set_app_font_idx(app_font_idx);
    app.set_tb_font_idx(tb_font_idx);

    let lang_models: Vec<SharedString> = Language::ALL
        .iter()
        .map(|l| SharedString::from(l.display_name()))
        .collect();
    let lang_font_models: Vec<SharedString> = Language::ALL
        .iter()
        .map(|&l| SharedString::from(native_font_for_language_label(l)))
        .collect();
    let cur_lang = Language::from_id(&st.config.language);
    let lang_idx = Language::ALL
        .iter()
        .position(|&l| l == cur_lang)
        .unwrap_or(0) as i32;
    app.set_language_labels(ModelRc::from(lang_models.as_slice()));
    app.set_language_fonts(ModelRc::from(lang_font_models.as_slice()));
    app.set_language_idx(lang_idx);

    app.set_app_version(SharedString::from(updater::current_version()));
    let data_dir_str = AppConfig::data_dir()
        .to_string_lossy()
        .replace('/', "\\");
    app.set_data_dir_path(SharedString::from(data_dir_str));
    app.set_start_with_windows(st.config.start_with_windows);
    app.set_auto_hide_fullscreen(st.config.auto_hide_fullscreen);
    app.set_hide_when_network_off(st.config.hide_when_network_off);
    app.set_ultra_widget_ram_mode(st.config.ultra_widget_ram_mode);
    app.set_live_custom_minutes_text(SharedString::from(st.config.custom_live_minutes.to_string()));
    app.set_show_idle_live_apps(st.show_idle_live_apps);
    app.set_app_tracker_enabled(st.config.enable_app_tracker);
    app.set_per_app_tracker_enabled(st.config.enable_per_app_tracker);
    app.set_refresh_interval_ms(st.config.refresh_interval_ms as i32);
    app.set_show_virtual_adapters(st.config.show_virtual_adapters);
    app.set_auto_check_updates(st.config.auto_check_updates);
    app.set_time_format_idx(if st.config.time_format == TimeFormat::Hour12 {
        1
    } else {
        0
    });
    app.set_date_format_idx(match st.config.date_format {
        DateFormat::DmyDash => 0,
        DateFormat::MdyDash => 1,
        DateFormat::YmdDash => 2,
        DateFormat::DmySlash => 3,
        DateFormat::MdySlash => 4,
        DateFormat::DmyDot => 5,
        DateFormat::SystemRegional => 6,
    });

    sync_adapter_dropdown(win, st);
    sync_bar_runtime_status_ui(win, st);
}

fn visible_adapters(st: &DashState) -> Vec<AdapterInfo> {
    st.adapters
        .iter()
        .filter(|a| st.config.show_virtual_adapters || !a.is_vpn_or_virtual)
        .cloned()
        .collect()
}

fn sync_adapter_dropdown(win: &DashboardWindow, st: &DashState) {
    let s = strings_for(Language::from_id(&st.config.language));
    let mut labels = vec![
        SharedString::from(s.auto_label),
        SharedString::from(s.all_active_adapters),
    ];
    let filtered = visible_adapters(st);
    for a in &filtered {
        labels.push(SharedString::from(a.alias.as_str()));
    }

    let idx = match &st.config.adapter_filter {
        AdapterFilterMode::VpnAwarePhysical => 0,
        AdapterFilterMode::AllActive => 1,
        AdapterFilterMode::Pinned(guid) => filtered
            .iter()
            .position(|a| a.guid.eq_ignore_ascii_case(guid) || a.alias == *guid)
            .map(|i| (i + 2) as i32)
            .unwrap_or(0),
    };

    let app = win.global::<AppState>();
    app.set_adapter_labels(ModelRc::from(labels.as_slice()));
    app.set_adapter_current_idx(idx);
}

fn bucket_start_ts(st: &DashState, idx: usize) -> Option<i64> {
    if st.usage_tracker_mode == "app" {
        return bucket_time_range(st.usage_app_tf, st.usage_app_anchor, idx).map(|(s, _, _)| s);
    }
    if st.usage_tracker_mode == "windows" {
        let today = Local::now().date_naive();
        match st.usage_win_window {
            WindowsWindow::Today => {
                if idx < 24 {
                    let naive = today.and_hms_opt(idx as u32, 0, 0)?;
                    return match Local.from_local_datetime(&naive) {
                        chrono::LocalResult::Single(d) | chrono::LocalResult::Ambiguous(d, _) => {
                            Some(d.timestamp())
                        }
                        chrono::LocalResult::None => None,
                    };
                }
            }
            WindowsWindow::SevenDays => {
                if idx < 7 {
                    let d = today - chrono::Duration::days(6) + chrono::Duration::days(idx as i64);
                    let naive = d.and_hms_opt(0, 0, 0)?;
                    return match Local.from_local_datetime(&naive) {
                        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
                            Some(dt.timestamp())
                        }
                        chrono::LocalResult::None => None,
                    };
                }
            }
            WindowsWindow::ThirtyDays | WindowsWindow::Custom { .. } => {
                if idx < 30 {
                    let d = today - chrono::Duration::days(29) + chrono::Duration::days(idx as i64);
                    let naive = d.and_hms_opt(0, 0, 0)?;
                    return match Local.from_local_datetime(&naive) {
                        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
                            Some(dt.timestamp())
                        }
                        chrono::LocalResult::None => None,
                    };
                }
            }
        }
    }
    None
}

fn format_bucket_display_label(
    start_ts: i64,
    fallback_label: &str,
    tf: AppTimeframe,
    win_window: WindowsWindow,
    tracker_mode: &str,
    date_fmt: DateFormat,
    time_fmt: TimeFormat,
) -> String {
    if start_ts > 0 {
        if let Some(dt) = Local.timestamp_opt(start_ts, 0).single() {
            let d = dt.date_naive();
            let is_hourly = (tracker_mode == "app" && tf == AppTimeframe::Day)
                || (tracker_mode == "windows" && matches!(win_window, WindowsWindow::Today));
            if is_hourly {
                return format!(
                    "{} • {}",
                    format_date(d, date_fmt),
                    format_hour_range(dt.hour(), time_fmt)
                );
            }
            if tracker_mode == "windows" || matches!(tf, AppTimeframe::Week | AppTimeframe::Month) {
                return format_date(d, date_fmt);
            }
        }
    }
    fallback_label.to_string()
}

fn format_period_header_label(
    nav: &PeriodNavState,
    tf: AppTimeframe,
    date_fmt: DateFormat,
) -> String {
    match tf {
        AppTimeframe::Day => format_date(nav.anchor, date_fmt),
        AppTimeframe::Week => {
            let (s, e) = period_time_range(AppTimeframe::Week, nav.anchor);
            let sd = Local
                .timestamp_opt(s, 0)
                .single()
                .map(|d| d.date_naive())
                .unwrap_or(nav.anchor);
            let ed = Local
                .timestamp_opt(e - 1, 0)
                .single()
                .map(|d| d.date_naive())
                .unwrap_or(nav.anchor);
            format!("{} – {}", format_date(sd, date_fmt), format_date(ed, date_fmt))
        }
        AppTimeframe::Month | AppTimeframe::Year => nav.label.clone(),
    }
}

fn refresh_selected_bucket_apps(st: &mut DashState) {
    st.usage_selected_bucket_profiles = None;
    let bar_running = is_bar_running();
    let bar_status = if bar_running {
        BarRuntimeStatus::read_latest()
    } else {
        None
    };
    let bar_etw_active = bar_status.as_ref().is_some_and(|s| s.etw_active);
    let idx = st.usage_selected_bucket_idx;

    if st.usage_tracker_mode == "app" {
        if idx >= 0 {
            if let Some((start_ts, end_ts, lbl)) =
                bucket_time_range(st.usage_app_tf, st.usage_app_anchor, idx as usize)
            {
                st.usage_selected_bucket_label = format_bucket_display_label(
                    start_ts,
                    &lbl,
                    st.usage_app_tf,
                    st.usage_win_window,
                    &st.usage_tracker_mode,
                    st.config.date_format,
                    st.config.time_format,
                );
                // Synchronize BOTH Wi-Fi Networks AND App Breakdown strictly to the clicked slice
                st.usage_selected_bucket_profiles = st
                    .net_db
                    .as_ref()
                    .map(|db| db.query_networks_for_range(start_ts, end_ts));
                st.usage_app_rows = st
                    .apps_db
                    .as_ref()
                    .map(|db| {
                        db.query_apps_for_range(start_ts, end_ts, st.usage_selected_ssid.as_deref())
                    })
                    .unwrap_or_default();
            }
        } else {
            st.usage_selected_bucket_label.clear();
            let (p_start_ts, p_end_ts) = period_time_range(st.usage_app_tf, st.usage_app_anchor);
            st.usage_app_rows = st
                .apps_db
                .as_ref()
                .map(|db| {
                    db.query_apps_for_range(
                        p_start_ts,
                        p_end_ts,
                        st.usage_selected_ssid.as_deref(),
                    )
                })
                .unwrap_or_default();
        }

        if updater::is_msstore_build() {
            st.usage_app_rows.clear();
            st.usage_app_notice.clear();
        } else {
            let ex = extra_strings_for(Language::from_id(&st.config.language));
            if st.usage_app_rows.is_empty() && !st.config.enable_per_app_tracker {
                st.usage_app_notice = ex.notice_per_app_off.to_string();
            } else if st.usage_app_rows.is_empty() && !bar_running {
                st.usage_app_notice = ex.notice_per_app_paused.to_string();
            } else if st.usage_app_rows.is_empty() && !bar_etw_active {
                st.usage_app_notice = ex.notice_per_app_inactive.to_string();
            } else {
                st.usage_app_notice.clear();
            }
        }
    } else if st.usage_tracker_mode == "windows" && idx >= 0 {
        // Windows Tracker: pure Windows 30-day Wi-Fi network slicing
        st.usage_app_rows.clear();
        st.usage_app_notice.clear();
        if let Some(db) = st.win_db.as_ref() {
            if let Some((lbl, profiles)) =
                db.query_profiles_for_bucket(st.usage_win_window, idx as usize)
            {
                let bucket_ts = bucket_start_ts(st, idx as usize).unwrap_or(0);
                st.usage_selected_bucket_label = format_bucket_display_label(
                    bucket_ts,
                    &lbl,
                    st.usage_app_tf,
                    st.usage_win_window,
                    &st.usage_tracker_mode,
                    st.config.date_format,
                    st.config.time_format,
                );
                st.usage_selected_bucket_profiles = Some(profiles);
            }
        }
    } else {
        st.usage_selected_bucket_label.clear();
        st.usage_app_rows.clear();
        st.usage_app_notice.clear();
    }
}

#[inline]
fn should_fallback_to_all_networks(selected_ssid: Option<&str>, total_bytes: u64) -> bool {
    selected_ssid.is_some_and(|s| !s.trim().is_empty()) && total_bytes == 0
}

fn query_with_empty_fallback<F>(selected_ssid: &mut Option<String>, mut query: F) -> UsageViewResult
where
    F: FnMut(Option<&str>) -> UsageViewResult,
{
    let res = query(selected_ssid.as_deref());
    let total = res.total_received.saturating_add(res.total_sent);
    if should_fallback_to_all_networks(selected_ssid.as_deref(), total) {
        *selected_ssid = None;
        return query(None);
    }
    res
}

fn query_active_usage_from_db(st: &mut DashState) {
    if st.usage_tracker_mode == "app" {
        if let Some(db) = st.net_db.as_ref() {
            let tf = st.usage_app_tf;
            let anchor = st.usage_app_anchor;
            let mut next_anchor = anchor;
            let mut next_nav = None;
            st.usage_view = query_with_empty_fallback(&mut st.usage_selected_ssid, |filter| {
                let (nav, res) = db.query_period(tf, anchor, filter);
                next_anchor = nav.anchor;
                next_nav = Some(nav);
                res
            });
            st.usage_app_anchor = next_anchor;
            st.usage_period_nav = next_nav;
            refresh_selected_bucket_apps(st);
            return;
        }
    } else if st.usage_tracker_mode == "windows" {
        if matches!(st.usage_win_window, WindowsWindow::Custom { .. }) {
            st.usage_win_window = WindowsWindow::SevenDays;
        }
        if let Some(db) = st.win_db.as_ref() {
            let window = st.usage_win_window;
            st.usage_view = query_with_empty_fallback(&mut st.usage_selected_ssid, |filter| {
                db.query_window(window, filter)
            });
            refresh_selected_bucket_apps(st);
            return;
        }
    }
    st.usage_selected_ssid = None;
    st.usage_view = UsageViewResult::default();
    refresh_selected_bucket_apps(st);
}

fn sync_usage_chart_visuals(win: &DashboardWindow, st: &DashState) {
    let app = win.global::<AppState>();
    let theme = st.config.resolve_theme();
    let res = &st.usage_view;
    let total_dl = res.total_received;
    let total_ul = res.total_sent;
    let total_all = total_dl.saturating_add(total_ul);

    let rendered = render_usage_bar_area_chart(
        PlotRect::USAGE_CANVAS_W,
        PlotRect::USAGE_CANVAS_H,
        &res.buckets,
        -1,
        st.usage_selected_bucket_idx,
        st.config.time_format,
        &theme,
    );

    let x_models: Vec<SharedString> = rendered
        .x_labels
        .into_iter()
        .map(SharedString::from)
        .collect();

    let active_profiles = st
        .usage_selected_bucket_profiles
        .as_deref()
        .unwrap_or(res.profiles.as_slice());

    let max_profile_total = active_profiles
        .iter()
        .map(|p| p.bytes_received.saturating_add(p.bytes_sent))
        .max()
        .unwrap_or(1)
        .max(1);

    let selected_lower = st
        .usage_selected_ssid
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();

    let cards: Vec<WifiCardItem> = active_profiles
        .iter()
        .filter(|p| p.bytes_received.saturating_add(p.bytes_sent) > 0)
        .map(|p| {
            let tot = p.bytes_received.saturating_add(p.bytes_sent);
            let link = if p.link_speed_mbps >= 1.0 {
                format!("{:.0} Mbps", p.link_speed_mbps)
            } else {
                String::new()
            };
            WifiCardItem {
                ssid: SharedString::from(p.profile_name.as_str()),
                is_connected: p.is_connected,
                signal_bars: p.signal_bars as i32,
                link_text: SharedString::from(link),
                download_text: SharedString::from(format_bytes(p.bytes_received)),
                upload_text: SharedString::from(format_bytes(p.bytes_sent)),
                total_text: SharedString::from(format_bytes(tot)),
                share_fraction: (tot as f64 / max_profile_total as f64).clamp(0.02, 1.0) as f32,
                selected: !selected_lower.is_empty()
                    && p.profile_name.to_ascii_lowercase() == selected_lower,
            }
        })
        .collect();

    app.set_usage_tracker_mode(SharedString::from(st.usage_tracker_mode.as_str()));
    app.set_usage_windows_window(SharedString::from(st.usage_win_window.id()));
    app.set_usage_app_timeframe(SharedString::from(st.usage_app_tf.id()));
    app.set_usage_selected_ssid(SharedString::from(
        st.usage_selected_ssid.as_deref().unwrap_or(""),
    ));

    if st.usage_tracker_mode == "app" {
        if let Some(ref nav) = st.usage_period_nav {
            let lbl = format_period_header_label(nav, st.usage_app_tf, st.config.date_format);
            app.set_usage_period_label(SharedString::from(lbl));
            app.set_usage_can_prev(nav.can_prev);
            app.set_usage_can_next(nav.can_next);
        }
    }

    let has_data = total_all > 0 || !cards.is_empty();
    app.set_usage_has_data(has_data);
    app.set_usage_total_dl(SharedString::from(format_bytes(total_dl)));
    app.set_usage_total_ul(SharedString::from(format_bytes(total_ul)));
    app.set_usage_total_all(SharedString::from(format_bytes(total_all)));
    app.set_usage_chart(rendered.image);
    app.set_usage_y_top(SharedString::from(rendered.y_ticks[0].as_str()));
    app.set_usage_y_hi(SharedString::from(rendered.y_ticks[1].as_str()));
    app.set_usage_y_lo(SharedString::from(rendered.y_ticks[2].as_str()));
    app.set_usage_x_labels(ModelRc::from(x_models.as_slice()));
    app.set_wifi_cards(ModelRc::from(cards.as_slice()));

    app.set_usage_selected_bucket_idx(st.usage_selected_bucket_idx);
    app.set_usage_selected_bucket_label(SharedString::from(
        st.usage_selected_bucket_label.as_str(),
    ));
    if st.usage_selected_bucket_idx >= 0 {
        if let Some(b) = res.buckets.get(st.usage_selected_bucket_idx as usize) {
            let bt = b.bytes_received.saturating_add(b.bytes_sent);
            app.set_usage_selected_dl(SharedString::from(format_bytes(b.bytes_received)));
            app.set_usage_selected_ul(SharedString::from(format_bytes(b.bytes_sent)));
            app.set_usage_selected_total(SharedString::from(format_bytes(bt)));
        } else {
            app.set_usage_selected_dl(SharedString::new());
            app.set_usage_selected_ul(SharedString::new());
            app.set_usage_selected_total(SharedString::new());
        }
    } else {
        app.set_usage_selected_dl(SharedString::new());
        app.set_usage_selected_ul(SharedString::new());
        app.set_usage_selected_total(SharedString::new());
    }
    app.set_usage_app_notice(SharedString::from(st.usage_app_notice.as_str()));
    let max_app_tot = st
        .usage_app_rows
        .iter()
        .map(|a| a.rx_bytes.saturating_add(a.tx_bytes))
        .max()
        .unwrap_or(1)
        .max(1);
    let app_items: Vec<AppUsageItem> = st
        .usage_app_rows
        .iter()
        .map(|a| {
            let tot = a.rx_bytes.saturating_add(a.tx_bytes);
            AppUsageItem {
                exe_name: SharedString::from(a.exe_name.as_str()),
                display_name: SharedString::from(a.display_name.as_str()),
                download_text: SharedString::from(format_bytes(a.rx_bytes)),
                upload_text: SharedString::from(format_bytes(a.tx_bytes)),
                total_text: SharedString::from(format_bytes(tot)),
                share_fraction: (tot as f64 / max_app_tot as f64).clamp(0.02, 1.0) as f32,
            }
        })
        .collect();
    app.set_usage_app_rows(ModelRc::from(app_items.as_slice()));
}

fn spawn_usage_refresh(
    win: &DashboardWindow,
    st_rc: &Rc<RefCell<DashState>>,
    run_srum_sync: bool,
) {
    {
        let mut st = st_rc.borrow_mut();
        query_active_usage_from_db(&mut st);
        sync_usage_chart_visuals(win, &st);
        sync_today_total_card(win, &st);
        sync_bar_runtime_status_ui(win, &st);
        if run_srum_sync && st.usage_sync_in_flight {
            return;
        }
        if run_srum_sync {
            st.usage_sync_in_flight = true;
            win.global::<AppState>().set_usage_loading(true);
        } else {
            win.global::<AppState>().set_usage_loading(false);
            return;
        }
    }

    let weak = win.as_weak();
    let _ = thread::Builder::new()
        .name("usage-srum-sync".to_string())
        .spawn(move || {
            if is_bar_running() {
                let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::FlushNow);
                thread::sleep(Duration::from_millis(25));
            }
            let mut wlan = crate::network::wifi_ssid::WlanSsidMonitor::new();
            let active_lbl = wlan.active_wifi_label();
            let active_ssid = (!active_lbl.is_empty()).then_some(active_lbl.as_str());
            let mut hints = std::collections::HashMap::new();
            if let Ok(ndb) = NetworkUsageDb::open_default() {
                let _ = ndb.reconcile_generic_wifi_ssids(active_ssid);
                hints = ndb.dominant_real_ssid_by_hour();
            }
            if let Ok(adb) = AppsUsageDb::open_default() {
                let _ = adb.reconcile_generic_wifi_ssids(&hints, active_ssid);
            }
            if let Ok(db) = WindowsUsageDb::open_default() {
                let _ = sync_windows_30day_to_db(&db);
            }

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    with_ui_state(|st_rc| {
                        let mut st = st_rc.borrow_mut();
                        st.usage_sync_in_flight = false;
                        query_active_usage_from_db(&mut st);
                        sync_usage_chart_visuals(&w, &st);
                        sync_today_total_card(&w, &st);
                        sync_bar_runtime_status_ui(&w, &st);
                        w.global::<AppState>().set_usage_loading(false);
                    });
                }
            });
        });
}

fn load_speedtest_history_ui(win: &DashboardWindow, st: &DashState) {
    let records: Vec<SpeedTestRecord> = st
        .net_db
        .as_ref()
        .map(|db| db.recent_speed_tests(5))
        .unwrap_or_default();
    let date_fmt = st.config.date_format;
    let time_fmt = st.config.time_format;
    let items: Vec<SpeedTestHistoryItem> = records
        .into_iter()
        .map(|r| SpeedTestHistoryItem {
            tested_at: SharedString::from(format_tested_at(r.tested_at, date_fmt, time_fmt)),
            ping: SharedString::from(format!("{:.0} ms", r.ping_ms)),
            jitter: SharedString::from(format!("{:.1} ms", r.jitter_ms)),
            download: SharedString::from(format!("{:.1} Mbps", r.download_mbps)),
            upload: SharedString::from(format!("{:.1} Mbps", r.upload_mbps)),
            server: SharedString::from(r.server_info),
        })
        .collect();
    win.global::<AppState>()
        .set_st_history(ModelRc::from(items.as_slice()));
}

fn spawn_update_check(win: &DashboardWindow, manual: bool, lang: Language) {
    let ex_init = extra_strings_for(lang);
    win.global::<AppState>()
        .set_update_status(SharedString::from(ex_init.checking_updates));
    let weak = win.as_weak();

    let _ = thread::Builder::new()
        .name("dashboard-update-check".to_string())
        .spawn(move || {
            let res = updater::check_latest_release();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    with_ui_state(|st_rc| {
                    let app = w.global::<AppState>();
                    let mut st = st_rc.borrow_mut();
                    let cur_lang = Language::from_id(&st.config.language);
                    let s = strings_for(cur_lang);
                    let ex = extra_strings_for(cur_lang);
                    let now_ts = Local::now().timestamp();
                    match res {
                        UpdateCheckResult::UpToDate { current } => {
                            st.config.last_update_check_ts = now_ts;
                            st.ipc.publish(&st.config);
                            st.latest_release = None;
                            app.set_update_available(false);
                            app.set_update_latest_ver(SharedString::default());
                            app.set_update_notes(SharedString::default());
                            app.set_update_status(SharedString::from(format!(
                                "{} (v{current})",
                                s.up_to_date
                            )));
                            if manual {
                                show_toast(&w, &st, s.toast_up_to_date);
                            }
                        }
                        UpdateCheckResult::UpdateAvailable { current: _, release } => {
                            st.config.last_update_check_ts = now_ts;
                            st.ipc.publish(&st.config);
                            let ver = release.version.clone();
                            let notes = release.release_notes.clone();
                            let skipped = st.config.skipped_update_version == ver;
                            st.latest_release = Some(release);
                            app.set_update_available(true);
                            app.set_update_latest_ver(SharedString::from(ver.as_str()));
                            app.set_update_notes(SharedString::from(notes.as_str()));
                            app.set_update_status(SharedString::from(format!(
                                "{}: v{ver}",
                                ex.new_version_available
                            )));
                            if manual || !skipped {
                                app.set_update_modal_visible(true);
                            }
                            if manual {
                                show_toast(
                                    &w,
                                    &st,
                                    &format!("{}: v{ver}", s.toast_update_available),
                                );
                            }
                        }
                        UpdateCheckResult::CheckFailed(err) => {
                            app.set_update_available(false);
                            app.set_update_status(SharedString::from(if manual {
                                err.clone()
                            } else {
                                s.up_to_date.to_string()
                            }));
                            if manual {
                                show_toast(&w, &st, &err);
                            }
                        }
                    }
                    });
                }
            });
        });
}

fn push_telemetry_config(st: &DashState) {
    if let Ok(mut tc) = st.shared_telemetry.lock() {
        tc.adapter_filter = st.config.adapter_filter.clone();
        tc.refresh_interval_ms = st.config.refresh_interval_ms;
        tc.unit_mode = st.config.unit_mode;
        tc.decimals = st.config.decimal_precision;
        tc.idle_lt_01 = st.config.show_idle_lt_point_one;
        tc.hide_kbps = st.config.taskbar.hide_kbps;
        tc.show_raw_bytes = st.config.taskbar.show_raw_bytes && !st.config.taskbar.hide_kbytes;
        tc.hide_kbytes = st.config.taskbar.hide_kbytes;
    }
    let (lock, cvar) = &*st.shared_graph;
    if let Ok(mut g) = lock.lock() {
        g.unit_mode = st.config.unit_mode;
        g.dirty = true;
        cvar.notify_one();
    }
    st.ipc.publish(&st.config);
}

fn apply_incoming_config_without_publish(win: &DashboardWindow, st: &mut DashState, new_cfg: AppConfig) {
    st.config = new_cfg;
    if let Ok(mut tc) = st.shared_telemetry.lock() {
        tc.adapter_filter = st.config.adapter_filter.clone();
        tc.refresh_interval_ms = st.config.refresh_interval_ms;
        tc.unit_mode = st.config.unit_mode;
        tc.decimals = st.config.decimal_precision;
        tc.idle_lt_01 = st.config.show_idle_lt_point_one;
        tc.hide_kbps = st.config.taskbar.hide_kbps;
        tc.show_raw_bytes = st.config.taskbar.show_raw_bytes && !st.config.taskbar.hide_kbytes;
        tc.hide_kbytes = st.config.taskbar.hide_kbytes;
    }
    let lang = Language::from_id(&st.config.language);
    apply_l10n(win, lang);
    sync_fonts_languages_and_settings_ui(win, st);
    sync_theme_tokens_and_vibrancy(win, st);
    sync_appearance_ui(win, st);
}

fn sync_live_apps_timer_state(win: &DashboardWindow, st: &DashState) {
    let active = win.global::<AppState>().get_active_tab().as_str() == "usage"
        && st.usage_tracker_mode == "live_apps";
    if active {
        if !st.live_apps_timer.running() {
            let _ = thread::Builder::new()
                .name("ipc-live-watch-on".to_string())
                .spawn(|| {
                    let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::SetLiveAppsWatch(true));
                });
            let weak = win.as_weak();
            st.live_apps_timer
                .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                    if let Some(w) = weak.upgrade() {
                        with_ui_state(|st_rc| {
                            let st = st_rc.borrow();
                            if w.global::<AppState>().get_active_tab().as_str() == "usage"
                                && st.usage_tracker_mode == "live_apps"
                            {
                                sync_bar_runtime_status_ui(&w, &st);
                            }
                        });
                    }
                });
        }
    } else if st.live_apps_timer.running() {
        st.live_apps_timer.stop();
        let _ = thread::Builder::new()
            .name("ipc-live-watch-off".to_string())
            .spawn(|| {
                let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::SetLiveAppsWatch(false));
            });
    }
}

pub fn run_dashboard(initial_tab: &str) -> Result<(), String> {
    let initial_tab = normalize_tab(initial_tab).to_string();
    let instance_guard = SingleInstanceGuard::acquire(DASHBOARD_MUTEX_NAME)?;
    if instance_guard.is_already_running() {
        let _ = send_show_tab_to_dashboard(&initial_tab);
        return Ok(());
    }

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
    if std::env::var("NETSPEED_GPU").as_deref() != Ok("1") {
        let _ = slint::BackendSelector::new()
            .renderer_name("skia-software".to_string())
            .select();
    }
    let available_fonts = enumerate_installed_fonts();
    let adapters = enumerate_adapters();
    let today = Local::now().date_naive();

    let win = DashboardWindow::new().map_err(|e| format!("Failed to load DashboardWindow: {e}"))?;
    win.global::<AppState>()
        .set_active_tab(SharedString::from(initial_tab.as_str()));

    let stop_flag = Arc::new(AtomicBool::new(false));
    let shared_telemetry = Arc::new(Mutex::new(TelemetryConfig {
        adapter_filter: config.adapter_filter.clone(),
        refresh_interval_ms: config.refresh_interval_ms,
        unit_mode: config.unit_mode,
        decimals: config.decimal_precision,
        idle_lt_01: config.show_idle_lt_point_one,
        hide_kbps: config.taskbar.hide_kbps,
        show_raw_bytes: config.taskbar.show_raw_bytes && !config.taskbar.hide_kbytes,
        hide_kbytes: config.taskbar.hide_kbytes,
    }));

    let theme_init = config.resolve_theme();
    let retention_secs = (config.live_retention_minutes.max(60).clamp(60, 180) as usize) * 60;
    let (seed_rx, seed_tx) = LiveHistoryDb::open_default()
        .map(|db| {
            let now_ts = Local::now().timestamp();
            let raw = db.load_recent_at(now_ts, retention_secs as i64);
            LiveHistoryDb::build_dense_series(&raw, now_ts, retention_secs)
        })
        .unwrap_or_else(|_| (VecDeque::from(vec![0.0; 60]), VecDeque::from(vec![0.0; 60])));

    let shared_graph = Arc::new((
        Mutex::new(LiveGraphShared {
            rx_hist: seed_rx,
            tx_hist: seed_tx,
            hover_norm: None,
            range: LiveGraphRange::Last60s,
            unit_mode: config.unit_mode,
            theme: theme_init,
            language: Language::from_id(&config.language),
            dirty: true,
            stop: false,
        }),
        Condvar::new(),
    ));

    let st_rc = Rc::new(RefCell::new(DashState {
        config,
        available_fonts,
        adapters,
        latest_sample: SpeedSample::default(),
        peak_rx: 0.0,
        peak_tx: 0.0,
        editing_light_palette: false,
        last_applied_style: None,
        last_sys_light: ThemePreset::is_windows_apps_light(),
        elevated_task_info: ElevatedTaskInfo::default(),
        net_db: NetworkUsageDb::open_default().ok(),
        apps_db: AppsUsageDb::open_default().ok(),
        win_db: WindowsUsageDb::open_default().ok(),
        usage_period_nav: None,
        prev_tab: initial_tab.clone(),
        usage_tracker_mode: "app".to_string(),
        usage_win_window: WindowsWindow::SevenDays,
        usage_app_tf: AppTimeframe::Month,
        usage_app_anchor: today,
        usage_selected_ssid: None,
        usage_view: UsageViewResult::default(),
        usage_selected_bucket_idx: -1,
        usage_selected_bucket_label: String::new(),
        usage_selected_bucket_profiles: None,
        usage_app_rows: Vec::new(),
        usage_app_notice: String::new(),
        usage_sync_in_flight: false,
        show_idle_live_apps: false,
        icon_cache: IconBitmapCache::default(),
        toast_timer: Timer::default(),
        backdrop_timer: Timer::default(),
        usage_auto_timer: Timer::default(),
        live_apps_timer: Timer::default(),
        latest_release: None,
        st_cancel: None,
        st_run_id: Arc::new(AtomicU64::new(0)),
        st_running: false,
        st_live_mbps: 0.0,
        st_progress: 0.0,
        st_is_upload: false,
        st_phase_accent: RgbaColor::new(0, 0, 0, 0),
        st_waveform: Vec::new(),
        ipc: IpcDispatcher::start(),
        stop_flag: Arc::clone(&stop_flag),
        shared_telemetry: Arc::clone(&shared_telemetry),
        shared_graph: Arc::clone(&shared_graph),
        graph_worker: GraphWorkerHandle::new(Arc::clone(&shared_graph)),
    }));
    UI_DASH_STATE.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&st_rc)));

    // Initial UI population (zero blocking OS/SRUM queries on UI thread)
    {
        let mut st = st_rc.borrow_mut();
        let lang = Language::from_id(&st.config.language);
        apply_l10n(&win, lang);
        sync_fonts_languages_and_settings_ui(&win, &st);
        sync_theme_tokens_and_vibrancy(&win, &mut st);
        sync_appearance_ui(&win, &mut st);
        query_active_usage_from_db(&mut st);
        sync_usage_chart_visuals(&win, &st);
        let theme = st.config.resolve_theme();
        let zeros = [0.0f64; 12];
        let app = win.global::<AppState>();
        app.set_is_msstore_build(updater::is_msstore_build());
        app.set_cp_checker_img(render_alpha_checkerboard(240, 14));
        app.set_cp_tile_checker_img(render_alpha_checkerboard(24, 24));
        app.set_st_has_waveform(false);
        app.set_dl_sparkline_img(render_mini_sparkline(92, 26, &zeros, theme.download_color));
        app.set_ul_sparkline_img(render_mini_sparkline(92, 26, &zeros, theme.upload_color));
        if initial_tab == "overview" {
            let stop_ref = Arc::clone(&st.stop_flag);
            st.graph_worker.ensure_started(&win, &stop_ref);
        }
        sync_speedtest_visuals_on_enter(&win, &mut st);
    }
    spawn_elevated_task_probe(&win);

    // Ensure the lightweight taskbar/floating widget is running when the user opens NetSpeedDash
    // (especially on first Microsoft Store / Portable launch, where no post-install hook ran).
    {
        let weak = win.as_weak();
        let _ = thread::Builder::new()
            .name("auto-launch-widget".to_string())
            .spawn(move || {
                if !is_bar_running() {
                    if let Ok(exe) = std::env::current_exe() {
                        if launch_bar_widget_smart(&exe).is_ok() {
                            thread::sleep(Duration::from_millis(350));
                        }
                    }
                    let bar_up = is_bar_running();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            w.global::<AppState>().set_bar_running(bar_up);
                        }
                    });
                }
            });
    }

    // Deterministic DWM backdrop bootstrap:
    // winit creates the native HWND lazily inside `win.run()`. Poll at 16ms ONLY until the HWND
    // exists (typically tick #1), immediately apply frameless styles + disable winit's legacy
    // DwmEnableBlurBehindWindow + center once, then run one final verification pass ~112ms later
    // (after Windows completes initial ShowWindow composition) and stop the timer permanently.
    {
        use std::cell::Cell;
        let weak = win.as_weak();
        let phase = Rc::new(Cell::new(0u8)); // 0 = wait HWND, 1 = verify countdown, 2 = done
        let ticks = Rc::new(Cell::new(0u16));
        let st_borrow = st_rc.borrow();
        st_borrow.backdrop_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(16),
            move || {
                let Some(w) = weak.upgrade() else {
                    return;
                };
                with_ui_state(|st_rc| {
                    let mut st = st_rc.borrow_mut();
                    let cur_phase = phase.get();
                    if cur_phase == 0 {
                        let theme = st.config.resolve_theme();
                        if apply_window_style(w.window(), st.config.backdrop_mode, &theme) {
                            st.last_applied_style = Some((st.config.backdrop_mode, theme.is_dark));
                            center_window_on_work_area(w.window());
                            phase.set(1);
                            ticks.set(0);
                        } else {
                            let n = ticks.get().saturating_add(1);
                            ticks.set(n);
                            if n >= 60 {
                                phase.set(2);
                                st.backdrop_timer.stop();
                            }
                        }
                    } else if cur_phase == 1 {
                        let n = ticks.get().saturating_add(1);
                        ticks.set(n);
                        if n >= 7 {
                            let theme = st.config.resolve_theme();
                            let _ = apply_window_style(w.window(), st.config.backdrop_mode, &theme);
                            st.last_applied_style = Some((st.config.backdrop_mode, theme.is_dark));
                            phase.set(2);
                            st.backdrop_timer.stop();
                        }
                    } else {
                        st.backdrop_timer.stop();
                    }
                });
            },
        );
    }

    // 5-second lightweight local WAL SQLite + live ETW active-apps auto-refresh timer
    {
        let weak = win.as_weak();
        let st_borrow = st_rc.borrow();
        st_borrow.usage_auto_timer.start(
            TimerMode::Repeated,
            Duration::from_secs(5),
            move || {
                if let Some(w) = weak.upgrade() {
                    with_ui_state(|st_rc| {
                        let tab = w.global::<AppState>().get_active_tab().to_string();
                        let mut st = st_rc.borrow_mut();
                        if st.config.theme_mode == "system" {
                            let cur_sys = ThemePreset::is_windows_apps_light();
                            if cur_sys != st.last_sys_light {
                                st.last_sys_light = cur_sys;
                                st.config.set_theme_mode("system");
                                sync_theme_tokens_and_vibrancy(&w, &mut st);
                                sync_appearance_ui(&w, &mut st);
                                push_telemetry_config(&st);
                            }
                        }
                        if tab == "overview" {
                            sync_today_total_card(&w, &st);
                            w.global::<AppState>().set_bar_running(is_bar_running());
                        } else if tab == "usage" {
                            sync_bar_runtime_status_ui(&w, &st);
                            let live_view = (st.usage_tracker_mode == "app"
                                && st.usage_app_tf == AppTimeframe::Day)
                                || (st.usage_tracker_mode == "windows"
                                    && st.usage_win_window == WindowsWindow::Today);
                            if live_view {
                                query_active_usage_from_db(&mut st);
                                sync_usage_chart_visuals(&w, &st);
                            }
                        } else if tab == "system" {
                            sync_bar_runtime_status_ui(&w, &st);
                        } else {
                            w.global::<AppState>().set_bar_running(is_bar_running());
                        }
                    });
                }
            },
        );
    }

    // Trigger immediate background SRUM sync + dashboard-open update check (never in --bar)
    spawn_usage_refresh(&win, &st_rc, true);
    {
        let (should_check, lang) = {
            let st = st_rc.borrow();
            (
                !updater::is_msstore_build() && st.config.auto_check_updates,
                Language::from_id(&st.config.language),
            )
        };
        if should_check {
            spawn_update_check(&win, false, lang);
        }
    }

    // Named-pipe ShowTab & bidirectional config-sync server (`--bar` -> `--dashboard`)
    let weak_for_pipe = win.as_weak();
    let mut pipe_server = PipeServer::start(DASHBOARD_PIPE_NAME, move |msg| match msg {
        IpcMessage::ShowTab { tab } => {
            let norm = normalize_tab(&tab).to_string();
            let weak = weak_for_pipe.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.global::<AppState>().set_active_tab(SharedString::from(norm.as_str()));
                    focus_window(w.window());
                    with_ui_state(|st_rc| {
                        w.global::<AppState>().set_bar_running(is_bar_running());
                        {
                            let mut st = st_rc.borrow_mut();
                            on_before_tab_change(&w, &norm, &mut st);
                            sync_live_apps_timer_state(&w, &st);
                            if norm == "overview" {
                                let stop_ref = Arc::clone(&st.stop_flag);
                                st.graph_worker.ensure_started(&w, &stop_ref);
                                sync_today_total_card(&w, &st);
                            } else {
                                st.graph_worker.stop_and_join(Some(&w));
                            }
                            if norm == "speedtest" {
                                sync_speedtest_visuals_on_enter(&w, &mut st);
                            }
                        }
                        if norm == "usage" {
                            spawn_usage_refresh(&w, st_rc, false);
                        } else if norm == "system" {
                            spawn_elevated_task_probe(&w);
                        }
                    });
                }
            });
        }
        IpcMessage::ConfigUpdated(new_cfg) => {
            let weak = weak_for_pipe.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    with_ui_state(|st_rc| {
                        let mut st = st_rc.borrow_mut();
                        apply_incoming_config_without_publish(&w, &mut st, *new_cfg);
                    });
                }
            });
        }
        IpcMessage::ReloadConfigFromDisk => {
            let weak = weak_for_pipe.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    with_ui_state(|st_rc| {
                        let mut st = st_rc.borrow_mut();
                        let loaded = AppConfig::load_or_default();
                        apply_incoming_config_without_publish(&w, &mut st, loaded);
                    });
                    spawn_elevated_task_probe(&w);
                }
            });
        }
        IpcMessage::ShutdownBar
        | IpcMessage::Ping
        | IpcMessage::WakeBar
        | IpcMessage::StartEtw
        | IpcMessage::StopEtw
        | IpcMessage::FlushNow
        | IpcMessage::SetLiveAppsWatch(_) => {}
    });

    // Dedicated background Ping worker (4s cadence, never blocks speed sampling)
    let weak_for_ping = win.as_weak();
    let stop_for_ping = Arc::clone(&stop_flag);
    let ping_handle = thread::Builder::new()
        .name("dashboard-ping-worker".to_string())
        .spawn(move || {
            while !stop_for_ping.load(Ordering::Acquire) {
                let ping = measure_ping_ms();
                let txt = ping
                    .map(|ms| format!("{ms:.1} ms"))
                    .unwrap_or_else(|| "— ms".to_string());
                let weak = weak_for_ping.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.global::<AppState>().set_ping_text(SharedString::from(txt));
                    }
                });
                for _ in 0..40 {
                    if stop_for_ping.load(Ordering::Acquire) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .ok();

    // Background telemetry sampler worker (GetIfTable2 + WinRT active Wi-Fi snapshot)
    let weak_for_telem = win.as_weak();
    let stop_for_telem = Arc::clone(&stop_flag);
    let telem_cfg_worker = Arc::clone(&shared_telemetry);
    let telem_graph_worker = Arc::clone(&shared_graph);
    let telem_handle = thread::Builder::new()
        .name("dashboard-telemetry".to_string())
        .spawn(move || {
            let mut monitor = SpeedMonitor::new();
            let mut wifi_tick = 0u32;
            let mut wifi_cache = (None::<String>, 0u8, 0.0f64);

            while !stop_for_telem.load(Ordering::Acquire) {
                let (
                    filter,
                    interval_ms,
                    unit_mode,
                    decimals,
                    idle_lt_01,
                    hide_kbps,
                    show_raw_bytes,
                    hide_kbytes,
                ) = {
                    let g = telem_cfg_worker.lock().unwrap();
                    (
                        g.adapter_filter.clone(),
                        g.refresh_interval_ms.clamp(250, 5000),
                        g.unit_mode,
                        g.decimals,
                        g.idle_lt_01,
                        g.hide_kbps,
                        g.show_raw_bytes,
                        g.hide_kbytes,
                    )
                };

                let sample = monitor.sample(&filter);
                if wifi_tick % 3 == 0 {
                    wifi_cache = get_active_wifi_snapshot();
                }
                wifi_tick = wifi_tick.wrapping_add(1);

                let (spark_rx, spark_tx) = {
                    let (lock, cvar) = &*telem_graph_worker;
                    if let Ok(mut g) = lock.lock() {
                        while g.rx_hist.len() >= 10_800 {
                            g.rx_hist.pop_front();
                        }
                        while g.tx_hist.len() >= 10_800 {
                            g.tx_hist.pop_front();
                        }
                        g.rx_hist.push_back(sample.rx_bytes_per_sec);
                        g.tx_hist.push_back(sample.tx_bytes_per_sec);
                        g.unit_mode = unit_mode;
                        g.dirty = true;
                        let r_tail: Vec<f64> = g
                            .rx_hist
                            .iter()
                            .rev()
                            .take(24)
                            .copied()
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        let t_tail: Vec<f64> = g
                            .tx_hist
                            .iter()
                            .rev()
                            .take(24)
                            .copied()
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        cvar.notify_one();
                        (r_tail, t_tail)
                    } else {
                        (Vec::new(), Vec::new())
                    }
                };

                let fmt_opts = SpeedFormatOptions {
                    mode: unit_mode,
                    decimals,
                    show_idle_lt_point_one: idle_lt_01,
                    hide_kbps,
                    show_raw_bytes,
                    hide_kbytes,
                    short_unit_labels: false,
                    hide_unit_suffix: false,
                };
                let rx_f = format_speed_with_options(sample.rx_bytes_per_sec, fmt_opts);
                let tx_f = format_speed_with_options(sample.tx_bytes_per_sec, fmt_opts);
                let (ssid_opt, sig_bars, wlan_mbps) = wifi_cache.clone();
                let link_mbps = if sample.active_link_speed_mbps >= 1.0 {
                    sample.active_link_speed_mbps
                } else {
                    wlan_mbps
                };
                let effectively_connected = sample.has_active_network
                    || ssid_opt.is_some()
                    || link_mbps >= 1.0;
                let mut sample = sample;
                if effectively_connected {
                    sample.has_active_network = true;
                    sample.adapter_status = "Connected".to_string();
                    if sample.local_ipv4.is_empty() || sample.local_ipv4 == "—" {
                        if let Some(ip) = get_local_ipv4_map().into_values().next() {
                            sample.local_ipv4 = ip;
                        }
                    }
                }

                let weak = weak_for_telem.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        with_ui_state(|st_rc| {
                            let mut st = st_rc.borrow_mut();
                            st.peak_rx = st.peak_rx.max(sample.rx_bytes_per_sec);
                            st.peak_tx = st.peak_tx.max(sample.tx_bytes_per_sec);
                            let peak_rx_f = format_speed_with_options(st.peak_rx, fmt_opts);
                            let peak_tx_f = format_speed_with_options(st.peak_tx, fmt_opts);

                            let s = strings_for(Language::from_id(&st.config.language));
                            let app = w.global::<AppState>();
                            app.set_live_dl_value(SharedString::from(rx_f.value.as_str()));
                            app.set_live_dl_unit(SharedString::from(rx_f.unit.as_str()));
                            app.set_live_ul_value(SharedString::from(tx_f.value.as_str()));
                            app.set_live_ul_unit(SharedString::from(tx_f.unit.as_str()));
                            app.set_peak_dl_text(SharedString::from(format!(
                                "{}: {}",
                                s.peak,
                                peak_rx_f.compact()
                            )));
                            app.set_peak_ul_text(SharedString::from(format!(
                                "{}: {}",
                                s.peak,
                                peak_tx_f.compact()
                            )));

                            if app.get_active_tab().as_str() == "overview" {
                                let theme = st.config.resolve_theme();
                                app.set_dl_sparkline_img(render_mini_sparkline(
                                    92,
                                    26,
                                    &spark_rx,
                                    theme.download_color,
                                ));
                                app.set_ul_sparkline_img(render_mini_sparkline(
                                    92,
                                    26,
                                    &spark_tx,
                                    theme.upload_color,
                                ));
                            }

                            app.set_adapter_name(SharedString::from(
                                sample.active_adapter_name.as_str(),
                            ));
                            app.set_wifi_ssid(SharedString::from(
                                ssid_opt.as_deref().unwrap_or("—"),
                            ));
                            app.set_wifi_signal(sig_bars as i32);
                            app.set_link_speed_text(SharedString::from(if link_mbps >= 1.0 {
                                format!("{link_mbps:.0} Mbps")
                            } else {
                                "—".to_string()
                            }));
                            app.set_local_ip_text(SharedString::from(sample.local_ipv4.as_str()));
                            let status_lbl = if sample.adapter_status == "Connected" {
                                s.status_connected
                            } else {
                                s.status_disconnected
                            };
                            app.set_adapter_status_text(SharedString::from(status_lbl));
                            st.latest_sample = sample;
                        });
                    }
                });

                let mut slept = 0u64;
                while slept < interval_ms && !stop_for_telem.load(Ordering::Acquire) {
                    let step = 80.min(interval_ms - slept);
                    thread::sleep(Duration::from_millis(step));
                    slept += step;
                }
            }
        })
        .ok();

    // Wire all UI Actions
    let actions = win.global::<Actions>();

    // Window caption & navigation
    {
        let weak = win.as_weak();
        actions.on_drag_window(move || {
            if let Some(w) = weak.upgrade() {
                drag_window(w.window());
            }
        });
    }
    {
        let weak = win.as_weak();
        actions.on_minimize_window(move || {
            if let Some(w) = weak.upgrade() {
                minimize_window(w.window());
            }
        });
    }
    {
        let weak = win.as_weak();
        actions.on_toggle_maximize(move || {
            if let Some(w) = weak.upgrade() {
                let max = toggle_maximize_window(w.window());
                w.global::<AppState>().set_is_maximized(max);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        let stop = Arc::clone(&stop_flag);
        actions.on_close_window(move || {
            stop.store(true, Ordering::Release);
            let mut st = st_rc.borrow_mut();
            if let Some(cancel) = st.st_cancel.take() {
                cancel.store(true, Ordering::Release);
            }
            st.graph_worker.stop_and_join(None);
            st.ipc.stop();
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
            let _ = slint::quit_event_loop();
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        let stop = Arc::clone(&stop_flag);
        win.window().on_close_requested(move || {
            stop.store(true, Ordering::Release);
            let mut st = st_rc.borrow_mut();
            if let Some(cancel) = st.st_cancel.take() {
                cancel.store(true, Ordering::Release);
            }
            st.graph_worker.stop_and_join(None);
            st.ipc.stop();
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
            let _ = slint::quit_event_loop();
            CloseRequestResponse::HideWindow
        });
    }

    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_tab(move |tab| {
            let norm = normalize_tab(tab.as_str());
            if let Some(w) = weak.upgrade() {
                w.global::<AppState>().set_active_tab(SharedString::from(norm));
                w.global::<AppState>().set_bar_running(is_bar_running());
                {
                    let mut st = st_rc.borrow_mut();
                    on_before_tab_change(&w, norm, &mut st);
                    sync_live_apps_timer_state(&w, &st);
                    if norm == "overview" {
                        let stop_ref = Arc::clone(&st.stop_flag);
                        st.graph_worker.ensure_started(&w, &stop_ref);
                        sync_today_total_card(&w, &st);
                    } else {
                        st.graph_worker.stop_and_join(Some(&w));
                    }
                    if norm == "speedtest" {
                        sync_speedtest_visuals_on_enter(&w, &mut st);
                    }
                }
                if norm == "usage" {
                    spawn_usage_refresh(&w, &st_rc, false);
                } else if norm == "system" {
                    spawn_elevated_task_probe(&w);
                }
            }
        });
    }

    {
        let hover_graph = Arc::clone(&shared_graph);
        actions.on_hover_spline_xy(move |nx, ny| {
            let (lock, cvar) = &*hover_graph;
            if let Ok(mut g) = lock.lock() {
                g.hover_norm = if nx >= 0.0 && ny >= 0.0 {
                    Some((nx, ny))
                } else {
                    None
                };
                g.dirty = true;
                cvar.notify_one();
            }
        });
    }
    {
        let st_rc = Rc::clone(&st_rc);
        let range_graph = Arc::clone(&shared_graph);
        actions.on_select_live_graph_range(move |idx| {
            let custom_mins = st_rc.borrow().config.custom_live_minutes;
            let (lock, cvar) = &*range_graph;
            if let Ok(mut g) = lock.lock() {
                g.range = LiveGraphRange::from_idx(idx, custom_mins);
                g.dirty = true;
                cvar.notify_one();
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        let range_graph = Arc::clone(&shared_graph);
        actions.on_apply_live_custom_minutes(move |raw_txt| {
            if let Some(w) = weak.upgrade() {
                let parsed = raw_txt.trim().parse::<u32>().unwrap_or(15).clamp(1, 180);
                let mut st = st_rc.borrow_mut();
                st.config.custom_live_minutes = parsed;
                st.config.live_retention_minutes = 60.max(parsed).clamp(60, 180);
                let app = w.global::<AppState>();
                app.set_live_custom_minutes_text(SharedString::from(parsed.to_string()));
                app.set_live_graph_range_idx(4);
                {
                    let (lock, cvar) = &*range_graph;
                    if let Ok(mut g) = lock.lock() {
                        g.range = LiveGraphRange::Custom(parsed);
                        g.dirty = true;
                        cvar.notify_one();
                    }
                }
                push_telemetry_config(&st);
            }
        });
    }

    // Dual Data Usage Tracker + Live Active Apps callbacks
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_tracker_mode(move |mode| {
            if let Some(w) = weak.upgrade() {
                {
                    let mut st = st_rc.borrow_mut();
                    st.usage_tracker_mode = match mode.as_str() {
                        "windows" => "windows".to_string(),
                        "live_apps" if !updater::is_msstore_build() => "live_apps".to_string(),
                        _ => "app".to_string(),
                    };
                    st.usage_selected_bucket_idx = -1;
                    // Reset Wi-Fi filter across tracker tabs so App Tracker selections never carry blank filters into Windows Tracker.
                    st.usage_selected_ssid = None;
                    sync_live_apps_timer_state(&w, &st);
                }
                if st_rc.borrow().usage_tracker_mode == "live_apps" {
                    let st = st_rc.borrow();
                    w.global::<AppState>()
                        .set_usage_tracker_mode(SharedString::from("live_apps"));
                    sync_bar_runtime_status_ui(&w, &st);
                } else {
                    spawn_usage_refresh(&w, &st_rc, false);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_show_idle_live_apps(move |show| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.show_idle_live_apps = show;
                sync_bar_runtime_status_ui(&w, &st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_windows_window(move |win_id| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.usage_win_window = match win_id.as_str() {
                    "today" => WindowsWindow::Today,
                    "30d" => WindowsWindow::ThirtyDays,
                    _ => WindowsWindow::SevenDays,
                };
                st.usage_selected_bucket_idx = -1;
                query_active_usage_from_db(&mut st);
                sync_usage_chart_visuals(&w, &st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_app_timeframe(move |tf_id| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.usage_app_tf = AppTimeframe::from_id(tf_id.as_str());
                st.usage_app_anchor = Local::now().date_naive();
                st.usage_selected_bucket_idx = -1;
                // Always default to All Networks when switching between Day / Week / Month / Year
                st.usage_selected_ssid = None;
                query_active_usage_from_db(&mut st);
                sync_usage_chart_visuals(&w, &st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_step_period(move |delta| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if let Some(db) = st.net_db.as_ref() {
                    let installed = db.installed_date();
                    let today = Local::now().date_naive();
                    st.usage_app_anchor = if delta < 0 {
                        step_prev_anchor(st.usage_app_tf, st.usage_app_anchor, installed, today)
                    } else {
                        step_next_anchor(st.usage_app_tf, st.usage_app_anchor, installed, today)
                    };
                }
                st.usage_selected_bucket_idx = -1;
                query_active_usage_from_db(&mut st);
                sync_usage_chart_visuals(&w, &st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_wifi_ssid(move |ssid| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                let clean = ssid.trim().to_string();
                let toggling_off = st
                    .usage_selected_ssid
                    .as_deref()
                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&clean));
                st.usage_selected_ssid = if clean.is_empty() || toggling_off {
                    None
                } else {
                    Some(clean)
                };
                query_active_usage_from_db(&mut st);
                sync_usage_chart_visuals(&w, &st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_click_usage_bar(move |norm_x| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                let n = st.usage_view.buckets.len();
                let plot = PlotRect::for_usage_chart(
                    PlotRect::USAGE_CANVAS_W,
                    PlotRect::USAGE_CANVAS_H,
                );
                let hit = plot.hit_test_bar_norm(norm_x, PlotRect::USAGE_CANVAS_W as f32, n);
                let has_data = hit.is_some_and(|i| {
                    st.usage_view
                        .buckets
                        .get(i)
                        .is_some_and(|b| b.bytes_received.saturating_add(b.bytes_sent) > 0)
                });
                if !has_data {
                    if st.usage_selected_bucket_idx != -1 {
                        st.usage_selected_bucket_idx = -1;
                        refresh_selected_bucket_apps(&mut st);
                        sync_usage_chart_visuals(&w, &st);
                    }
                    return;
                }
                let clicked = hit.unwrap() as i32;
                if st.usage_selected_bucket_idx == clicked {
                    st.usage_selected_bucket_idx = -1;
                } else {
                    st.usage_selected_bucket_idx = clicked;
                }
                refresh_selected_bucket_apps(&mut st);
                sync_usage_chart_visuals(&w, &st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_double_click_usage_bar(move |norm_x| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if st.usage_tracker_mode != "app" || st.usage_app_tf == AppTimeframe::Day {
                    return;
                }
                let n = st.usage_view.buckets.len();
                let plot = PlotRect::for_usage_chart(
                    PlotRect::USAGE_CANVAS_W,
                    PlotRect::USAGE_CANVAS_H,
                );
                let Some(idx) = plot.hit_test_bar_norm(norm_x, PlotRect::USAGE_CANVAS_W as f32, n)
                else {
                    return;
                };
                let today = Local::now().date_naive();
                let installed = st
                    .net_db
                    .as_ref()
                    .map(|db| db.installed_date())
                    .unwrap_or(today);
                if let Some((next_tf, next_anchor)) =
                    drill_down_period(st.usage_app_tf, st.usage_app_anchor, idx, installed, today)
                {
                    st.usage_app_tf = next_tf;
                    st.usage_app_anchor = next_anchor;
                    st.usage_selected_bucket_idx = -1;
                    st.usage_selected_ssid = None;
                    query_active_usage_from_db(&mut st);
                    sync_usage_chart_visuals(&w, &st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_clear_usage_bar_selection(move || {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.usage_selected_bucket_idx = -1;
                refresh_selected_bucket_apps(&mut st);
                sync_usage_chart_visuals(&w, &st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_refresh_usage(move || {
            if let Some(w) = weak.upgrade() {
                spawn_usage_refresh(&w, &st_rc, true);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_export_csv(move || {
            let (title, view_clone, date_fmt, time_fmt) = {
                let st = st_rc.borrow();
                let title = if st.usage_tracker_mode == "app" {
                    format!(
                        "AppTracker-{}",
                        st.usage_selected_ssid.as_deref().unwrap_or("All")
                    )
                } else {
                    format!(
                        "WindowsTracker-{}-{}",
                        st.usage_win_window.id(),
                        st.usage_selected_ssid.as_deref().unwrap_or("All")
                    )
                };
                (
                    title,
                    st.usage_view.clone(),
                    st.config.date_format,
                    st.config.time_format,
                )
            };
            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("export-csv-dialog".to_string())
                .spawn(move || {
                    let chosen = rfd::FileDialog::new()
                        .set_title("Export NetSpeedDash Usage CSV")
                        .set_file_name(format!("netspeed-usage-{}.csv", Local::now().format("%Y%m%d")))
                        .add_filter("CSV", &["csv"])
                        .save_file();
                    if let Some(path) = chosen {
                        let res =
                            export_usage_report_csv(&title, &view_clone, date_fmt, time_fmt, &path);
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = w_weak.upgrade() {
                                with_ui_state(|st_rc| {
                                    let st = st_rc.borrow();
                                    let lang = Language::from_id(&st.config.language);
                                    let s = strings_for(lang);
                                    let ex = extra_strings_for(lang);
                                    match res {
                                        Ok(()) => show_toast(&w, &st, s.toast_csv_exported),
                                        Err(e) => show_toast(
                                            &w,
                                            &st,
                                            &format!("{}: {e}", ex.csv_export_failed),
                                        ),
                                    }
                                });
                            }
                        });
                    }
                });
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_enable_app_tracker(move |enabled| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.enable_app_tracker = enabled;
                w.global::<AppState>().set_app_tracker_enabled(enabled);
                if !enabled && st.config.enable_per_app_tracker {
                    st.config.enable_per_app_tracker = false;
                    w.global::<AppState>().set_per_app_tracker_enabled(false);
                    let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::StopEtw);
                }
                push_telemetry_config(&st);
                query_active_usage_from_db(&mut st);
                sync_usage_chart_visuals(&w, &st);
                sync_bar_runtime_status_ui(&w, &st);
                let ex = extra_strings_for(Language::from_id(&st.config.language));
                show_toast(
                    &w,
                    &st,
                    if enabled {
                        ex.app_tracker_enabled
                    } else {
                        ex.app_tracker_paused
                    },
                );
            }
        });
    }

    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_enable_per_app_tracker(move |enabled| {
            if let Some(w) = weak.upgrade() {
                if !enabled {
                    let mut st = st_rc.borrow_mut();
                    st.config.enable_per_app_tracker = false;
                    w.global::<AppState>().set_per_app_tracker_enabled(false);
                    push_telemetry_config(&st);
                    let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::StopEtw);
                    refresh_selected_bucket_apps(&mut st);
                    sync_usage_chart_visuals(&w, &st);
                    sync_bar_runtime_status_ui(&w, &st);
                    let s = strings_for(Language::from_id(&st.config.language));
                    show_toast(&w, &st, s.toast_per_app_paused);
                    return;
                }

                #[cfg(feature = "msstore")]
                {
                    let mut st = st_rc.borrow_mut();
                    st.config.enable_per_app_tracker = false;
                    w.global::<AppState>().set_per_app_tracker_enabled(false);
                    let _ = st.config.save_atomic();
                    push_telemetry_config(&st);
                    let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::StopEtw);
                    sync_bar_runtime_status_ui(&w, &st);
                    return;
                }

                // Enabling ON: check if bar is already elevated, task is ready, or UAC setup is needed.
                #[cfg(not(feature = "msstore"))]
                {
                    let (task_ready, bar_already_elevated, prev_app_tracker) = {
                        let mut st = st_rc.borrow_mut();
                        let prev_app = st.config.enable_app_tracker;
                        st.config.enable_app_tracker = true;
                        st.config.enable_per_app_tracker = true;
                        w.global::<AppState>().set_app_tracker_enabled(true);
                        w.global::<AppState>().set_per_app_tracker_enabled(true);
                        let info = query_elevated_task_info();
                        st.elevated_task_info = info.clone();
                        let bar_up = is_bar_running();
                        let now_ts = Local::now().timestamp();
                        let bar_elev = bar_up
                            && BarRuntimeStatus::read_latest()
                                .filter(|s| (now_ts - s.updated_at_ts).abs() <= 30)
                                .is_some_and(|s| s.is_elevated);
                        (
                            info.exists && info.is_highest_available && info.exe_matches_current,
                            bar_elev,
                            prev_app,
                        )
                    };

                    if bar_already_elevated {
                        let mut st = st_rc.borrow_mut();
                        push_telemetry_config(&st);
                        let _ = send_ipc_message(BAR_PIPE_NAME, &IpcMessage::StartEtw);
                        refresh_selected_bucket_apps(&mut st);
                        sync_usage_chart_visuals(&w, &st);
                        sync_bar_runtime_status_ui(&w, &st);
                        let s = strings_for(Language::from_id(&st.config.language));
                        show_toast(&w, &st, s.toast_per_app_active);
                        return;
                    }

                    {
                        let st = st_rc.borrow();
                        let _ = st.config.save_atomic();
                        push_telemetry_config(&st);
                        sync_bar_runtime_status_ui(&w, &st);
                    }

                    let w_weak = weak.clone();
                    let Ok(exe) = std::env::current_exe() else {
                        return;
                    };
                    let before_ts = Local::now().timestamp();
                    let _ = thread::Builder::new()
                        .name("toggle-per-app-etw".to_string())
                        .spawn(move || {
                            let final_res: Result<(ElevatedTaskInfo, String), String> = if task_ready {
                                match run_restart_elevated_bar() {
                                    Ok(msg) => Ok((query_elevated_task_info(), msg)),
                                    Err(_) => {
                                        // Fallback to UAC task setup if restart reported stale/denied
                                        trigger_setup_elevated_task_uac(&exe).and_then(|_| {
                                            let deadline = Instant::now() + Duration::from_secs(12);
                                            let mut latest: Option<ElevatedSetupResult> = None;
                                            while Instant::now() < deadline {
                                                thread::sleep(Duration::from_millis(300));
                                                if let Some(r) = ElevatedSetupResult::read_latest() {
                                                    if r.updated_at_ts >= before_ts {
                                                        latest = Some(r);
                                                        break;
                                                    }
                                                }
                                            }
                                            let info = query_elevated_task_info();
                                            match latest {
                                                Some(r) if r.success => Ok((info, r.message)),
                                                Some(r) => Err(r.message),
                                                None if info.exists => Ok((
                                                    info,
                                                    "Per-app tracking active".to_string(),
                                                )),
                                                None => Err("UAC setup timed out or cancelled".to_string()),
                                            }
                                        })
                                    }
                                }
                            } else {
                                trigger_setup_elevated_task_uac(&exe).and_then(|_| {
                                    let deadline = Instant::now() + Duration::from_secs(12);
                                    let mut latest: Option<ElevatedSetupResult> = None;
                                    while Instant::now() < deadline {
                                        thread::sleep(Duration::from_millis(300));
                                        if let Some(r) = ElevatedSetupResult::read_latest() {
                                            if r.updated_at_ts >= before_ts {
                                                latest = Some(r);
                                                break;
                                            }
                                        }
                                    }
                                    let info = query_elevated_task_info();
                                    match latest {
                                        Some(r) if r.success => Ok((info, r.message)),
                                        Some(r) => Err(r.message),
                                        None if info.exists => {
                                            Ok((info, "Per-app tracking active".to_string()))
                                        }
                                        None => Err("Elevated setup was cancelled".to_string()),
                                    }
                                })
                            };

                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = w_weak.upgrade() {
                                    with_ui_state(|st_rc| {
                                        let mut st = st_rc.borrow_mut();
                                        match final_res {
                                            Ok((info, msg)) => {
                                                st.config = AppConfig::load_or_default();
                                                st.config.enable_per_app_tracker = true;
                                                st.elevated_task_info = info;
                                                sync_fonts_languages_and_settings_ui(&w, &st);
                                                refresh_selected_bucket_apps(&mut st);
                                                sync_usage_chart_visuals(&w, &st);
                                                show_toast(&w, &st, &msg);
                                            }
                                            Err(e) => {
                                                st.config.enable_per_app_tracker = false;
                                                st.config.enable_app_tracker = prev_app_tracker;
                                                let _ = st.config.save_atomic();
                                                st.elevated_task_info = query_elevated_task_info();
                                                push_telemetry_config(&st);
                                                let app = w.global::<AppState>();
                                                app.set_app_tracker_enabled(prev_app_tracker);
                                                app.set_per_app_tracker_enabled(false);
                                                refresh_selected_bucket_apps(&mut st);
                                                sync_usage_chart_visuals(&w, &st);
                                                sync_bar_runtime_status_ui(&w, &st);
                                                show_toast(&w, &st, &e);
                                            }
                                        }
                                    });
                                }
                            });
                        });
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        actions.on_enable_elevated_task(move || {
            if updater::is_msstore_build() {
                return;
            }
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            let before_ts = Local::now().timestamp();
            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("enable-elevated-task".to_string())
                .spawn(move || {
                    let trigger_res = trigger_setup_elevated_task_uac(&exe);
                    let final_res = match trigger_res {
                        Err(e) => Err(e),
                        Ok(()) => {
                            let deadline = Instant::now() + Duration::from_secs(12);
                            let mut latest: Option<ElevatedSetupResult> = None;
                            while Instant::now() < deadline {
                                thread::sleep(Duration::from_millis(350));
                                if let Some(r) = ElevatedSetupResult::read_latest() {
                                    if r.updated_at_ts >= before_ts {
                                        latest = Some(r);
                                        break;
                                    }
                                }
                            }
                            let info = query_elevated_task_info();
                            match latest {
                                Some(r) if r.success => Ok((info, r.message)),
                                Some(r) => Err(r.message),
                                None if info.exists => Ok((
                                    info,
                                    "Elevated task active — real-time per-app ETW running"
                                        .to_string(),
                                )),
                                None => Err("Elevated setup timed out or was cancelled".to_string()),
                            }
                        }
                    };

                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = w_weak.upgrade() {
                            with_ui_state(|st_rc| {
                                let mut st = st_rc.borrow_mut();
                                st.config = AppConfig::load_or_default();
                                match final_res {
                                    Ok((info, msg)) => {
                                        st.elevated_task_info = info;
                                        sync_fonts_languages_and_settings_ui(&w, &st);
                                        refresh_selected_bucket_apps(&mut st);
                                        sync_usage_chart_visuals(&w, &st);
                                        show_toast(&w, &st, &msg);
                                    }
                                    Err(e) => {
                                        st.elevated_task_info = query_elevated_task_info();
                                        sync_bar_runtime_status_ui(&w, &st);
                                        show_toast(&w, &st, &e);
                                    }
                                }
                            });
                        }
                    });
                });
        });
    }
    {
        let weak = win.as_weak();
        actions.on_restart_elevated_bar(move || {
            if updater::is_msstore_build() {
                return;
            }
            let w_weak = weak.clone();
            let exe_opt = std::env::current_exe().ok();
            let before_ts = Local::now().timestamp();
            let _ = thread::Builder::new()
                .name("restart-elevated-bar".to_string())
                .spawn(move || {
                    let res = match run_restart_elevated_bar() {
                        Ok(msg) => Ok(msg),
                        Err(ref e) if e == "NEEDS_RE_REGISTER" => {
                            if let Some(ref exe) = exe_opt {
                                trigger_setup_elevated_task_uac(exe).and_then(|_| {
                                    let deadline = Instant::now() + Duration::from_secs(12);
                                    while Instant::now() < deadline {
                                        thread::sleep(Duration::from_millis(300));
                                        if let Some(r) = ElevatedSetupResult::read_latest() {
                                            if r.updated_at_ts >= before_ts {
                                                return if r.success {
                                                    Ok(r.message)
                                                } else {
                                                    Err(r.message)
                                                };
                                            }
                                        }
                                    }
                                    Ok("Elevated service updated and restarted".to_string())
                                })
                            } else {
                                Err("Unable to locate current executable path".to_string())
                            }
                        }
                        Err(e) => Err(e),
                    };
                    let info = query_elevated_task_info();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = w_weak.upgrade() {
                            with_ui_state(|st_rc| {
                                let mut st = st_rc.borrow_mut();
                                st.config = AppConfig::load_or_default();
                                st.elevated_task_info = info;
                                sync_fonts_languages_and_settings_ui(&w, &st);
                                refresh_selected_bucket_apps(&mut st);
                                sync_usage_chart_visuals(&w, &st);
                                match res {
                                    Ok(msg) => show_toast(&w, &st, &msg),
                                    Err(e) => show_toast(&w, &st, &e),
                                }
                            });
                        }
                    });
                });
        });
    }
    {
        let weak = win.as_weak();
        actions.on_remove_elevated_service(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<Actions>().invoke_disable_elevated_task();
            }
        });
    }
    {
        let weak = win.as_weak();
        actions.on_disable_elevated_task(move || {
            if updater::is_msstore_build() {
                return;
            }
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            let before_ts = Local::now().timestamp();
            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("disable-elevated-task".to_string())
                .spawn(move || {
                    let trigger_res = trigger_remove_elevated_task_uac(&exe);
                    let final_res = match trigger_res {
                        Err(e) => Err(e),
                        Ok(()) => {
                            let deadline = Instant::now() + Duration::from_secs(10);
                            let mut latest: Option<ElevatedSetupResult> = None;
                            while Instant::now() < deadline {
                                thread::sleep(Duration::from_millis(300));
                                if let Some(r) = ElevatedSetupResult::read_latest() {
                                    if r.updated_at_ts >= before_ts {
                                        latest = Some(r);
                                        break;
                                    }
                                }
                            }
                            let info = query_elevated_task_info();
                            match latest {
                                Some(r) if r.success => Ok((info, r.message)),
                                Some(r) => Err(r.message),
                                None if !info.exists => {
                                    Ok((info, "Elevated task removed".to_string()))
                                }
                                None => Err("Elevated task removal cancelled".to_string()),
                            }
                        }
                    };

                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = w_weak.upgrade() {
                            with_ui_state(|st_rc| {
                                let mut st = st_rc.borrow_mut();
                                st.config = AppConfig::load_or_default();
                                match final_res {
                                    Ok((info, msg)) => {
                                        st.elevated_task_info = info;
                                        sync_fonts_languages_and_settings_ui(&w, &st);
                                        refresh_selected_bucket_apps(&mut st);
                                        sync_usage_chart_visuals(&w, &st);
                                        show_toast(&w, &st, &msg);
                                    }
                                    Err(e) => {
                                        st.elevated_task_info = query_elevated_task_info();
                                        sync_bar_runtime_status_ui(&w, &st);
                                        show_toast(&w, &st, &e);
                                    }
                                }
                            });
                        }
                    });
                });
        });
    }

    // Speed Test callbacks
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_start_speed_test(move || {
            let (cancel, my_run_id, run_id_arc) = {
                let mut st = st_rc.borrow_mut();
                if st.st_running {
                    return;
                }
                if let Some(old_c) = st.st_cancel.take() {
                    old_c.store(true, Ordering::Release);
                }
                let next_id = st.st_run_id.fetch_add(1, Ordering::AcqRel) + 1;
                let flag = Arc::new(AtomicBool::new(false));
                st.st_cancel = Some(Arc::clone(&flag));
                st.st_running = true;
                st.st_live_mbps = 0.0;
                st.st_progress = 0.0;
                st.st_is_upload = false;
                st.st_waveform.clear();
                (flag, next_id, Arc::clone(&st.st_run_id))
            };

            if let Some(w) = weak.upgrade() {
                let app = w.global::<AppState>();
                app.set_st_running(true);
                app.set_st_phase(SharedString::from("ping"));
                app.set_st_live_mbps(SharedString::from("0.0"));
                app.set_st_progress(0.0);
                app.set_st_ping(SharedString::from("— ms"));
                app.set_st_jitter(SharedString::from("— ms"));
                app.set_st_download(SharedString::from("— Mbps"));
                app.set_st_upload(SharedString::from("— Mbps"));
                app.set_st_has_waveform(false);
                app.set_st_waveform_img(Image::default());
            }

            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("speedtest-runner".to_string())
                .spawn(move || {
                    run_speed_test(cancel, move |prog: SpeedTestProgress| {
                        if run_id_arc.load(Ordering::Acquire) != my_run_id {
                            return;
                        }
                        let w_weak_inner = w_weak.clone();
                        let run_check = Arc::clone(&run_id_arc);
                        let _ = slint::invoke_from_event_loop(move || {
                            if run_check.load(Ordering::Acquire) != my_run_id {
                                return;
                            }
                            let Some(w) = w_weak_inner.upgrade() else {
                                return;
                            };
                            with_ui_state(|st_rc| {
                                let mut st = st_rc.borrow_mut();
                                if st.st_run_id.load(Ordering::Acquire) != my_run_id {
                                    return;
                                }
                                let theme = st.config.resolve_theme();
                                let s = strings_for(Language::from_id(&st.config.language));
                                let app = w.global::<AppState>();

                                let is_ul = prog.phase == SpeedTestPhase::Upload;
                                let phase_lbl = match prog.phase {
                                    SpeedTestPhase::Idle => s.phase_idle,
                                    SpeedTestPhase::Ping => s.phase_ping,
                                    SpeedTestPhase::Download => s.phase_download,
                                    SpeedTestPhase::Upload => s.phase_upload,
                                    SpeedTestPhase::Done => s.phase_done,
                                    SpeedTestPhase::Error => prog
                                        .error_message
                                        .as_deref()
                                        .unwrap_or("Error"),
                                };
                                let accent = match prog.phase {
                                    SpeedTestPhase::Ping => theme.success_color,
                                    SpeedTestPhase::Download => theme.download_color,
                                    SpeedTestPhase::Upload => theme.upload_color,
                                    SpeedTestPhase::Done => theme.accent_primary,
                                    _ => theme.accent_secondary,
                                };

                                st.st_live_mbps = prog.live_mbps;
                                st.st_progress = prog.progress;
                                st.st_is_upload = is_ul;
                                st.st_phase_accent = accent;
                                st.st_waveform = prog.waveform.clone();

                                app.set_st_phase(SharedString::from(prog.phase.id()));
                                app.set_st_phase_label(SharedString::from(phase_lbl));
                                app.set_st_progress(prog.progress);
                                app.set_st_live_mbps(SharedString::from(format!(
                                    "{:.1}",
                                    prog.live_mbps
                                )));
                                app.set_st_server(SharedString::from(prog.server_info.as_str()));
                                app.set_st_gauge_img(render_speed_gauge(
                                    230,
                                    230,
                                    prog.live_mbps,
                                    prog.progress,
                                    accent,
                                    &theme,
                                ));
                                app.set_st_waveform_img(render_speedtest_waveform(
                                    440,
                                    44,
                                    &prog.waveform,
                                    is_ul,
                                    &theme,
                                ));
                                app.set_st_has_waveform(prog.waveform.len() >= 2);

                                if let Some(p) = prog.ping_ms {
                                    app.set_st_ping(SharedString::from(format!("{p:.0} ms")));
                                }
                                if let Some(j) = prog.jitter_ms {
                                    app.set_st_jitter(SharedString::from(format!("{j:.1} ms")));
                                }
                                if let Some(d) = prog.download_mbps {
                                    app.set_st_download(SharedString::from(format!("{d:.1} Mbps")));
                                }
                                if let Some(u) = prog.upload_mbps {
                                    app.set_st_upload(SharedString::from(format!("{u:.1} Mbps")));
                                }

                                match prog.phase {
                                    SpeedTestPhase::Done => {
                                        st.st_running = false;
                                        st.st_cancel = None;
                                        app.set_st_running(false);
                                        if let (Some(p), Some(j), Some(d), Some(u)) = (
                                            prog.ping_ms,
                                            prog.jitter_ms,
                                            prog.download_mbps,
                                            prog.upload_mbps,
                                        ) {
                                            if let Some(ref db) = st.net_db {
                                                let _ = db.save_speed_test(
                                                    p,
                                                    j,
                                                    d,
                                                    u,
                                                    &prog.server_info,
                                                );
                                            }
                                            load_speedtest_history_ui(&w, &st);
                                        }
                                        show_toast(&w, &st, s.toast_speedtest_complete);
                                    }
                                    SpeedTestPhase::Idle | SpeedTestPhase::Error => {
                                        st.st_running = false;
                                        st.st_cancel = None;
                                        app.set_st_running(false);
                                        if let Some(err) = prog.error_message {
                                            show_toast(&w, &st, &err);
                                        }
                                    }
                                    _ => {}
                                }
                            });
                        });
                    });
                });
        });
    }
    {
        let st_rc = Rc::clone(&st_rc);
        let weak = win.as_weak();
        actions.on_stop_speed_test(move || {
            let mut st = st_rc.borrow_mut();
            st.st_run_id.fetch_add(1, Ordering::AcqRel);
            if let Some(c) = st.st_cancel.take() {
                c.store(true, Ordering::Release);
            }
            st.st_running = false;
            if let Some(w) = weak.upgrade() {
                reset_speedtest_live_panel(&w, &mut st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_clear_speed_test_history(move || {
            let st = st_rc.borrow();
            if let Some(ref db) = st.net_db {
                let _ = db.clear_speed_tests();
            }
            if let Some(w) = weak.upgrade() {
                load_speedtest_history_ui(&w, &st);
                let s = strings_for(Language::from_id(&st.config.language));
                show_toast(&w, &st, s.toast_speedtest_cleared);
            }
        });
    }

    // Sidebar Widget Launch / Close Toggle (reliable cross-integrity IPC + smart elevated task launch)
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_toggle_bar_widget(move || {
            let currently_running = is_bar_running();
            let exe_opt = std::env::current_exe().ok();
            if let Some(w) = weak.upgrade() {
                w.global::<AppState>().set_bar_running(!currently_running);
                let st = st_rc.borrow();
                let ex = extra_strings_for(Language::from_id(&st.config.language));
                show_toast(
                    &w,
                    &st,
                    if currently_running {
                        ex.closing_widget_toast
                    } else {
                        ex.launching_widget_toast
                    },
                );
            }

            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("toggle-bar-widget".to_string())
                .spawn(move || {
                    let msg: Option<String> = if currently_running {
                        let stopped = stop_bar_widget_reliably();
                        if !stopped {
                            Some("Could not stop elevated widget without admin rights".to_string())
                        } else {
                            None
                        }
                    } else if let Some(exe) = exe_opt {
                        match launch_bar_widget_smart(&exe) {
                            Ok(true) => {
                                thread::sleep(Duration::from_millis(550));
                                None
                            }
                            Ok(false) => {
                                thread::sleep(Duration::from_millis(350));
                                None
                            }
                            Err(e) => Some(e),
                        }
                    } else {
                        Some("Could not locate netspeeddash.exe".to_string())
                    };

                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w2) = w_weak.upgrade() {
                            with_ui_state(|st_rc| {
                                let st = st_rc.borrow();
                                sync_bar_runtime_status_ui(&w2, &st);
                                if let Some(err) = msg {
                                    show_toast(&w2, &st, &err);
                                }
                            });
                        }
                    });
                });
        });
    }

    // Appearance, Widget & Icon Customizer callbacks
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_reset_appearance_defaults(move || {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.reset_appearance_to_defaults();
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
                let s = strings_for(Language::from_id(&st.config.language));
                show_toast(&w, &st, s.toast_appearance_reset);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_sync_widget_colors(move |enabled| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.sync_widget_colors_with_theme = enabled;
                if enabled {
                    let theme = st.config.resolve_theme();
                    st.config.taskbar.apply_palette(&theme.taskbar_palette);
                    st.config.taskbar.dark_palette = Some(theme.dark_taskbar_palette());
                    st.config.taskbar.light_palette = Some(theme.light_taskbar_palette());
                    st.config.taskbar.ensure_taskbar_contrast();
                }
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_editing_light_palette(move |is_light| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.editing_light_palette = is_light;
                sync_appearance_ui(&w, &mut st);
                let target = w.global::<AppState>().get_cp_target().to_string();
                if !target.is_empty() {
                    let col = read_target_color(&st, &target);
                    sync_picker_preview_fields(&w, col, None);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_open_color_picker(move |target, label| {
            if let Some(w) = weak.upgrade() {
                let st = st_rc.borrow();
                let theme = st.config.resolve_theme();
                sync_color_picker_quick_swatches(&w, &theme);
                let app = w.global::<AppState>();
                app.set_cp_target(target.clone());
                app.set_cp_label(label);
                let col = read_target_color(&st, target.as_str());
                sync_picker_preview_fields(&w, col, None);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_update_color_picker_hsva(move |h, s, v, a| {
            if let Some(w) = weak.upgrade() {
                let target = w.global::<AppState>().get_cp_target().to_string();
                if target.is_empty() {
                    return;
                }
                let col = RgbaColor::from_hsva(h, s, v, a);
                let mut st = st_rc.borrow_mut();
                if write_target_color(&mut st, &target, col) {
                    sync_picker_preview_fields(&w, col, Some((h, s, v, a)));
                    sync_appearance_ui(&w, &mut st);
                    push_telemetry_config(&st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_color_picker_hex(move |hex| {
            let Some(col) = RgbaColor::from_hex(hex.as_str()) else {
                return;
            };
            if let Some(w) = weak.upgrade() {
                let target = w.global::<AppState>().get_cp_target().to_string();
                if target.is_empty() {
                    return;
                }
                let mut st = st_rc.borrow_mut();
                if write_target_color(&mut st, &target, col) {
                    sync_picker_preview_fields(&w, col, None);
                    sync_appearance_ui(&w, &mut st);
                    push_telemetry_config(&st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_widget_mode(move |mode| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.widget_mode = WidgetMode::from_id(mode.as_str());
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_floating_str(move |field, val| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if field.as_str() == "style" {
                    st.config.floating.style = FloatingStyle::from_id(val.as_str());
                    sync_appearance_ui(&w, &mut st);
                    push_telemetry_config(&st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_floating_bool(move |field, val| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                match field.as_str() {
                    "always_on_top" => st.config.floating.always_on_top = val,
                    "locked" => st.config.floating.locked = val,
                    "click_through_when_locked" => {
                        st.config.floating.click_through_when_locked = val
                    }
                    "hide_in_fullscreen" => st.config.floating.hide_in_fullscreen = val,
                    _ => return,
                }
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_floating_float(move |field, val| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                match field.as_str() {
                    "opacity" => st.config.floating.opacity = val.clamp(0.35, 1.0),
                    "corner_radius" => st.config.floating.corner_radius = val.clamp(4.0, 24.0),
                    "scale" => st.config.floating.scale = val.clamp(0.8, 1.4),
                    _ => return,
                }
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_taskbar_int(move |field, val| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                match field.as_str() {
                    "line_spacing_px" => st.config.taskbar.line_spacing_px = val.clamp(-4, 4),
                    "arrow_speed_gap_px" => {
                        st.config.taskbar.set_active_arrow_speed_gap_px(val)
                    }
                    _ => return,
                }
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_arrow_pack(move |id| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.taskbar.arrow_pack = ArrowPack::from_id(id.as_str());
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_toggle_extra_arrows(move || {
            if let Some(w) = weak.upgrade() {
                let app = w.global::<AppState>();
                app.set_show_extra_arrows(!app.get_show_extra_arrows());
                let mut st = st_rc.borrow_mut();
                sync_arrow_pack_rows(&w, &mut st);
            }
        });
    }
    {
        let weak = win.as_weak();
        actions.on_pick_custom_icon(move |is_upload| {
            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("pick-custom-icon".to_string())
                .spawn(move || {
                    let picked = rfd::FileDialog::new()
                        .set_title(if is_upload {
                            "Select Upload Icon (SVG or PNG)"
                        } else {
                            "Select Download Icon (SVG or PNG)"
                        })
                        .add_filter("Vector & Raster Icons", &["svg", "png"])
                        .pick_file();
                    if let Some(path) = picked {
                        let p_str = path.to_string_lossy().into_owned();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = w_weak.upgrade() {
                                with_ui_state(|st_rc| {
                                    let mut st = st_rc.borrow_mut();
                                    if is_upload {
                                        st.config.taskbar.custom_up_icon_path = Some(p_str);
                                    } else {
                                        st.config.taskbar.custom_down_icon_path = Some(p_str);
                                    }
                                    st.config.taskbar.arrow_pack = ArrowPack::Custom;
                                    sync_appearance_ui(&w, &mut st);
                                    push_telemetry_config(&st);
                                    let s = strings_for(Language::from_id(&st.config.language));
                                    show_toast(&w, &st, s.toast_icon_updated);
                                });
                            }
                        });
                    }
                });
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_clear_custom_icons(move || {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.taskbar.custom_up_icon_path = None;
                st.config.taskbar.custom_down_icon_path = None;
                st.config.taskbar.arrow_pack = ArrowPack::ClassicThin;
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
                let s = strings_for(Language::from_id(&st.config.language));
                show_toast(&w, &st, s.toast_icons_cleared);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_taskbar_float(move |field, val| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                match field.as_str() {
                    "pill_opacity" => st.config.taskbar.pill_opacity = val.clamp(0.0, 1.0),
                    "glow_intensity" => st.config.taskbar.glow_intensity = val.clamp(0.0, 1.0),
                    "corner_radius" => st.config.taskbar.corner_radius = val.clamp(0.0, 16.0),
                    "border_width" => st.config.taskbar.border_width = val.clamp(0.0, 4.0),
                    "font_size_pt" => {
                        let rounded = (val * 2.0).round() / 2.0;
                        st.config.taskbar.font_size_pt = rounded.clamp(8.0, 18.0);
                    }
                    "font_scale" => st.config.taskbar.font_size_scale = val.clamp(0.75, 1.5),
                    "dpi_override" => st.config.taskbar.dpi_scale_override = val.max(0.0),
                    "speed_low_mbps" => {
                        st.config.taskbar.speed_low_mbps = (val as f64).clamp(0.1, 100.0)
                    }
                    "speed_high_mbps" => {
                        let lo = st.config.taskbar.speed_low_mbps + 0.5;
                        st.config.taskbar.speed_high_mbps = (val as f64).max(lo).clamp(1.0, 1000.0);
                    }
                    _ => return,
                }
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_taskbar_bool(move |field, val| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                match field.as_str() {
                    "speed_reactive_glow" => st.config.taskbar.speed_reactive_glow = val,
                    "hide_kbps" => st.config.taskbar.hide_kbps = val,
                    "show_raw_bytes" => {
                        st.config.taskbar.show_raw_bytes = val;
                        if val {
                            st.config.taskbar.hide_kbytes = false;
                        }
                    }
                    "hide_kbytes" => {
                        st.config.taskbar.hide_kbytes = val;
                        if val {
                            st.config.taskbar.show_raw_bytes = false;
                        }
                    }
                    "swap_order" => st.config.taskbar.swap_order = val,
                    "hide_arrows" => st.config.taskbar.hide_arrows = val,
                    "dynamic_arrow_spacing" => st.config.taskbar.dynamic_arrow_spacing = val,
                    "hide_unit_suffix" => st.config.taskbar.hide_unit_suffix = val,
                    "short_unit_labels" => st.config.taskbar.short_unit_labels = val,
                    "auto_dark_light_taskbar" => st.config.taskbar.auto_dark_light_taskbar = val,
                    "enable_color_coding" => st.config.taskbar.enable_color_coding = val,
                    _ => return,
                }
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_taskbar_str(move |field, val| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                match field.as_str() {
                    "layout_mode" => {
                        st.config.taskbar.layout_mode = LayoutMode::from_id(val.as_str())
                    }
                    "font_weight" => {
                        st.config.taskbar.font_weight = FontWeightOption::from_id(val.as_str())
                    }
                    "font_family" => st.config.taskbar.font_family = val.to_string(),
                    _ => return,
                }
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_taskbar_font_index(move |idx| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if let Some(font) = st.available_fonts.get(idx.max(0) as usize).cloned() {
                    st.config.taskbar.font_family = font;
                    sync_appearance_ui(&w, &mut st);
                    push_telemetry_config(&st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_nudge_offset(move |dx, dy| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.taskbar.offset_x = (st.config.taskbar.offset_x + dx).clamp(-400, 400);
                st.config.taskbar.offset_y = (st.config.taskbar.offset_y + dy).clamp(-60, 60);
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_unit_mode(move |mode| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.unit_mode = UnitMode::from_id(mode.as_str());
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_decimals(move |dec| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.decimal_precision = dec.clamp(0, 2) as u8;
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_idle_lt_01(move |flag| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.show_idle_lt_point_one = flag;
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }

    // Themes & Glass callbacks
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_app_theme_mode(move |idx| {
            if let Some(w) = weak.upgrade() {
                if idx == 3 {
                    // Selecting "More Themes" expands the full preset library without changing the active theme.
                    w.global::<AppState>().set_show_more_themes(true);
                    return;
                }
                let mut st = st_rc.borrow_mut();
                let mode = match idx {
                    1 => "light",
                    2 => "dark",
                    _ => "system",
                };
                st.config.set_theme_mode(mode);
                st.last_sys_light = ThemePreset::is_windows_apps_light();
                sync_theme_tokens_and_vibrancy(&w, &mut st);
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_toggle_flagship_theme(move || {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.toggle_flagship_light_dark();
                sync_theme_tokens_and_vibrancy(&w, &mut st);
                sync_appearance_ui(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_icon_style(move |style| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.icon_style = if style.as_str() == "monochrome" {
                    "monochrome".to_string()
                } else {
                    "colorful".to_string()
                };
                w.global::<AppState>()
                    .set_icon_style(SharedString::from(st.config.icon_style.as_str()));
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_apply_theme(move |id| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if st.config.apply_theme(id.as_str()) {
                    sync_theme_tokens_and_vibrancy(&w, &mut st);
                    sync_appearance_ui(&w, &mut st);
                    push_telemetry_config(&st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_delete_custom_theme(move |id| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if st.config.delete_custom_theme(id.as_str()) {
                    sync_theme_tokens_and_vibrancy(&w, &mut st);
                    sync_appearance_ui(&w, &mut st);
                    push_telemetry_config(&st);
                    let s = strings_for(Language::from_id(&st.config.language));
                    show_toast(&w, &st, s.toast_theme_deleted);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_backdrop_mode(move |mode| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.backdrop_mode = BackdropMode::from_id(mode.as_str());
                sync_theme_tokens_and_vibrancy(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_window_opacity(move |op| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.window_opacity = op.clamp(0.20, 1.0);
                sync_theme_tokens_and_vibrancy(&w, &mut st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_save_custom_theme(move |raw_name| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                let mut theme = st.config.resolve_theme();
                let name = raw_name.trim();
                theme.name = if name.is_empty() {
                    "My Custom Theme".to_string()
                } else {
                    name.to_string()
                };
                theme.id = String::new();
                theme.tagline = "Custom preset".to_string();
                theme.default_backdrop = st.config.backdrop_mode;
                theme.taskbar_palette = crate::config::TaskbarColorPalette {
                    upload_arrow_color: st.config.taskbar.upload_arrow_color,
                    upload_text_color: st.config.taskbar.upload_text_color,
                    download_arrow_color: st.config.taskbar.download_arrow_color,
                    download_text_color: st.config.taskbar.download_text_color,
                    pill_bg_color: st.config.taskbar.pill_bg_color,
                    border_color: st.config.taskbar.border_color,
                    glow_color: st.config.taskbar.glow_color,
                };
                st.config.save_custom_theme(theme);
                sync_theme_tokens_and_vibrancy(&w, &mut st);
                push_telemetry_config(&st);
                let s = strings_for(Language::from_id(&st.config.language));
                show_toast(&w, &st, s.toast_theme_saved);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_export_theme_json(move || {
            let (theme_id, json_res) = {
                let st = st_rc.borrow();
                (
                    st.config.active_theme_id.clone(),
                    st.config.export_theme_json(&st.config.active_theme_id),
                )
            };
            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("export-theme-json".to_string())
                .spawn(move || {
                    let Ok(json) = json_res else {
                        return;
                    };
                    let chosen = rfd::FileDialog::new()
                        .set_title("Export NetSpeedDash Theme")
                        .set_file_name(format!("{theme_id}.json"))
                        .add_filter("JSON Theme", &["json"])
                        .save_file();
                    if let Some(path) = chosen {
                        let write_res = std::fs::write(&path, json);
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = w_weak.upgrade() {
                                with_ui_state(|st_rc| {
                                    let st = st_rc.borrow();
                                    let lang = Language::from_id(&st.config.language);
                                    let s = strings_for(lang);
                                    let ex = extra_strings_for(lang);
                                    match write_res {
                                        Ok(()) => show_toast(&w, &st, s.toast_theme_exported),
                                        Err(e) => {
                                            show_toast(&w, &st, &format!("{}: {e}", ex.export_failed))
                                        }
                                    }
                                });
                            }
                        });
                    }
                });
        });
    }
    {
        let weak = win.as_weak();
        actions.on_import_theme_json(move || {
            let w_weak = weak.clone();
            let _ = thread::Builder::new()
                .name("import-theme-json".to_string())
                .spawn(move || {
                    let chosen = rfd::FileDialog::new()
                        .set_title("Import NetSpeedDash Theme")
                        .add_filter("JSON Theme", &["json"])
                        .pick_file();
                    if let Some(path) = chosen {
                        let content = std::fs::read_to_string(&path);
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = w_weak.upgrade() {
                                with_ui_state(|st_rc| {
                                    let mut st = st_rc.borrow_mut();
                                    match content.map_err(|e| e.to_string()).and_then(|s| st.config.import_theme_json(&s)) {
                                        Ok(_) => {
                                            sync_theme_tokens_and_vibrancy(&w, &mut st);
                                            sync_appearance_ui(&w, &mut st);
                                            push_telemetry_config(&st);
                                            let s = strings_for(Language::from_id(&st.config.language));
                                            show_toast(&w, &st, s.toast_theme_imported);
                                        }
                                        Err(e) => show_toast(&w, &st, &e),
                                    }
                                });
                            }
                        });
                    }
                });
        });
    }

    // Settings, Fonts, Language, Alerts, Updates & About callbacks
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_app_font_index(move |idx| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if let Some(font) = st.available_fonts.get(idx.max(0) as usize).cloned() {
                    st.config.app_font_family = font;
                    sync_theme_tokens_and_vibrancy(&w, &mut st);
                    push_telemetry_config(&st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_language_index(move |idx| {
            if let Some(w) = weak.upgrade() {
                if let Some(&lang) = Language::ALL.get(idx.max(0) as usize) {
                    let mut st = st_rc.borrow_mut();
                    st.config.language = lang.id().to_string();
                    apply_l10n(&w, lang);
                    sync_theme_tokens_and_vibrancy(&w, &mut st);
                    sync_fonts_languages_and_settings_ui(&w, &st);
                    refresh_selected_bucket_apps(&mut st);
                    sync_usage_chart_visuals(&w, &st);
                    load_speedtest_history_ui(&w, &st);
                    push_telemetry_config(&st);
                }
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_time_format_index(move |idx| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.time_format = if idx == 1 {
                    TimeFormat::Hour12
                } else {
                    TimeFormat::Hour24
                };
                sync_fonts_languages_and_settings_ui(&w, &st);
                refresh_selected_bucket_apps(&mut st);
                sync_usage_chart_visuals(&w, &st);
                load_speedtest_history_ui(&w, &st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_date_format_index(move |idx| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.date_format = match idx {
                    1 => DateFormat::MdyDash,
                    2 => DateFormat::YmdDash,
                    3 => DateFormat::DmySlash,
                    4 => DateFormat::MdySlash,
                    5 => DateFormat::DmyDot,
                    6 => DateFormat::SystemRegional,
                    _ => DateFormat::DmyDash,
                };
                sync_fonts_languages_and_settings_ui(&w, &st);
                refresh_selected_bucket_apps(&mut st);
                sync_usage_chart_visuals(&w, &st);
                load_speedtest_history_ui(&w, &st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_start_with_windows(move |enabled| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                if let Ok(exe) = std::env::current_exe() {
                    match set_start_with_windows(enabled, &exe) {
                        Ok(()) => {
                            st.config.start_with_windows = enabled;
                            push_telemetry_config(&st);
                        }
                        Err(e) => {
                            w.global::<AppState>()
                                .set_start_with_windows(st.config.start_with_windows);
                            show_toast(&w, &st, &e);
                        }
                    }
                }
            }
        });
    }
    {
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_auto_hide_fullscreen(move |enabled| {
            let mut st = st_rc.borrow_mut();
            st.config.auto_hide_fullscreen = enabled;
            push_telemetry_config(&st);
        });
    }
    {
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_hide_when_network_off(move |enabled| {
            let mut st = st_rc.borrow_mut();
            st.config.hide_when_network_off = enabled;
            push_telemetry_config(&st);
        });
    }
    {
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_ultra_widget_ram_mode(move |enabled| {
            let mut st = st_rc.borrow_mut();
            st.config.ultra_widget_ram_mode = enabled;
            push_telemetry_config(&st);
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_refresh_interval(move |ms| {
            if let Some(w) = weak.upgrade() {
                let clamped = (ms as u64).clamp(250, 5000);
                let mut st = st_rc.borrow_mut();
                st.config.refresh_interval_ms = clamped;
                w.global::<AppState>()
                    .set_refresh_interval_ms(clamped as i32);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_show_virtual_adapters(move |show| {
            if let Some(w) = weak.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.config.show_virtual_adapters = show;
                sync_adapter_dropdown(&w, &st);
                push_telemetry_config(&st);
            }
        });
    }
    {
        let st_rc = Rc::clone(&st_rc);
        actions.on_select_adapter_index(move |idx| {
            let mut st = st_rc.borrow_mut();
            let filtered = visible_adapters(&st);
            st.config.adapter_filter = match idx {
                0 => AdapterFilterMode::VpnAwarePhysical,
                1 => AdapterFilterMode::AllActive,
                n if n >= 2 => filtered
                    .get((n - 2) as usize)
                    .map(|a| AdapterFilterMode::Pinned(a.guid.clone()))
                    .unwrap_or(AdapterFilterMode::VpnAwarePhysical),
                _ => AdapterFilterMode::VpnAwarePhysical,
            };
            push_telemetry_config(&st);
        });
    }
    {
        let st_rc = Rc::clone(&st_rc);
        actions.on_set_auto_check_updates(move |b| {
            let mut st = st_rc.borrow_mut();
            st.config.auto_check_updates = b;
            push_telemetry_config(&st);
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_check_updates(move || {
            if updater::is_msstore_build() {
                return;
            }
            if let Some(w) = weak.upgrade() {
                let lang = Language::from_id(&st_rc.borrow().config.language);
                spawn_update_check(&w, true, lang);
            }
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        let stop = Arc::clone(&stop_flag);
        actions.on_install_update(move || {
            if updater::is_msstore_build() {
                return;
            }
            let (rel, lang) = {
                let st = st_rc.borrow();
                (st.latest_release.clone(), Language::from_id(&st.config.language))
            };
            let ex = extra_strings_for(lang);
            let Some(release) = rel else {
                return;
            };
            let Some(url) = release.installer_url else {
                if let Some(w) = weak.upgrade() {
                    show_toast(&w, &st_rc.borrow(), ex.no_installer_in_release);
                }
                return;
            };
            if let Some(w) = weak.upgrade() {
                let app = w.global::<AppState>();
                app.set_update_downloading(true);
                app.set_update_download_progress(0.0);
                app.set_update_status(SharedString::from(format!("{} 0%", ex.downloading_update)));
            }
            let expected_size = release.installer_size;
            let w_weak = weak.clone();
            let w_prog = weak.clone();
            let stop_dl = Arc::clone(&stop);
            let _ = thread::Builder::new()
                .name("dashboard-update-install".to_string())
                .spawn(move || {
                    let dl_res = updater::download_installer_with_progress(
                        &url,
                        expected_size,
                        &stop_dl,
                        move |pct| {
                            let wp = w_prog.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = wp.upgrade() {
                                    let app = w.global::<AppState>();
                                    app.set_update_download_progress(pct as f32 / 100.0);
                                    app.set_update_status(SharedString::from(format!(
                                        "{} {pct}%",
                                        ex.downloading_update
                                    )));
                                }
                            });
                        },
                    );

                    let res = dl_res.and_then(|path| {
                        let wp = w_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = wp.upgrade() {
                                w.global::<AppState>().set_update_status(SharedString::from(
                                    ex.closing_installing_update,
                                ));
                            }
                        });
                        // Cleanly close running `--bar` (including High-IL elevated bar via cross-integrity IPC)
                        let _ = stop_bar_widget_reliably();
                        thread::sleep(Duration::from_millis(250));
                        updater::spawn_silent_installer(&path)
                    });

                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = w_weak.upgrade() {
                            with_ui_state(|st_rc| {
                                let app = w.global::<AppState>();
                                app.set_update_downloading(false);
                                match res {
                                    Ok(()) => {
                                        stop_dl.store(true, Ordering::Release);
                                        let _ = w.hide();
                                        let _ = slint::quit_event_loop();
                                    }
                                    Err(e) => {
                                        app.set_update_download_progress(0.0);
                                        app.set_update_status(SharedString::from(e.as_str()));
                                        show_toast(&w, &st_rc.borrow(), &e);
                                    }
                                }
                            });
                        }
                    });
                });
        });
    }
    {
        let weak = win.as_weak();
        let st_rc = Rc::clone(&st_rc);
        actions.on_skip_update_version(move || {
            if let Some(w) = weak.upgrade() {
                let app = w.global::<AppState>();
                let ver = app.get_update_latest_ver().to_string();
                let mut st = st_rc.borrow_mut();
                st.config.skipped_update_version = ver.clone();
                let _ = st.config.save_atomic();
                push_telemetry_config(&st);
                app.set_update_modal_visible(false);
                let ex = extra_strings_for(Language::from_id(&st.config.language));
                show_toast(&w, &st, &format!("{} v{ver}", ex.skipped_prefix));
            }
        });
    }
    {
        let weak = win.as_weak();
        actions.on_dismiss_update_modal(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<AppState>().set_update_modal_visible(false);
            }
        });
    }
    actions.on_open_website(|| {
        shell_open("https://jinsu-2005.github.io/NetSpeedDash/");
    });
    actions.on_open_github(|| {
        shell_open("https://github.com/jinsu-2005/NetSpeedDash");
    });
    actions.on_open_issues(|| {
        shell_open("https://github.com/jinsu-2005/NetSpeedDash/issues");
    });
    actions.on_open_data_folder(|| {
        let dir = AppConfig::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        shell_open(&dir.to_string_lossy().replace('/', "\\"));
    });
    actions.on_open_license(|| {
        shell_open("https://github.com/jinsu-2005/NetSpeedDash/blob/main/LICENSE");
    });
    actions.on_open_privacy(|| {
        shell_open("https://jinsu-2005.github.io/NetSpeedDash/privacy.html");
    });

    win.run().map_err(|e| format!("Slint event loop error: {e}"))?;
    UI_DASH_STATE.with(|slot| *slot.borrow_mut() = None);

    // Clean orderly worker teardown on exit
    stop_flag.store(true, Ordering::Release);
    st_rc.borrow_mut().graph_worker.stop_and_join(None);
    st_rc.borrow_mut().ipc.stop();
    pipe_server.stop();
    if let Some(h) = telem_handle {
        let _ = h.join();
    }
    if let Some(h) = ping_handle {
        let _ = h.join();
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::windows_db::{DailyUsageRow, HourlyUsageRow, WindowsUsageDb};

    #[test]
    fn windows_tracker_falls_back_to_all_networks_when_selected_ssid_empty() {
        assert!(!should_fallback_to_all_networks(None, 0));
        assert!(!should_fallback_to_all_networks(Some(""), 0));
        assert!(!should_fallback_to_all_networks(Some("WiFi_1"), 1024));
        assert!(should_fallback_to_all_networks(Some("WiFi_1"), 0));

        let temp_dir = std::env::temp_dir().join(format!(
            "netspeeddash_win_fallback_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let db = WindowsUsageDb::open(&temp_dir.join("windows_usage.db")).expect("open test db");

        let today = Local::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();
        let old_str = (today - chrono::Duration::days(3))
            .format("%Y-%m-%d")
            .to_string();

        db.upsert_snapshot(
            &[
                DailyUsageRow {
                    date: old_str,
                    ssid: "WiFi_Old".to_string(),
                    rx_bytes: 5_000_000,
                    tx_bytes: 1_000_000,
                    is_connected: false,
                    signal_bars: 0,
                    link_mbps: 0.0,
                },
                DailyUsageRow {
                    date: today_str.clone(),
                    ssid: "WiFi_Now".to_string(),
                    rx_bytes: 2_500_000,
                    tx_bytes: 500_000,
                    is_connected: true,
                    signal_bars: 5,
                    link_mbps: 866.0,
                },
            ],
            &today_str,
            &[HourlyUsageRow {
                date: today_str.clone(),
                hour: Local::now().hour(),
                ssid: "WiFi_Now".to_string(),
                rx_bytes: 2_500_000,
                tx_bytes: 500_000,
            }],
        )
        .expect("insert snapshot");

        // In 7 Days window, WiFi_Old has data -> keeps WiFi_Old selected
        let mut selected = Some("WiFi_Old".to_string());
        let res_7d = query_with_empty_fallback(&mut selected, |f| {
            db.query_window(WindowsWindow::SevenDays, f)
        });
        assert_eq!(selected.as_deref(), Some("WiFi_Old"));
        assert_eq!(res_7d.total_received + res_7d.total_sent, 6_000_000);

        // Switching to Today window where WiFi_Old has 0 B automatically falls back to All Networks
        let res_today = query_with_empty_fallback(&mut selected, |f| {
            db.query_window(WindowsWindow::Today, f)
        });
        assert_eq!(selected, None);
        assert_eq!(res_today.total_received + res_today.total_sent, 3_000_000);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn per_app_status_couples_with_data_usage_and_hides_recorded_count() {
        let installed = ElevatedTaskInfo {
            exists: true,
            is_highest_available: true,
            exe_matches_current: true,
        };
        let absent = ElevatedTaskInfo::default();
        let outdated = ElevatedTaskInfo {
            exists: true,
            is_highest_available: true,
            exe_matches_current: false,
        };

        // Even if config had enable_per_app_tracker=true, Track data usage OFF forces status Off
        assert_eq!(
            resolve_per_app_status_display(false, true, true, true, true, "", &installed),
            ("off", "Off", "Per-app tracking is off")
        );
        assert_eq!(
            resolve_per_app_status_display(true, false, true, true, true, "", &installed),
            ("off", "Off", "Per-app tracking is off")
        );

        // Active monitoring: clean left text without recorded count
        assert_eq!(
            resolve_per_app_status_display(true, true, true, true, true, "", &installed),
            ("active", "Active", "Monitoring live apps")
        );

        // Widget closed -> Paused
        assert_eq!(
            resolve_per_app_status_display(true, true, false, false, false, "", &installed),
            ("paused", "Paused", "Widget is closed — launch widget to resume")
        );

        if updater::is_msstore_build() {
            assert_eq!(
                resolve_per_app_status_display(
                    true,
                    true,
                    true,
                    false,
                    false,
                    "Access denied",
                    &absent
                ),
                (
                    "paused",
                    "Admin required",
                    "Run as administrator or use GitHub edition for auto-elevated tracking"
                )
            );
        } else {
            // Post-update non-elevated widget with matching scheduled task -> Pending next sign-in
            assert_eq!(
                resolve_per_app_status_display(
                    true,
                    true,
                    true,
                    false,
                    false,
                    "Access denied",
                    &installed
                ),
                ("paused", "Pending", "Resumes automatically on next sign-in")
            );

            // Task points to older path -> Needs setup
            assert_eq!(
                resolve_per_app_status_display(true, true, true, false, false, "", &outdated),
                ("paused", "Needs setup", "Toggle off and on to refresh permission")
            );

            // Starting states without recorded count (GitHub / elevated builds)
            assert_eq!(
                resolve_per_app_status_display(
                    true,
                    true,
                    true,
                    false,
                    false,
                    "Need admin",
                    &absent
                ),
                ("starting", "Starting...", "Waiting for admin permission")
            );
        }
        assert_eq!(
            resolve_per_app_status_display(true, true, true, true, false, "", &installed),
            ("starting", "Starting...", "Starting live monitoring")
        );

        for (_, _, detail) in [
            resolve_per_app_status_display(false, true, true, true, true, "", &installed),
            resolve_per_app_status_display(true, true, true, true, true, "", &installed),
            resolve_per_app_status_display(true, true, false, false, false, "", &installed),
            resolve_per_app_status_display(true, true, true, false, false, "", &installed),
            resolve_per_app_status_display(true, true, true, true, false, "", &installed),
        ] {
            assert!(!detail.contains("recorded") && !detail.contains("saved in history"));
        }
    }
}
