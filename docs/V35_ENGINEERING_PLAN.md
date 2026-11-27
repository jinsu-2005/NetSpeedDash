# NetSpeed Monitor v3.5 — Deep Systems Design & Loophole Audit

This document specifies the architectural fixes, Windows security/integrity boundaries, ETW per-app telemetry pipeline, and exact chart hit-testing math implemented in **NetSpeed Monitor v3.5**.

---

## 1. Bulletproof Real-Time Per-App Network Tracking (Task Manager Style)

### 1.1 Kernel ETW Pipeline (`src/network/etw_tracker.rs`)

When `enable_app_tracker && enable_per_app_tracker` is enabled inside `--bar`, the lightweight overlay process runs a dedicated real-time ETW consumer thread (`NetSpeedMonitor_ETW`) subscribed to the inbox Windows kernel network provider:

- **Provider:** `Microsoft-Windows-Kernel-Network` (`{7DD42A49-5329-4832-8DFD-43D979153A88}`)
- **Session Name:** `NetSpeedMonitor_NetEtwSession`
- **Keywords:** `0x30` (IPv4 + IPv6 TCP/UDP)
- **Level:** `TRACE_LEVEL_INFORMATION` (`4`)
- **Buffer Budget:** `BufferSize = 64 KB`, `MinimumBuffers = 4`, `MaximumBuffers = 16`, `FlushTimer = 1s` (capped at `<= 1 MB` kernel memory).
- **Parsed Event IDs (`EVENT_RECORD::UserData`):**
  - **IPv4:** TCP Send (`10`), TCP Recv (`11`), UDP Send (`42`), UDP Recv (`43`) — `PID` at `[0..4]`, `size` at `[4..8]`, `daddr` at `[8..12]`, `saddr` at `[12..16]`.
  - **IPv6:** TCP Send (`26`), TCP Recv (`27`), UDP Send (`58`), UDP Recv (`59`) — `PID` at `[0..4]`, `size` at `[4..8]`, `daddr` at `[8..24]`, `saddr` at `[24..40]`.
- **Loopback & Noise Filtering:** Drops `pid == 0`, IPv4 `127.0.0.0/8`, and IPv6 `::1` before touching any lock.
- **Lock-Free / Low-Contention Batching:** The ETW event callback accumulates into a thread-local `HashMap<u32, (u64, u64)>` and merges into `shared_deltas` via `try_lock()` every `500 ms` or on `BufferCallback` (every `1 s`).

### 1.2 PID-Reuse-Safe Process & Friendly Name Resolution

Short-lived processes on Windows rapidly reuse PIDs. Caching solely by `pid: u32` causes misattribution when a browser worker exits and a system utility reuses the same PID within the cache TTL.

- **Cache Key:** `(pid: u32, start_time_100ns: u64)` where `start_time_100ns` is read via `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)` + `GetProcessTimes(...)` (converting `FILETIME` `dwHighDateTime << 32 | dwLowDateTime`).
- **Image Path:** `QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, ...)` resolves full Win32 executable paths even for protected/elevated services when `--bar` runs elevated.
- **Friendly Display Name Resolution:**
  1. Checks a curated display-name table for common browsers/apps (`chrome.exe` → `Google Chrome`, `msedge.exe` → `Microsoft Edge`, `svchost.exe` → `Windows Service Host`, `System` → `Windows System`, etc.).
  2. Falls back to reading Win32 PE Version Info (`GetFileVersionInfoSizeW` + `GetFileVersionInfoW` + `VerQueryValueW` for `FileDescription` / `ProductName`) cached per normalized `exe_path` so third-party apps display clean human names (e.g., `"Antigravity IDE"`, `"Discord"`, `"Steam Client"`) with zero repeated disk I/O.
  3. Falls back to title-cased stem of `exe_name`.
- **Persistence & Live Top Active Apps:**
  - Every flush interval (10s when ETW active, 30s otherwise, plus on clean shutdown), `--bar` upserts `(hour_ts, app_id, ssid, rx_bytes, tx_bytes)` into `app_usage.db` (`apps` + `app_hourly_usage`, SQLite WAL mode).
  - Separately, `--bar` maintains a 2-second rolling window of per-app `(rx_bps, tx_bps)` and publishes a lightweight atomic runtime snapshot (`bar_status.json` in `data_dir()`, <2 KB) containing:
    - `bar_pid`, `is_elevated`, `etw_active`, `etw_error`, `tracked_app_count`, `updated_at_ts`
    - `live_top_apps`: top active apps with real-time `rx_bps`, `tx_bps`, `display_name`, `exe_name`.
  - Dashboard reads `bar_status.json` (plus verifies liveness via `is_bar_running()` and timestamp freshness) with zero blocking IPC round-trips, powering both the **Settings Elevated Task Diagnostics** card and the **App Tracker → Live Active Apps** strip.

### 1.3 Closing All 5 Windows Elevation & Cross-Integrity Loopholes

| # | Loophole | Root Cause on Windows 11 | Production Fix in v3.5 |
|---|----------|--------------------------|------------------------|
| **1** | Clicking `Enable Elevated Task` fails silently with `ERROR_ACCESS_DENIED` | Running `schtasks /Create /RL HIGHEST` from a non-elevated Medium-IL Dashboard always fails without UAC elevation. | `src/elevated.rs` invokes `ShellExecuteW(None, w!("runas"), exe_path, w!("--setup-elevated-task"), ...)` to trigger a single native UAC prompt. `src/main.rs` intercepts `--setup-elevated-task` and `--remove-elevated-task` before launching any GUI/bar. |
| **2** | Duplicate widgets at logon & ETW doesn't start until reboot | Registering `schtasks` while leaving `HKCU\...\Run\NetSpeedMonitor` intact spawns two `--bar` instances on next logon, and the currently running `--bar` stays Medium-IL. | Inside elevated `--setup-elevated-task`: (a) `schtasks /Create /TN "NetSpeedMonitorBar" /TR "\"<exe>\" --bar" /SC ONLOGON /RL HIGHEST /F`, (b) delete `HKCU\...\Run\NetSpeedMonitor`, (c) stop running non-elevated `--bar` (IPC `ShutdownBar` + 500ms wait + process termination fallback), (d) immediately run `schtasks /Run /TN "NetSpeedMonitorBar"`, (e) persist setup result so Settings updates live to `Active • Elevated ETW Running`. |
| **3** | Non-elevated Dashboard gets `ERROR_ACCESS_DENIED` talking to elevated `--bar` | Default `CreateNamedPipeW(..., None)` and `CreateMutexW(None, ...)` inherit High Mandatory Level + Admin-only DACL when created by an elevated process. Medium-IL clients cannot open the pipe or mutex! | `src/ipc.rs` and `src/single_instance.rs` construct an explicit RAII `SecurityAttributesGuard` via `ConvertStringSecurityDescriptorToSecurityDescriptorW` using SDDL **`D:(A;;GRGW;;;AU)S:(ML;;NW;;;ME)`** (Authenticated Users Read/Write + Medium Mandatory Integrity Level, with fallback `D:(A;;GRGW;;;AU)`), freeing the descriptor via `LocalFree` on `Drop`. Applied to BOTH `\\.\pipe\netspeed_monitor_ipc`, `\\.\pipe\netspeed_monitor_dashboard_ipc`, and BOTH single-instance mutexes. |
| **4** | Stale ETW session blocks restart after crash / `taskkill` | Kernel ETW sessions outlive crashed processes; `StartTraceW` fails or receives stale properties if a prior `NetSpeedMonitor_NetEtwSession` exists. | `EtwAppTracker::try_start()` unconditionally calls `ControlTraceW(..., EVENT_TRACE_CONTROL_STOP)` on `NetSpeedMonitor_NetEtwSession` before `StartTraceW`, and ensures `Drop` stops the trace cleanly. |
| **5** | Blind failure state when non-admin or ETW unavailable | Users cannot tell whether `--bar` is elevated, whether ETW started, how many apps are tracked, or why it failed. | `--bar` reports live `BarRuntimeStatus` (`is_elevated`, `etw_active`, `tracked_app_count`, `etw_error`, `live_top_apps`) and `src/elevated.rs` reports `is_elevated_task_registered()`. Settings displays live diagnostics (`Active • Elevated ETW Running` + `Disable` button, or exact error) and App Tracker displays real-time **Live Active Apps**. |

---

## 2. Exact Shared `PlotRect` Coordinate & Hit-Test Math

### 2.1 Root Cause of v3.0 Bar Offset / "Hallucinated Selection" Bug

In v3.0, `render_usage_bar_area_chart` rendered bars inside `[pad_l, canvas_w - pad_r]` (`pad_l = 8`, `pad_r = 8` on `660 px`), whereas `ui/usage_view.slint` passed `norm_x = mouse_x / usage_box.width` directly to `(norm_x * n).floor()`, completely ignoring `pad_l`/`pad_r`. Furthermore, the hover tooltip was hardcoded at `x: 12px; y: 10px` instead of tracking the hovered bar.

### 2.2 Single Source of Truth (`PlotRect` in `src/dashboard/chart_render.rs`)

Both the `tiny-skia` bar renderer and the mouse hover/click hit-tester share one immutable `PlotRect` definition:

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}
```

For a rendered chart canvas of width `W` and height `H`:
- `PlotRect::for_usage_chart(W, H)` defines `left = 10.0`, `top = 10.0`, `width = (W - 20.0).max(10.0)`, `height = (H - 20.0).max(10.0)`.
- For `n > 0` buckets:
  - `slot_w = plot.width / n as f32`
  - **Bar `i` slot X bounds:** `[plot.left + slot_w * i, plot.left + slot_w * (i + 1))`
  - **Bar `i` center X:** `cx(i) = plot.left + slot_w * (i as f32 + 0.5)`
- **Exact Hit-Testing (`hit_test_bar_norm`):**
  - Given normalized pointer coordinate `norm_x ∈ [0.0, 1.0]` across the stretched `Image` (`image-fit: fill`), map to canvas coordinates:
    `mx = norm_x * W`
  - If `mx < plot.left || mx >= plot.left + plot.width`, return **`None`** (cursor is in the left or right margin gutter — never snap to a wrong bar!).
  - Otherwise:
    `idx = ((mx - plot.left) / slot_w).floor() as usize`, clamped strictly to `0..=(n - 1)`.
- **Exact X-Axis Label Alignment & Floating Tooltip Anchor:**
  - `bar_center_norm_x(i, W, n) = cx(i) / W` gives the exact normalized horizontal position of bar `i` inside `usage-box`.
  - Slint's X-axis label row uses proportional `pad_l / W` and `pad_r / W` alignment, and the floating glass tooltip positions dynamically at `bar_center_norm_x * usage-box.width` (flipping left when `center_frac > 0.62` so it never clips off the right edge).

---

## 3. Dual-Process & Resource Invariants Preserved

- `--bar` remains strictly pure Win32 + Direct2D + DirectWrite + `GetIfTable2` + SQLite WAL + optional ETW (`Microsoft-Windows-Kernel-Network`). Zero Slint, `egui`, `winit`, or updater imports.
- `--dashboard` tears down `egui` / live-graph worker and clears its pixel buffer immediately whenever `active_tab != "overview"`.
- Data Usage auto-refresh runs strictly on a 5-second local SQLite WAL timer when `active_tab == "usage"` and viewing `Today` / `Day` (<2 ms read).
- Windows Tracker strictly slices `Today`, `7 Days`, `30 Days`, and `Custom` (clamped within the last 30 days) directly from Windows' 30-day SRUM snapshot in `windows_usage.db`, with zero manual app tracking inside Windows Tracker.
