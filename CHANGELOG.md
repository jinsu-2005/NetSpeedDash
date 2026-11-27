# Changelog

All notable releases of **NetSpeedDash** are documented here.

## [1.0.0] — 2026-11-27

### Initial Flagship Release
- **Strict Dual-Binary Architecture:** Dedicated ultra-lean `netspeeddash-widget.exe` (`NetSpeedDash Widget` in Task Manager, ~13 MB RAM, 0% idle GPU) for always-on taskbar/floating speed monitoring, paired with on-demand `netspeeddash.exe` (`NetSpeedDash`) for Fluent 2 analytics and settings.
- **Windows 11 Taskbar & Floating Speed Widget:** Native Win32 + lazily loaded Direct2D Software (`0%` GPU) & DirectWrite (`Segoe UI Variable`, tabular figures) default renderer with an optional **Ultra RAM Optimization for Widget** pure-CPU mode (~1 MB), pure-Win32 tray-aware docking, fullscreen & offline auto-hide, 22 arrow styles + custom icons, 18 interface languages with zero-tofu Windows 11 font fallback, and Fluent 2 acrylic context menu.
- **Live Monitor & Full-Screen View:** Real-time Download/Upload sparklines, `Total Today` comparison card, multi-range live bandwidth graph (`Last 60s`, `Last 5 Min`, `Last 15 Min`, `Last 1 Hour`, `Custom 1–180m`), Wi-Fi signal strength, link speed, local IPv4, and latency.
- **100% Local Data Usage Analytics:** `App Tracker` (Year / Month / Week / Day drill-downs per Wi-Fi SSID using location-free `WlanConnectionProfileDetails` resolution), `Windows Tracker (30 Days)` (SRUM-backed `Today` / `7 Days` / `30 Days` with smart empty-network fallback), `Live Active Apps`, CSV export, and unified single-toggle Per-App tracking (0% overhead when OFF).
- **Built-In Speed Test:** Cloudflare Edge ping, jitter, download, and upload tests with persistent local history.
- **Dual-Track Distribution & Governance:** Published for both **Microsoft Store (`MSIX`)** (`--features msstore` compliance) and **Direct Releases** (Inno Setup `NetSpeedDash-Setup-1.0.0.exe` + `NetSpeedDash-Portable-1.0.0-x64.zip` + 2-pass SignPath Foundation CI/CD pipeline), released under **GNU GPL-3.0 + Brand Notice** (`LICENSE` + `LICENSE-brand.txt`).
