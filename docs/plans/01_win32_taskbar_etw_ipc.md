# Plan 01 — Win32 Taskbar Stability, Fluent 2 Menu, Cross-Integrity IPC & Elevated ETW Service

**Target Files:** `src/bar/docking.rs`, `src/bar/mod.rs`, `src/bar/menu.rs`, `src/network/speed.rs`, `src/ipc.rs`, `src/single_instance.rs`, `src/elevated.rs`, `src/network/etw_tracker.rs`, `src/main.rs`

---

## 1. Audited Root Causes (Codebase + Uploaded Screenshots)

| Issue Observed | Exact Root Cause Identified |
| --- | --- |
| Widget disappears when clicking Windows 11 **Quick Settings**, Start Menu, or Notification Center | `src/bar/docking.rs:302-329` calls `SHQueryUserNotificationState()` **before** checking foreground window class, treats noisy `QUNS_BUSY` as fullscreen, and omits `Shell_SecondaryTrayWnd`, `XamlExplorerHostIslandWindow`, `TopLevelWindowForOverflowXamlIsland`, `TaskListThumbnailWnd`, `ControlCenterWindow`, and `Shell_InputSwitchTopLevelWindow` from the shell ignore list. |
| Widget flashes when apps minimize or maximize | `src/bar/docking.rs:70-105` only hooks `EVENT_SYSTEM_FOREGROUND` + `EVENT_OBJECT_LOCATIONCHANGE`, and `src/bar/mod.rs:658-666` triggers a full Direct2D `render_and_present()` + `UpdateLayeredWindow()` + `SWP_SHOWWINDOW` on every `WM_APP_REDOCK`. |
| Widget vanishes minutes after startup or Explorer restart | `src/bar/mod.rs` never handles `RegisterWindowMessageW("TaskbarCreated")`, does not reset its cached `UIAutomation` handle if `explorer.exe` restarts or initializes late, and has no panic boundary or bounded `net_debug.log`. |
| Right-click menu has bright `1px` white border, opaque look, and zero row icons (`image_80d1b6.png`) | `src/bar/menu.rs:553` forces `card_border.with_alpha(190)` (~75% opaque white), uses `WS_EX_LAYERED` + `UpdateLayeredWindow` (which disables Windows 11 DWM `DWMSBT_TRANSIENTWINDOW` Acrylic and native shadow), and omits left-column vector icons. |
| Settings shows `"Widget Stopped — Launch Widget"` + conflicting `"Enable Elevated Task"` and `"Disable"` buttons simultaneously (`image_80dbe5.jpg`) | `src/ipc.rs:31` applies `D:(A;;GRGW;;;AU)S:(ML;;NW;;;ME)` to Mutex creation too. On Windows Mutexes, `GRGW` does **not** grant `SYNCHRONIZE` (`0x00100000`), so Medium-IL `OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, ...)` fails with `ERROR_ACCESS_DENIED` against an elevated `--bar`. Also `is_elevated_task_registered()` never verifies exe path or `HighestAvailable`, and Settings lacks a clean 3-state machine. |
| No CLI diagnostics + GUI subsystem suppresses stdout | `src/main.rs` sets `windows_subsystem = "windows"`, so `--diagnose` must explicitly call `AttachConsole(ATTACH_PARENT_PROCESS)` to print cleanly in PowerShell/Terminal. |

---

## 2. Implementation Architecture

### 2.1 Zero-Disappear, Zero-Flash Taskbar Docking (`src/bar/docking.rs`, `src/bar/mod.rs`)
1. **Explicit Shell Whitelist Checked First (`is_shell_overlay_class(cls: &str) -> bool`):**
   - Pure unit-testable helper ignoring:
     `Shell_TrayWnd`, `Shell_SecondaryTrayWnd`, `Windows.UI.Core.CoreWindow`, `XamlExplorerHostIslandWindow`, `TopLevelWindowForOverflowXamlIsland`, `NotifyIconOverflowWindow`, `TaskListThumbnailWnd`, `ControlCenterWindow`, `Shell_InputSwitchTopLevelWindow`, `Progman`, `WorkerW`.
   - Inside `is_fullscreen_active(own_hwnd, shell_tray, mon)`:
     1. Read `GetForegroundWindow()` FIRST. If invalid, own HWND, `shell_tray`, invisible, or `is_shell_overlay_class(cls)` -> return `false` immediately.
     2. Only then check `SHQueryUserNotificationState()` strictly for `QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE` (drop noisy `QUNS_BUSY`).
     3. Check if `fg_rect` covers `mon` while ignoring `WS_EX_TOOLWINDOW` overlays.
2. **Zero-Flash Minimize/Maximize Z-Order Re-Assertion:**
   - Hook `EVENT_SYSTEM_FOREGROUND`, `EVENT_SYSTEM_MINIMIZESTART..=EVENT_SYSTEM_MINIMIZEEND`, and `EVENT_OBJECT_LOCATIONCHANGE`.
   - Split `reassert_z_order_only()` from full `update_and_paint()`:
     - Foreground/minimize/maximize events evaluate visibility only. If visibility did not change and anchor rect is unchanged, call ONLY:
       `SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER)`.
     - **Zero Direct2D repaint, zero `UpdateLayeredWindow`, zero visual flash.**
   - Only `EVENT_OBJECT_LOCATIONCHANGE` on `Shell_TrayWnd` / `TrayNotifyWnd` / `SystemTray*` triggers throttled UIA re-anchoring.
3. **Explorer Restart & Late Startup Recovery (`TaskbarCreated`):**
   - Register `RegisterWindowMessageW(w!("TaskbarCreated"))` in `run_bar()` and handle it in `bar_wnd_proc` by resetting `TaskbarDockTracker` (fresh `UIAutomation::new()`, cleared `cached_chevron_left`), re-acquiring `Shell_TrayWnd`, and redocking immediately.
   - Keep `--bar` alive even if `Shell_TrayWnd` is temporarily absent during early logon; retry every 500ms.
   - Add bounded `log_debug()` writing to `data_dir().join("net_debug.log")` (capped at 128 KB with rotation) and wrap UIA/WinRT/ETW loops in `std::panic::catch_unwind`.

### 2.2 Auto-Hide When Wi-Fi / Network Is Disconnected (`src/network/speed.rs`, `src/config.rs`, `src/bar/mod.rs`)
- Add `pub hide_when_network_off: bool` (default **`true`**) to `AppConfig`.
- Add `pub has_active_network: bool` to `SpeedSample` derived directly from `GetIfTable2` operational status (`IfOperStatusUp` on matching physical/selected adapter).
- Pure unit-tested helper `should_hide_for_network_state(hide_when_network_off: bool, has_active_network: bool) -> bool`.
- Apply to both `DockedTaskbar` and `Floating` modes: hides smoothly when Wi-Fi/Ethernet turns off or Airplane Mode engages, and reappears instantly on reconnect.
- Expose `"Hide widget when network is off"` toggle in both **Appearance** and **Settings**.

### 2.3 Authentic Windows 11 Fluent Design 2 Right-Click Menu (`src/bar/menu.rs`)
- Replace `WS_EX_LAYERED` + `UpdateLayeredWindow` on popup menu windows with standard DWM-composed `WS_POPUP` (`WS_EX_TOOLWINDOW | WS_EX_TOPMOST`, plus `WS_EX_NOACTIVATE` for submenus):
  - `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND` (native rounded corners + native elevation shadow)
  - `DWMWA_USE_IMMERSIVE_DARK_MODE = theme.is_dark`
  - `DwmExtendFrameIntoClientArea(hwnd, &MARGINS(-1))`
  - `DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW` (genuine Windows 11 Acrylic backdrop)
- Render inside `WM_PAINT` with Direct2D premultiplied alpha (`ID2D1DCRenderTarget` over DIB section `AlphaBlend` / `BitBlt`):
  - Calibrated translucent tint (`rgba(22, 26, 36, 0.72)` dark / `rgba(250, 251, 254, 0.80)` light)
  - Whisper-thin translucent `1px` border (`rgba(255,255,255,0.08)` dark / `rgba(0,0,0,0.08)` light) — eliminates the harsh white outline completely
  - Crisp `16×16px` Direct2D vector icons on the left of every row (`Monitor`, `Data Usage`, `Speed Test`, `Appearance`, `Floating/Dock`, `Lock`, `Units`, `Themes`, `Adapter`, `Startup`, `Exit`) dynamically tinted to the active theme
  - Inset `6px` rounded pill hover highlight, `1px` subtle dividers (`rgba(255,255,255,0.06)` / `rgba(15,23,42,0.07)`), and smooth submenus (`Units`, `Themes`, `Adapter`)
  - Bidirectional `ConfigUpdated` IPC broadcast to Dashboard whenever Floating/Dock, Theme, Unit, or Adapter changes from the menu.

### 2.4 Cross-Integrity Security DACLs & Clean v1.0.0 IPC (`src/ipc.rs`, `src/single_instance.rs`)
- **Separate SDDL helpers:**
  - `build_cross_integrity_mutex_security()` -> `"D:(A;;GA;;;AU)S:(ML;;NW;;;ME)"` (fallback `"D:(A;;GA;;;AU)"`), granting `GENERIC_ALL` (including `SYNCHRONIZE`) so Medium-IL Dashboard `OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, ...)` ALWAYS succeeds against High-IL `--bar`.
  - `build_cross_integrity_pipe_security()` -> `"D:(A;;GRGW;;;AU)S:(ML;;NW;;;ME)"` (fallback `"D:(A;;GRGW;;;AU)"`) for Named Pipes.
- **Clean v1.0.0 identifiers:**
  - Mutexes: `Local\NetSpeedMonitorBarMutex`, `Local\NetSpeedMonitorDashboardMutex`
  - Named Pipes: `\\.\pipe\netspeed_monitor_bar_ipc`, `\\.\pipe\netspeed_monitor_dashboard_ipc`
  - Startup registry value: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\NetSpeedMonitor` = `"<exe>" --bar` (never `--dashboard`).
- `stop_bar_widget_reliably()` sends `IpcMessage::ShutdownBar` over cross-integrity Named Pipe and polls `is_bar_running()` cleanly up to 1.2s before any fallback.

### 2.5 Verified Elevated ETW Service State Machine & `--diagnose` (`src/elevated.rs`, `src/network/etw_tracker.rs`, `src/main.rs`)
- `query_elevated_task_info()` parses `schtasks.exe /Query /TN NetSpeedMonitorBar /XML` to verify `exists`, `<RunLevel>HighestAvailable</RunLevel>`, and `<Command>` matching current `netspeed.exe`.
- **3-State UI Machine (zero conflicting buttons):**
  1. **Green:** `Active • Elevated Service Running (ETW Active • X apps)` -> **`Disable`**
  2. **Amber:** `Task Installed • Restart Required` -> **`Restart Elevated`** (zero-UAC `schtasks /Run`) + **`Disable`**
  3. **Neutral:** `Standard Mode • Per-App ETW Off` -> **`Enable Elevated Service`**
- Atomic `--setup-elevated-task`: UAC cancel detection (`ret <= 32`), `/SC ONLOGON /RL HIGHEST /F`, removes duplicate `HKCU\Run`, stops non-elevated bar, runs `schtasks /Run`, waits up to 3.5s for IPC + `etw_active` health confirmation, notifies Dashboard.
- ETW hardening (`src/network/etw_tracker.rs`): Always stops stale `NetSpeedMonitor_NetEtwSession` (`EVENT_TRACE_CONTROL_STOP`) before `StartTraceW`, parses IPv4/IPv6 TCP/UDP Send/Recv with loopback exclusion and `(pid, creation_time)` reuse protection, and tracks per-app `(rx_bps, tx_bps, session_rx, session_tx, active_ssid)` for the new top-level `Live Active Apps` tab.
- `netspeed.exe --diagnose`: Calls `AttachConsole(ATTACH_PARENT_PROCESS)` and prints complete version, `data_dir()`, Elevation, Scheduled Task XML verification, Mutex/Pipe health, ETW session status, active adapters, and all 4 SQLite DB sizes.
