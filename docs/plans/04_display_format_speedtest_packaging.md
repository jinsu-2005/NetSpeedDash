# Plan 04 — Display Format Rules, Line Spacing, Speed Test Polish, v1.0.0 Store-Ready Packaging & Test Matrix

**Target Files:** `src/format.rs`, `src/config.rs`, `src/bar/renderer.rs`, `ui/taskbar_customizer.slint`, `ui/speedtest_view.slint`, `src/i18n.rs`, `src/updater.rs`, `Cargo.toml`, `build.rs`, `installer/NetSpeedMonitor.iss`, `scripts/build_installer.ps1`, `README.md`

---

## 1. Exact v1.0.0 Display Format Rules (`src/format.rs`, `src/config.rs`, `ui/taskbar_customizer.slint`)

Fixing the cluttered Display Format UI seen in `image_824440.png`:

### 1.1 `Auto Bits (Kbps/Mbps)` Mode
- **Removed legacy controls:** Delete `Always show kilobits (Kbps)`, `Do not show bits (bps)`, and redundant `Always show megabits (Mbps)`.
- **New Exact Scaling Rule (Default):**
  - Raw `bps` is **NEVER** displayed.
  - Below `100 Kbps` (`< 100_000 bits/s`): display in **`Kbps`** (e.g., `0.0 Kbps`, `24.5 Kbps`, `99.9 Kbps`).
  - At **`>= 100 Kbps`** (`>= 0.1 Mbps`) and `< 1000 Mbps`: **automatically promote to `Mbps`** (e.g., `0.1 Mbps`, `2.4 Mbps`, `48.5 Mbps`).
  - At `>= 1000 Mbps`: display in **`Gbps`**.
- **Single Clean Conditional Toggle:**
  - **`Hide Kbps`** (`hide_kbps: bool`, default **`false`**) — short description: `"Always display speeds in Mbps"` (promotes all speeds below 1000 Mbps to `Mbps`, e.g., `0.0 Mbps`).

### 1.2 `Auto Bytes (KB/MB)` Mode
- **New Exact Scaling Rule (Default):**
  - Starts at **`KB/s`** and auto-scales up to **`MB/s`** (`>= 1024 KB/s`) and **`GB/s`** (`>= 1024 MB/s`); raw `B/s` is hidden by default.
- **Two Clean Conditional Toggles (mutually consistent):**
  - **`Show bytes (B/s)`** (`show_raw_bytes: bool`, default **`false`**) — short description: `"Display raw B/s for speeds below 1 KB/s"` (automatically disabled/cleared if `Hide KB/s` is turned ON).
  - **`Hide KB/s`** (`hide_kbytes: bool`, default **`false`**) — short description: `"Always display speeds in MB/s"` (clears `Show bytes (B/s)` if enabled).

### 1.3 Fixed Unit Modes (`Fixed Kbps`, `Fixed Mbps`, `Fixed KB/s`, `Fixed MB/s`)
- Hide all auto-scaling toggles cleanly so zero irrelevant controls ever clutter the UI.

### 1.4 `<0.1 idle threshold` Toggle (All Modes)
- **Default:** **`false` (OFF)** so idle speeds show crisp **`0.0`** instead of `<0.1`.
- **Short Description:** `"Shows <0.1 instead of 0.0 during tiny background traffic"`.

---

## 2. Tighter, Centered Default `2-Line` Spacing (`src/bar/renderer.rs`, `ui/taskbar_customizer.slint`)

- **Audited Root Cause (`src/bar/renderer.rs:614-619`):** Currently pins top row to `top_y = 2.0` and bottom row to `h - 2.0 - row_h`, stretching a wide empty gap between Upload and Download on 48px Windows 11 taskbars.
- **Exact Calibrated Geometry:**
  - `line_h = (font_px * 1.12).max(11.0 * dpi_scale)`
  - `pair_gap = ((1.0 + line_spacing_px.clamp(-4, 4) as f32) * dpi_scale).max(-3.0 * dpi_scale)`
  - `total_pair_h = line_h * 2.0 + pair_gap`
  - `top_y = ((h - total_pair_h) * 0.5).clamp(1.0, (h - line_h).max(1.0))`
  - `bot_y = top_y + line_h + pair_gap`
- Mirror the exact same compact centered spacing inside the sticky `Appearance Preview` pill so the preview matches the live taskbar pixel-for-pixel!

---

## 3. Speed Test UI Overhaul (`ui/speedtest_view.slint`)

Fixing every defect seen in `image_813a5a.png`:
1. **Remove Empty Idle Waveform Box:** Render the live waveform strip cleanly (`if (AppState.st-running || AppState.st-has-waveform)`) ONLY during active testing (or smoothly populated after a completed run), never as an empty bordered rectangle above the 4 metric tiles when idle!
2. **Eliminate Bright Row Outlines in `Recent Tests`:**
   - Remove the bright `1px` rounded box border around every history row.
   - Render rows inside ONE calm elevated `SettingsGroup`-style card separated by whisper-thin `rgba(255,255,255,0.05)` (dark) / `rgba(15,23,42,0.06)` (light) hairlines with soft `6px` rounded hover highlight and clean tabular column alignment.

---

## 4. Clean v1.0.0 Flagship Identity, Microsoft Store Compliance & Packaging

1. **Zero Legacy Branding/Versioning Sweep:**
   - Rename `assets/netpulse.ico` -> `assets/netspeed.ico` (update `build.rs`, `installer/NetSpeedMonitor.iss`, `scripts/build_installer.ps1`).
   - Remove all legacy `v2`, `v3`, `v3.5`, `NetPulse`, `NetMaster` references across `Cargo.toml`, `build.rs`, `ui/theme.slint`, `src/config.rs`, `src/ipc.rs`, `src/single_instance.rs`, `src/format.rs`, `README.md`, and `installer/NetSpeedMonitor.iss`.
   - Set exact metadata everywhere:
     - `AppName`: `NetSpeed Monitor`
     - `Version`: `1.0.0` (`1,0,0,0` / `"1.0.0.0"`)
     - `Publisher` / `CompanyName`: `Jinsu J`
     - `LegalCopyright`: `Copyright (c) 2026 Jinsu J`
     - `Executable`: `netspeed.exe`
     - `Description`: `Live Network Speed in taskbar or floating widget & Data Usage Tracker`
2. **Microsoft Store (`--features msstore`) Feature Gate (`Cargo.toml`, `src/updater.rs`, `src/dashboard/mod.rs`, `ui/system_settings.slint`):**
   - Add `[features] msstore = []` in `Cargo.toml`.
   - When compiled with `--features msstore`, the in-app GitHub Releases auto-updater checks and UI update controls are cleanly disabled (Microsoft Store policy 10.2.2 compliance — Store handles updates natively!), while standard GitHub builds retain the hardened 7-day throttled updater.
3. **v1.0.0 Inno Setup Installer (`installer/NetSpeedMonitor.iss`, `scripts/build_installer.ps1`):**
   - `AppName=NetSpeed Monitor`, `AppVersion=1.0.0`, `AppPublisher=Jinsu J`
   - `AppPublisherURL=https://github.com/jinsu-2005`
   - `AppSupportURL=https://github.com/jinsu-2005/NetSpeed-Monitor/issues`
   - `AppUpdatesURL=https://jinsu-2005.github.io/NetSpeed-Monitor/`
   - `OutputBaseFilename=NetSpeed-Monitor-Setup-1.0.0`
   - `DefaultDirName={localappdata}\Programs\NetSpeed Monitor` + `[Dirs] Name: "{app}"; Permissions: users-modify`
   - Preserves `data\*.db` and `data\config.toml` across upgrades; supports `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART`; Start Menu shortcut checked by default; Start with Windows launches ONLY `netspeed.exe --bar`; silent relaunch preserves `NetSpeedMonitorBar` elevated task if registered.
4. **Update Local `README.md`:** Align cleanly to v1.0.0 (Fluent 2 design, 4-DB architecture, new Display Format rules, `--diagnose`, v1.0.0 install instructions — local file update only, no Git push).
5. **15-Language i18n Audit (`src/i18n.rs`):** Update all new strings (`Hide Kbps`, `Show bytes (B/s)`, `Hide KB/s`, `Hide widget when network is off`, `Live Active Apps`, `Sync widget colors with theme`, `Enable Elevated Service`, `Restart Elevated`) across all 15 languages.

---

## 5. Comprehensive Verification & Automated Test Matrix (Post-Approval)

1. `cargo build --release` — **0 errors, 0 warnings** (plus `cargo check --features msstore` verified clean).
2. `cargo test --release` covering:
   - `format`: Auto Bits (`<100 Kbps -> Kbps`, `>=100 Kbps -> Mbps`, `>=1000 Mbps -> Gbps`, never raw `bps`, `Hide Kbps`), Auto Bytes (default `KB/s` floor, `Show bytes (B/s)`, `Hide KB/s`), default OFF `<0.1 idle threshold`, Fixed modes, Speed Color tiers.
   - `db::live_db`: Ring-buffer batching, 30s flush semantics, retention auto-pruning (`60m` & custom `180m`), instant reload.
   - `db::apps_db` + `db::network_db`: Synchronized Wi-Fi Networks + App Usage Breakdown click filtering for exact hourly/daily/monthly buckets, plus unselected whole-period totals.
   - `dashboard::chart_render`: Exact `PlotRect` hit-testing + strict 0-byte bar hover/click rejection.
   - `bar::docking`: Complete Windows 11 Quick Settings / Shell overlay whitelist + network-off auto-hide helper.
   - `ipc` + `single_instance`: Cross-integrity Mutex (`GA`) & Pipe (`GRGW`) SDDL descriptor validation + roundtrip.
   - `config` + `i18n` + `updater`: All 8 new Fluent 2 themes contrast & whisper-thin border checks, v1.0.0 version metadata, 15 languages non-empty, Store feature gate, PE `MZ` + `>1 MB` validation.
3. Compile `dist\NetSpeed-Monitor-Setup-1.0.0.exe` via `ISCC.exe` and inspect `netspeed.exe --diagnose` + Slint layouts, then deliver a focused manual Windows 11 verification checklist.
