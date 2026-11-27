# Microsoft Partner Center Store Listing & Certification Kit — NetSpeedDash (`v1.0.0`)

Prepared strictly in accordance with **Microsoft Store Policies** (`learn.microsoft.com`, v7.20) for an **Individual / Personal Developer** publishing a packaged Windows 11 desktop app (`MSIX`, `runFullTrust`).

---

## 1. App Identity & Package Configuration

- **Reserve App Name:** `NetSpeedDash`
- **Distribution Track:** Microsoft Store (`MSIX or PWA app`)
- **Target Architecture:** `x64` (`Windows.Desktop`, MinVersion `10.0.19041.0`, MaxVersionTested `10.0.22621.0`)
- **Primary `<Application>` Entry:** `netspeeddash.exe` (`uap10:RuntimeBehavior="packagedClassicApp"`, `uap10:TrustLevel="mediumIL"`)
- **Bundled Taskbar Widget Executable:** `netspeeddash-widget.exe` (launched on demand by `netspeeddash.exe` and registered with native `desktop:StartupTask` + `uap5:AppExecutionAlias`)
- **Capabilities:** `<rescap:Capability Name="runFullTrust" />`

### Rebuilding the Exact Partner Center MSIX

Once you copy **Package/Identity/Name**, **Package/Identity/Publisher**, and **Package/Properties/PublisherDisplayName** from Partner Center → *Product management* → *Product identity*:

```powershell
.\packaging\msix\build-msix.ps1 `
  -Version "1.0.0" `
  -IdentityName "<PartnerCenter.PackageIdentityName>" `
  -Publisher "<PartnerCenter.PublisherDN>" `
  -PublisherDisplayName "Jinsu J"
```

---

## 2. Properties & Required Policy URLs

- **Category:** `Utilities & tools` (Subcategory: `System utilities`)
- **Privacy Policy URL (Mandatory under Policy 10.5.1 for Win32/Desktop Bridge):**
  `https://jinsu-2005.github.io/NetSpeedDash/privacy.html`
- **Support / Website URL:**
  `https://jinsu-2005.github.io/NetSpeedDash/`
- **Support Email / Contact Info:** Your Partner Center verified email or GitHub Issues link (`https://github.com/jinsu-2005/NetSpeedDash/issues`)
- **Copyright / Trademark Info (max 200 chars):**
  `Copyright (c) 2026 Jinsu J. Source licensed under GPL-3.0; NetSpeedDash brand assets reserved.`
- **Additional License Terms URL:**
  `https://github.com/jinsu-2005/NetSpeedDash/blob/main/LICENSE`

---

## 3. Store Listing Copy (Strict Microsoft Character Limits Verified)

### Short Description *(max 1,000 chars; kept under 270 chars so Store cards never truncate)*
```text
Ultra-light Windows 11 taskbar and floating network speed monitor with live bandwidth graphs, 100% local Wi-Fi data usage history, built-in speed test, and zero telemetry.
```
*(177 characters)*

### Description *(required; max 10,000 chars; plain text only — no HTML, no code snippets, no raw URLs)*
```text
NetSpeedDash is a free, open-source network speed monitor built specifically for Windows 11. It places a clean, easy-to-read live upload and download speed indicator directly beside your system tray or floating anywhere on screen, paired with an on-demand dashboard for bandwidth analytics and customization.

Built with a two-part architecture for maximum responsiveness and minimal memory use, the taskbar widget runs lightly on its own without keeping heavy dashboard UI windows in memory. Closing the dashboard completely exits its interface while keeping the taskbar speed meter running smoothly.

Taskbar and Floating Widget
- Docks neatly beside the Windows 11 system tray, adapting cleanly when tray icons expand or collapse.
- Handles Start Menu, Search, Quick Settings, and fullscreen apps reliably without interfering with taskbar clicks.
- Switch anytime between Compact 2-Line Stacked mode, 1-Line Horizontal Inline mode, or a draggable Floating Pill and Floating Glass Card with mini sparklines.
- Renders sharp, crystal-clear Windows 11 typography at < 3 MB RAM with 0% idle GPU by default, with an optional Ultra RAM Optimization mode (~1 MB RAM) for an ultra-low memory footprint.

Real-Time Live Monitor
- Inspect live download and upload throughput graphs across Last 60s, Last 5 Min, Last 15 Min, Last 1 Hour, or custom ranges from 1 to 180 minutes, including Full Screen view.
- View today totals, active adapter metrics, Wi-Fi signal strength, link speed, local IP address, and ping latency at a glance.

100% Local Data Usage Analytics
- App Tracker records hourly, daily, weekly, monthly, and yearly data usage per Wi-Fi network with interactive bar slicing and drill-downs.
- Windows Tracker reads Windows' native 30-day network usage store across Today, 7 Days, and 30 Days with automatic All Networks fallback when switching ranges.
- Export usage reports to clean CSV files anytime.

Built-In Speed Test and Customization
- Run manual download, upload, ping, and jitter speed tests directly inside the dashboard with persistent local test history.
- Customize with 22 vector arrow packs, custom arrow icon uploads, 16 Dark and Light color themes, Mica/Acrylic/Solid backdrops, speed color tiers, flexible unit modes, 18 interface languages, and regional date/time formatting.

Privacy First
All settings, logs, and usage databases remain 100% locally on your Windows PC. NetSpeedDash includes zero ads, zero analytics, and zero background telemetry.
```

### Product Features *(up to 20 items, max 200 chars each — paste one line per box, without manual bullets)*
1. `Always-on Windows 11 taskbar speed widget with < 3 MB RAM (~1 MB Ultra RAM) and 0% idle GPU`
2. `On-demand Fluent 2 dashboard that frees 100% of dashboard memory when closed`
3. `Floating compact pill and draggable glass card with live mini sparklines`
4. `Live throughput graphs (60s, 5m, 15m, 1h, custom) with Full Screen mode`
5. `100% local Wi-Fi data usage history (Day, Week, Month, Year drill-downs)`
6. `Windows 30-day network usage viewer with CSV report export`
7. `Built-in speed test measuring download, upload, ping, and jitter`
8. `22 vector arrow packs, 16 Dark & Light themes, Mica & Acrylic glass backdrops`
9. `18 interface languages, flexible unit modes, and zero ads or telemetry`

### What's New *(leave blank on initial v1.0.0 submission; use below for future updates, max 1,500 chars)*
```text
Initial v1.0.0 Windows 11 release featuring a featherlight < 3 MB RAM taskbar speed widget (0% idle GPU), optional Ultra RAM Optimization mode (~1 MB RAM), 18 built-in offline languages, 16 themes, Start/Search/Tray Z-order improvements, and improved Windows Tracker empty-network fallback.
```

### Search Terms *(7 keywords, max 40 chars each, <= 21 words total)*
1. `network speed`
2. `taskbar meter`
3. `bandwidth monitor`
4. `data usage`
5. `wifi tracker`
6. `internet speed`
7. `speed test`

---

## 4. System Requirements & Assets Checklist

- **Architecture:** x64 (Windows 11)
- **OS Minimum:** Windows 10 version 2004 (Build 19041) / Recommended: Windows 11 (22H2 or later)
- **Store Tile Icon (`300x300` PNG):** `packaging/msix/Assets/StoreTile-300x300.png`
- **Desktop Screenshots (`>= 1366x768` PNG for Partner Center upload, derived from privacy-sanitized `docs/screenshots/`):**
  - `live_monitor.webp`, `data_usage.webp`, `windows_tracker.webp`, `taskbar_widget.webp`, `floating_widget.webp`, `appearance.webp`, `themes.webp`, `speed_test.webp`, `ram_footprint.webp`

---

## 5. IARC Age Rating Questionnaire Answers

Select **Utility, productivity, modeling, or software creation** (Non-game Utility):
- Violence / Fear / Sexuality / Gambling / Drugs / Coarse Language: **No**
- User-generated content sharing / user-to-user communication: **No**
- Shares user personal info or physical location with third parties: **No**
- Purchases / In-app offers / Cryptocurrencies: **No**
- External browser links: **Yes** (documentation / privacy policy / open-source repository links in About only; all standard Safe/Informational)
- Expected Rating: **3+ / Everyone (PEGI 3 / ESRB Everyone)**

---

## 6. Submission Options — Restricted Capability Justification (`runFullTrust`) & Certification Notes

### Justification for `runFullTrust` *(paste verbatim in Partner Center > Submission options)*
```text
NetSpeedDash requires the runFullTrust capability to operate its native Win32/Direct2D Windows 11 taskbar and floating network speed widget (netspeeddash-widget.exe) alongside its on-demand analytics dashboard (netspeeddash.exe). Specifically, the application uses standard desktop Win32 APIs not available inside a strict UWP sandbox:
1. Reading live network interface byte counters using GetIfTable2 (iphlpapi.dll) and enumerating active physical vs. VPN adapters.
2. Reading local Windows Wi-Fi signal strength and SSID display names via WlanApi (wlanapi.dll) and 30-day local Windows network usage statistics via WinRT Windows.Networking.Connectivity.NetworkInformation.
3. Positioning and rendering an interactive layered HWND widget (UpdateLayeredWindow, Direct2D/DirectWrite, DWM attributes, WinEvent hooks) neatly beside the Windows 11 taskbar tray (Shell_TrayWnd / TrayNotifyWnd) and registering its single desktop:StartupTask logon entry.
4. Storing user configuration (config.toml) and local SQLite usage databases strictly inside the user's AppData folder with Named Pipe IPC synchronizing settings between the dashboard and widget processes.

The Microsoft Store MSIX build disables external installers and GitHub auto-updating completely, contains zero self-elevation or UAC prompts, and collects zero telemetry.
```

### Notes for Certification *(paste in Partner Center > Submission options)*
```text
Testing & Architecture Notes:
1. NetSpeedDash consists of two signed desktop executables inside the MSIX package: netspeeddash.exe (the main Dashboard & Settings window) and netspeeddash-widget.exe (the lightweight taskbar/floating speed widget, also exposed via windows.startupTask and windows.appExecutionAlias).
2. Double-clicking the taskbar widget or selecting "Open Monitor" / "Data Usage" / "Speed Test" / "Appearance" from its right-click context menu launches or focuses the dashboard window. Closing the dashboard exits netspeeddash.exe cleanly while leaving the widget active.
3. External self-updating is completely compiled out (--features msstore) and all data remains locally in %LOCALAPPDATA%\NetSpeedDash\data\. No sign-in or test credentials are required.
4. Optional "Track per-app usage" in Settings only reads local kernel ETW session events if the user manually runs elevated; no UAC prompts or schtasks.exe calls are ever invoked by the Store package.
```
