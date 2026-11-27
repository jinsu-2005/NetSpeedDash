<div align="center">
  <img src="docs/assets/logo.svg" alt="NetSpeedDash Logo" width="76" height="76">
  <h1>NetSpeedDash</h1>
  <p><strong>Ultra-light Windows 11 taskbar &amp; floating network speed monitor with 100% local Wi-Fi and per-app data usage analytics.</strong></p>

  <p>
    <a href="https://github.com/jinsu-2005/NetSpeedDash/releases/latest"><img src="https://img.shields.io/badge/release-v1.0.0-38bdf8?style=flat-square" alt="Release v1.0.0"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2011%20x64-0078d4?style=flat-square" alt="Windows 11 x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0%20%2B%20Brand%20Notice-34d399?style=flat-square" alt="GPL-3.0 + Brand Notice"></a>
    <a href="https://jinsu-2005.github.io/NetSpeedDash/"><img src="https://img.shields.io/badge/website-GitHub%20Pages-6366f1?style=flat-square" alt="Website"></a>
    <a href="CODE_SIGNING_POLICY.md"><img src="https://img.shields.io/badge/signing-SignPath%20Foundation-10b981?style=flat-square" alt="Code Signing Policy"></a>
  </p>

  <p>
    <a href="https://jinsu-2005.github.io/NetSpeedDash/">Website</a> &bull;
    <a href="#download">Download</a> &bull;
    <a href="#screenshots">Screenshots</a> &bull;
    <a href="#highlights">Features</a> &bull;
    <a href="#code-signing-policy">Code Signing Policy</a> &bull;
    <a href="PRIVACY.md">Privacy Policy</a>
  </p>
</div>

---

## Download

NetSpeedDash uses a **Dual-Track Windows 11 Distribution Strategy** so both Microsoft Store users and power users / LTSC / debloated Windows PCs get an ideal build:

| Distribution Track | Package | Best For | Signing & Updates |
| :--- | :--- | :--- | :--- |
| **Track 1 — Microsoft Store** | **Store App (`MSIX`)** *(Submission in progress — link placeholder)* | Everyday Windows 11 users | Signed & auto-updated by Microsoft Store |
| **Track 2 — Direct Installer** | [`NetSpeedDash-Setup-1.0.0.exe`](https://github.com/jinsu-2005/NetSpeedDash/releases/latest) | Non-Store Windows 11, LTSC, enterprise & power users | [SignPath Foundation](CODE_SIGNING_POLICY.md) 2-pass CI pipeline + `SHA256SUMS.txt` |
| **Track 2 — Portable Archive** | [`NetSpeedDash-Portable-1.0.0-x64.zip`](https://github.com/jinsu-2005/NetSpeedDash/releases/latest) | Zero-install USB / portable setups | Contains signed binaries + portable `data/` folder |
| **Track 2 — WinGet** | `winget install JinsuJ.NetSpeedDash` *(manifest pending `v1.0.0`)* | CLI automation | Points directly to signed GitHub Release installer |

> For SHA-256 verification and signature checks, inspect [`SHA256SUMS.txt`](https://github.com/jinsu-2005/NetSpeedDash/releases/latest) and the [Code signing policy](#code-signing-policy) below.

---

## Screenshots

> Real desktop screenshots are being staged in [`docs/screenshots/`](docs/screenshots/README.md). Drop the matching PNG files into `docs/screenshots/` and they appear automatically across both GitHub and the website.

| Live Monitor & Speed Graph | Data Usage (Wi-Fi & Per-App) |
| :---: | :---: |
| ![Live Monitor](docs/screenshots/live_monitor.png) | ![Data Usage](docs/screenshots/data_usage.png) |

| Windows 11 Taskbar & Floating Widget | Appearance & Theme Studio | Built-In Speed Test |
| :---: | :---: | :---: |
| ![Taskbar Widget](docs/screenshots/taskbar_widget.png) | ![Appearance Customizer](docs/screenshots/appearance.png) | ![Speed Test](docs/screenshots/speed_test.png) |

---

## Highlights

- **Ultra-Lightweight Dual-Binary Widget (`netspeeddash-widget.exe`):** Runs cleanly without initializing heavy UI frameworks (~13 MB RAM, 0% idle GPU, or ~1 MB with optional **Ultra RAM Optimization for Widget** enabled).
- **Crisp Windows 11 Typography & Docking:** Lazily loads Direct2D Software (`0%` GPU) + DirectWrite (`Segoe UI Variable`, tabular digits) by default, docks neatly beside the Windows 11 system tray (`TrayNotifyWnd`), handles Start/Search/System Tray overlays cleanly, and switches smoothly to a draggable floating pill or glass card.
- **On-Demand Fluent 2 Dashboard (`netspeeddash.exe`):** Opens only when launched from the widget or Start Menu and exits cleanly on close — freeing 100% of dashboard memory.
- **Live Monitor:** Real-time download/upload speed charts (`60s`, `5m`, `15m`, `1h`, or custom `1–180m`) with `Full Screen` mode, Wi-Fi signal strength, link speed, local IPv4, and latency.
- **100% Local Data Usage Tracking:**
  - **App Tracker:** Hourly, daily, weekly, monthly, and yearly history per Wi-Fi SSID with double-click drill-downs.
  - **Windows Tracker (30 Days):** Reads Windows' built-in SRUM counters (`Today`, `7 Days`, `30 Days`) with smart `All Networks` fallback.
  - **Live Active Apps & Per-App Breakdown:** Optional one-toggle real-time per-app tracking (0% overhead when OFF).
- **Built-In Speed Test & Deep Personalization:** Cloudflare Edge speed tests, 22 arrow styles + custom icons, 16 Dark & Light themes, Windows 11 Mica/Acrylic/Solid backdrops, Colorful & Monochrome icons, and 18 languages.
- **Zero Telemetry:** All preferences and SQLite databases stay locally in `<install_dir>\data\` (or `%LOCALAPPDATA%\NetSpeedDash\data\`).

---

## Command-Line Modes

| Binary & Arguments | Behavior |
| :--- | :--- |
| `netspeeddash-widget.exe` | Starts the always-on taskbar / floating widget |
| `netspeeddash.exe --dashboard` | Opens the on-demand Dashboard (Live Monitor tab) |
| `netspeeddash.exe --usage` | Opens directly to Data Usage |
| `netspeeddash.exe --speedtest` | Opens directly to Speed Test |
| `netspeeddash.exe --settings` | Opens directly to Settings & Customization |
| `netspeeddash.exe --diagnose` | Prints runtime, IPC, adapter, and local storage health |

---

## Building from Source (Windows 11 x64)

Prerequisites: **Rust (`x86_64-pc-windows-msvc`)** via [rustup.rs](https://rustup.rs/), MSVC Build Tools, and optionally [Inno Setup 6](https://jrsoftware.org/isinfo.php) + Windows SDK (`makeappx.exe`).

```powershell
# 1. Default release binaries (netspeeddash.exe + netspeeddash-widget.exe) + test suite
cargo build --release
cargo test --release

# 2. Microsoft Store MSIX build check (disables external updater & UAC task scheduling)
cargo check --features msstore --bins

# 3. Inno Setup installer -> dist\NetSpeedDash-Setup-1.0.0.exe
.\scripts\build_installer.ps1

# 4. Microsoft Store MSIX package -> dist\NetSpeedDash-1.0.0-x64.msix
.\packaging\msix\build-msix.ps1
```

---

## Code signing policy

Free code signing provided by SignPath.io, certificate by SignPath Foundation

- **Committers and reviewers:** [Jinsu J (`@jinsu-2005`)](https://github.com/jinsu-2005)
- **Approvers:** [Jinsu J (`@jinsu-2005`)](https://github.com/jinsu-2005)
- **Privacy Policy:** This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. See [PRIVACY.md](PRIVACY.md) and <https://jinsu-2005.github.io/NetSpeedDash/privacy.html>.
- **Full Policy & Verification Steps:** See [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) and [`https://jinsu-2005.github.io/NetSpeedDash/code-signing.html`](https://jinsu-2005.github.io/NetSpeedDash/code-signing.html).

---

## License & Brand Notice

- **Source Code:** Licensed under the **GNU General Public License v3.0** — see [LICENSE](LICENSE).
- **Name, Logo & Icons:** Protected under the separate **Trademark & Brand Notice** — see [LICENSE-brand.txt](LICENSE-brand.txt).
- **Copyright © 2026 Jinsu J.**
