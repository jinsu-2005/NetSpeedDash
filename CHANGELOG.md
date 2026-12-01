# Changelog

All notable releases of **NetSpeedDash** are documented here.

## [1.0.1] — 2026-12-01

### Bug Fixes & Windows 11 Reliability
- **Taskbar Widget Start / Search / Tray Stability & CPU Fix:** Hosted docked and taskbar-parked compact widgets cleanly inside `Shell_TrayWnd` (`WS_CHILD | WS_EX_LAYERED`) with bounded shell-band backoff, eliminating both temporary disappearance and the 5% CPU Z-order fighting spike when opening Start Menu, Search, System Tray, or Quick Settings (~0–0.2% CPU).
- **Hover Wait-Cursor Fix:** Registered an explicit `IDC_ARROW` class cursor on both the widget and Fluent context menu window classes, fixing the stuck blue spinning loading cursor on hover.
- **Floating Widget Overhaul:**
  - Introduced a **Fresh-HWND Dual-Host** transition (`swap_to_host`) with a temporary `15 ms` drag tracker (`TIMER_DRAG_ID`) so compact Floating Widgets parked on the taskbar survive Start, Search, System Tray, Quick Settings, and Show Desktop (even when **Always on Top** is OFF), while dragging along or off the taskbar remains smooth with zero vanishing, flicker, or capture loss.
  - Added gentle `±8 px` taskbar vertical centering (hold `Shift` to bypass snapping for exact pixel placement) and removed the bottom-edge yank over the taskbar.
  - Fixed desktop-placed Floating Widgets with **Always on Top** OFF disappearing on **Show Desktop (`Win+D` / bottom-right button)**, restoring non-topmost order automatically when normal apps regain focus or rise above the desktop.
  - Added automatic Explorer restart recovery (`recover_after_parent_destroy`) when `Shell_TrayWnd` is recreated.
- **Dashboard Backdrop & Frameless Chrome Overhaul:**
  - Set **Solid** (`DWMSBT_NONE`) as the default backdrop for new installations, all built-in presets, and Microsoft Store builds, placing `Solid | Mica | Acrylic` in order under **Themes**.
  - Fixed **ghost / duplicate native `—`, `□`, `✕` caption buttons** bleeding behind translucent Acrylic/Mica headers by stripping `WS_SYSMENU` (guarded in `WM_STYLECHANGING`) while preserving `Alt+F4`, Aero Snap, edge resize, and native rounded corners.
  - Fixed **Mica rendering as sharp unblurred transparency on launch** by explicitly disabling `winit`'s legacy `DwmEnableBlurBehindWindow` override before applying `DWMWA_SYSTEMBACKDROP_TYPE`, replacing the fragile 20 ms launch timer with a deterministic HWND-ready bootstrap pass, and aligning root corners edge-to-edge with Windows 11 hardware `DWMWCP_ROUND`.
- **Microsoft Store (`MSIX`) Fixes:**
  - Wired **Start with Windows** in `--features msstore` builds to the native WinRT `Windows.ApplicationModel.StartupTask` (`NetSpeedDashWidgetStartup`) API, synced live on startup in both Dashboard and Widget, and opened Windows Startup Apps settings automatically if disabled by user.
  - Opening the NetSpeedDash Dashboard now automatically launches the lightweight taskbar widget in the background if not already running (instant first-run experience from Microsoft Store and Portable launches).
  - Cleanly removed Per-App ETW tracking UI (`Live Active Apps`, `App Usage Breakdown`, and Settings toggles) from Microsoft Store builds while keeping full one-click Per-App tracking in the Direct GitHub Release edition.

## [1.0.0] — 2026-11-27

### Initial Flagship Release
- **Strict Dual-Binary Architecture:** Dedicated ultra-lean `netspeeddash-widget.exe` (`NetSpeedDash Widget` in Task Manager, < 3 MB RAM, 0% idle GPU) for always-on taskbar/floating speed monitoring, paired with on-demand `netspeeddash.exe` (`NetSpeedDash`) for Fluent 2 analytics and settings.
- **Windows 11 Taskbar & Floating Speed Widget:** Native Win32 + lazily loaded Direct2D Software (`0%` GPU) & DirectWrite (`Segoe UI Variable`, tabular figures) default renderer with an optional **Ultra RAM Optimization for Widget** pure-CPU mode (~1 MB), pure-Win32 tray-aware docking, fullscreen & offline auto-hide, 22 arrow styles + custom icons, 18 interface languages with zero-tofu Windows 11 font fallback, and Fluent 2 acrylic context menu.
- **Live Monitor & Full-Screen View:** Real-time Download/Upload sparklines, `Total Today` comparison card, multi-range live bandwidth graph (`Last 60s`, `Last 5 Min`, `Last 15 Min`, `Last 1 Hour`, `Custom 1–180m`), Wi-Fi signal strength, link speed, local IPv4, and latency.
- **100% Local Data Usage Analytics:** `App Tracker` (Year / Month / Week / Day drill-downs per Wi-Fi SSID using location-free `WlanConnectionProfileDetails` resolution), `Windows Tracker (30 Days)` (SRUM-backed `Today` / `7 Days` / `30 Days` with smart empty-network fallback), `Live Active Apps`, CSV export, and unified single-toggle Per-App tracking (0% overhead when OFF).
- **Built-In Speed Test:** Cloudflare Edge ping, jitter, download, and upload tests with persistent local history.
- **Dual-Track Distribution & Governance:** Published for both **Microsoft Store (`MSIX`)** (`--features msstore` compliance) and **Direct Releases** (Inno Setup `NetSpeedDash-Setup-1.0.0.exe` + `NetSpeedDash-Portable-1.0.0-x64.zip` + 2-pass SignPath Foundation CI/CD pipeline), released under **GNU GPL-3.0 + Brand Notice** (`LICENSE` + `LICENSE-brand.txt`).
