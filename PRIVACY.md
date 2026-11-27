# Privacy Policy — NetSpeedDash

**Effective Date:** November 27, 2026  
**Publisher:** Jinsu J (`@jinsu-2005`)  
**Website:** <https://jinsu-2005.github.io/NetSpeedDash/privacy.html>

> This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it

## 1. Zero Data Collection

NetSpeedDash does **not** collect, transmit, sell, rent, or share any personal information, browsing activity, Wi-Fi SSID names, installed application lists, per-app usage totals, IP addresses, hardware identifiers, crash reports, or usage analytics.

## 2. 100% Local Data Storage

All configuration preferences (`config.toml`) and SQLite databases (`network_usage.db`, `apps_usage.db`, `windows_usage.db`, `live_history.db`, `speedtest_history.db`) are stored exclusively on your local Windows PC inside `<install_dir>\data\` (or `%LOCALAPPDATA%\NetSpeedDash\data\` when installed in a read-only directory such as `WindowsApps`).

You have full control over your data:
- Export usage reports to CSV at any time from **Data Usage**.
- Clear local history or disable tracking toggles at any time in **Settings**.
- Uninstalling NetSpeedDash prompts cleanly whether to delete your local data folder as well.

## 3. Windows Permissions & Capabilities Notice

- **Network & Wi-Fi Read Access (`GetIfTable2`, `NetworkInformation`, `WlanApi`):** Used locally to measure interface speeds, resolve active Wi-Fi signal/SSID for display, and read Windows' local 30-day SRUM usage counters.
- **Full Trust (`runFullTrust` in Microsoft Store builds):** Required solely to run desktop Win32 taskbar docking, Direct2D rendering, `GetIfTable2`, local SQLite storage, and local SRUM APIs.
- **Optional Elevated Per-App Tracking (`NetSpeedDashBar`, GitHub Releases build only):** Opt-in kernel ETW network session (`Microsoft-Windows-Kernel-Network`) runs strictly locally on your machine with one-time UAC consent, starts with 0% overhead when OFF, and removes its scheduled task automatically on uninstall.

## 4. External Network Requests (Strictly User-Initiated / Optional)

NetSpeedDash contacts external servers only for two explicit features:

1. **Built-in Speed Test:** When you manually click **Start Test**, NetSpeedDash exchanges temporary throughput probe data with Cloudflare's public Speed Test edge network (`speed.cloudflare.com`, governed by [Cloudflare's Privacy Policy](https://www.cloudflare.com/privacypolicy/)) to compute ping, jitter, download, and upload speeds.
2. **Optional Update Check (Direct GitHub Releases build only):** When you click **Check for updates** or leave **Check for updates when opening dashboard** enabled, the on-demand Dashboard queries GitHub's public Releases API (`api.github.com/repos/jinsu-2005/NetSpeedDash/releases/latest`, governed by the [GitHub Privacy Statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement)). The always-on taskbar widget never performs update checks, and **Microsoft Store (`MSIX`) builds disable external update checking completely**.

## 5. Contact

Questions or privacy inquiries can be opened via [GitHub Issues](https://github.com/jinsu-2005/NetSpeedDash/issues) or [GitHub Security Advisories](https://github.com/jinsu-2005/NetSpeedDash/security/advisories/new).
