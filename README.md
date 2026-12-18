<div align="center">

<a href="https://jinsu-2005.github.io/NetSpeedDash/">
  <img src="docs/assets/readme-hero.webp" alt="NetSpeedDash — Windows 11 Taskbar Screenshots &amp; Development Stack" width="100%">
</a>

<h1>NetSpeedDash — Windows 11 Taskbar &amp; Floating Network Speed Monitor</h1>

<p>
  Free, open-source Windows 11 taskbar &amp; floating internet speed meter (<strong>&lt;3 MB RAM</strong>, <strong>0% idle GPU</strong>) with 100% local Wi-Fi &amp; per-app data usage tracking, built-in speed test, 16 themes, and 18 offline languages.
</p>

<p>
  <a href="https://apps.microsoft.com/detail/9NQ01VDRCK4G"><img src="https://img.shields.io/badge/Microsoft%20Store-Available%20Now-0078d4?style=flat-square&logo=microsoftstore&logoColor=white" alt="Get from Microsoft Store"></a>
  <a href="https://github.com/jinsu-2005/NetSpeedDash/releases/latest"><img src="https://img.shields.io/badge/release-v1.0.1-38bdf8?style=flat-square&logo=github" alt="Release v1.0.1"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2011%20x64-0078d4?style=flat-square&logo=windows11&logoColor=white" alt="Windows 11 x64">
  <img src="https://img.shields.io/badge/built%20with-Rust-f97316?style=flat-square&logo=rust&logoColor=white" alt="Built with Rust">
  <a href="FEATURES.md#supported-languages-18-built-in-100-offline"><img src="https://img.shields.io/badge/languages-18%20offline-a78bfa?style=flat-square" alt="18 Offline Languages"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0%20%2B%20Brand%20Notice-34d399?style=flat-square" alt="GPL-3.0 + Brand Notice"></a>
  <a href="CODE_SIGNING_POLICY.md"><img src="https://img.shields.io/badge/signing-SignPath%20Foundation-10b981?style=flat-square" alt="Code Signing Policy"></a>
</p>

<p>
  <a href="https://jinsu-2005.github.io/NetSpeedDash/"><strong>Website</strong></a>
  &nbsp;&bull;&nbsp;
  <a href="https://apps.microsoft.com/detail/9NQ01VDRCK4G"><strong>Microsoft Store</strong></a>
  &nbsp;&bull;&nbsp;
  <a href="FEATURES.md"><strong>All Features &amp; Advantages</strong></a>
  &nbsp;&bull;&nbsp;
  <a href="#download">Download</a>
  &nbsp;&bull;&nbsp;
  <a href="#showcase">Showcase</a>
  &nbsp;&bull;&nbsp;
  <a href="#architecture">Architecture</a>
  &nbsp;&bull;&nbsp;
  <a href="#supported-languages">18 Languages</a>
  &nbsp;&bull;&nbsp;
  <a href="#building-from-source">Build</a>
  &nbsp;&bull;&nbsp;
  <a href="#code-signing-policy">Code Signing</a>
</p>

</div>

<br>

> **Looking for an easy, non-technical overview?** Read the complete visual guide in **[`FEATURES.md`](FEATURES.md)** covering every user-facing feature, all **18 languages**, all **16 themes**, all **22 icon styles**, and why NetSpeedDash stands out on Windows 11.

<br>
<img src="docs/assets/readme-divider.svg" alt="" width="100%">
<br>

## <a id="download"></a>Download

NetSpeedDash uses a **Dual-Track Windows 11 Distribution Strategy** so both Microsoft Store users and power users / LTSC / debloated Windows PCs get an ideal build:

<br>

| Distribution Track | Package | Best For | Signing &amp; Updates |
| :--- | :--- | :--- | :--- |
| **Track 1 — Microsoft Store** | [**Get from Microsoft Store**](https://apps.microsoft.com/detail/9NQ01VDRCK4G) *(ID: `9NQ01VDRCK4G`)* | Everyday Windows 11 users | Signed &amp; auto-updated by Microsoft Store |
| **Track 2 — Direct Installer** | [`NetSpeedDash-Setup-1.0.1.exe`](https://github.com/jinsu-2005/NetSpeedDash/releases/latest) | Non-Store Windows 11, LTSC, enterprise &amp; power users | [SignPath Foundation](CODE_SIGNING_POLICY.md) code signing + `SHA256SUMS.txt` |
| **Track 2 — Portable Archive** | [`NetSpeedDash-Portable-1.0.1-x64.zip`](https://github.com/jinsu-2005/NetSpeedDash/releases/latest) | Zero-install USB / portable setups | Contains release binaries + portable `data\` folder |
| **Track 2 — WinGet** | `winget install JinsuJ.NetSpeedDash` *(manifest pending)* | Automated terminal installs | Points directly to signed GitHub Release installer |

> Verify SHA-256 checksums anytime with [`SHA256SUMS.txt`](https://github.com/jinsu-2005/NetSpeedDash/releases/latest) and inspect the [Code signing policy](#code-signing-policy) below.

<br>
<img src="docs/assets/readme-divider.svg" alt="" width="100%">
<br>

## <a id="showcase"></a>Screenshots &amp; Visual Showcase

<div align="center">

### 1. Windows 11 Taskbar Dock &amp; Floating Widgets

<table>
  <tr>
    <td align="center" width="38%">
      <img src="docs/screenshots/taskbar_widget.webp" alt="Dark Windows 11 taskbar docked speed widget with speed-reactive glow" width="320">
      <br><sub><strong>Speed-Reactive Glow Dock</strong> — Highlights burst speeds</sub>
    </td>
    <td align="center" width="38%">
      <img src="docs/screenshots/taskbar_bars.webp" alt="Dark Windows 11 taskbar docked speed widget with Signal Bars icon pack" width="315">
      <br><sub><strong>Signal Bars Dock</strong> — 22 built-in icon styles</sub>
    </td>
    <td align="center" width="24%">
      <img src="docs/screenshots/floating_widget.webp" alt="Draggable floating Glass Card speed widget with mini sparkline" width="185">
      <br><sub><strong>Floating Glass Card</strong></sub>
    </td>
  </tr>
  <tr>
    <td align="center" colspan="3">
      <img src="docs/screenshots/taskbar_light.webp" alt="Light Windows 11 taskbar docked speed widget" width="330">
      <br><sub><strong>Light Taskbar Dock</strong> — Auto-adapts to Windows Light &amp; Dark taskbars</sub>
    </td>
  </tr>
</table>

<br>

### 2. Local Data Usage Graphs &amp; Per-App Analytics

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/data_usage.webp" alt="App Tracker hourly stacked usage bars and per-app breakdown" width="100%">
      <br><sub><strong>App Tracker</strong> — Hourly bars, Wi-Fi breakdown &amp; per-app usage</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/windows_tracker.webp" alt="Windows 30-day Wi-Fi usage tracker in Fluent Light mode" width="100%">
      <br><sub><strong>Windows Tracker (30 Days)</strong> — System-wide Wi-Fi history &amp; CSV export</sub>
    </td>
  </tr>
</table>

<br>

### 3. Live Monitor Graphs, Speed Test, Customization &amp; Footprint

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/live_monitor.webp" alt="NetSpeedDash Live Monitor Dark showing real-time download and upload speed graphs" width="100%">
      <br><sub><strong>Live Monitor (Dark)</strong> — Real-time bandwidth splines &amp; Wi-Fi signal</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/live_monitor_light.webp" alt="NetSpeedDash Live Monitor Light in Fluent Paper mode" width="100%">
      <br><sub><strong>Live Monitor (Light)</strong> — Clean Fluent Paper dashboard theme</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/speed_test.webp" alt="Built-in speed test showing download, upload, ping, and jitter" width="100%">
      <br><sub><strong>Built-In Speed Test</strong> — Download, upload, ping &amp; local history</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/themes.webp" alt="Theme Studio showing 16 Dark and Light themes and backdrop controls" width="100%">
      <br><sub><strong>Theme Studio</strong> — 16 Dark &amp; Light themes with Mica, Acrylic &amp; Solid</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/appearance.webp" alt="Widget Appearance settings with 22 arrow icon styles and typography controls" width="100%">
      <br><sub><strong>Widget Appearance</strong> — 22 arrow styles, fonts, custom colors &amp; glow</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/ram_footprint.webp" alt="Windows 11 Task Manager confirming 2.7 MB RAM, 0% CPU, and 0% GPU" width="100%">
      <br><sub><strong>Verified Footprint</strong> — &lt; 3 MB RAM, 0% CPU &amp; 0% idle GPU in Task Manager</sub>
    </td>
  </tr>
</table>

</div>

<br>
<img src="docs/assets/readme-divider.svg" alt="" width="100%">
<br>

## <a id="highlights"></a>Why NetSpeedDash?

| Area | What You Get | Full Details |
| :--- | :--- | :--- |
| **Taskbar &amp; Floating Widget** | Native taskbar dock beside your clock plus draggable **Compact Pill**, **Horizontal Bar**, and **Glass Card** floating styles, lock &amp; click-through (`Ctrl` override), fullscreen/offline auto-hide, **&lt; 3 MB RAM** default (**~1 MB Ultra RAM** mode), and **0% idle GPU**. | [Widget Features](FEATURES.md#1-always-on-taskbar--floating-widget) |
| **Local Usage Analytics** | **App Tracker** (`Day`, `Week`, `Month`, `Year` per Wi-Fi network), **Windows Tracker (30 Days)** (`Today`, `7 Days`, `30 Days` with smart empty-network fallback), opt-in **Per-App Breakdown** + **Live Active Apps**, and **CSV export**. | [Usage Analytics](FEATURES.md#2-100-local-data-usage-analytics) |
| **Live Monitor** | Smooth real-time Download &amp; Upload curves (`Last 60s`, `3m`, `5m`, `60m`, `Custom 1–180m`), hover inspection card, peak speeds, *Total Today* vs. yesterday comparison, **Full Screen** mode, and Location-free Wi-Fi name + signal bars. | [Live Monitor](FEATURES.md#3-live-monitor--real-time-bandwidth-graph) |
| **Built-In Speed Test** | One-click download, upload, ping, and jitter tests with live speedometer dial, waveform, and persistent local test history. | [Speed Test](FEATURES.md#4-built-in-speed-test) |
| **Deep Personalization** | **16 Dark &amp; Light themes** + Custom Theme import/export, Windows 11 **Mica / Acrylic / Solid** surfaces, **22 arrow styles** + custom icons, **Speed Color Coding**, **11 curated fonts**, and separate Light/Dark taskbar palettes. | [Customization](FEATURES.md#5-appearance-icon-styles--theme-studio) |
| **Zero Telemetry &amp; Privacy** | No accounts, no ads, no cloud sync, no background telemetry. Preferences and usage history live strictly on your PC. | [FEATURES.md](FEATURES.md#why-netspeeddash-is-the-best-network-monitor-for-windows-11) &bull; [PRIVACY.md](PRIVACY.md) |

<br>
<img src="docs/assets/readme-divider.svg" alt="" width="100%">
<br>

## <a id="architecture"></a>Dual-Binary Architecture &amp; Development Stack

<div align="center">
  <img src="docs/assets/readme-architecture.svg" alt="NetSpeedDash Dual-Binary Lazy Activation Architecture" width="100%">
</div>

<br>

- **`netspeeddash-widget.exe` (Always-On Overlay):** Starts cleanly in bare Win32 without loading Slint, Skia, or `egui` — keeping memory **< 3 MB RAM** (`0%` idle GPU) with lazily loaded **Direct2D + DirectWrite**, or **~1 MB RAM** when **Ultra RAM Optimization for Widget** is active.
- **`netspeeddash.exe` (On-Demand Dashboard):** Launched only on double-click or menu click and terminates completely on close, freeing **100%** of dashboard RAM.
- **Development Stack:** Built in **Rust (2021)** for native `x86_64` Windows 11 using **Win32 / Direct2D / DirectWrite**, **Slint 1.19 + Skia**, **`egui` + `tiny-skia`**, **SQLite WAL**, **Named-Pipe IPC**, and **WinRT / ETW / IP Helper** telemetry.

<br>
<img src="docs/assets/readme-divider.svg" alt="" width="100%">
<br>

## <a id="supported-languages"></a>Supported Languages (18 Built-In, 100% Offline)

All dashboard screens, tooltips, settings, and the widget context menu ship **100% bundled offline** across **18 languages** with automatic Windows locale detection and native zero-tofu script font fallback (Simplified/Traditional Chinese, Japanese, Korean, Tamil, Hindi, Cyrillic, and Central European diacritics render cleanly even when Latin display fonts like *Bahnschrift* are selected).

<br>

| # | Language | Native Name | Locale Code | # | Language | Native Name | Locale Code |
| :---: | :--- | :--- | :---: | :---: | :--- | :--- | :---: |
| 1 | English | English | `en` | 10 | Korean | 한국어 | `ko-KR` |
| 2 | Chinese (Simplified) | 简体中文 | `zh-CN` | 11 | Turkish | Türkçe | `tr-TR` |
| 3 | Russian | Русский | `ru-RU` | 12 | Chinese (Traditional) | 繁體中文 | `zh-TW` |
| 4 | Spanish | Español | `es-ES` | 13 | Italian | Italiano | `it-IT` |
| 5 | Portuguese (Brazil) | Português (Brasil) | `pt-BR` | 14 | Hungarian | Magyar | `hu-HU` |
| 6 | German | Deutsch | `de-DE` | 15 | Dutch | Nederlands | `nl-NL` |
| 7 | Japanese | 日本語 | `ja-JP` | 16 | Tamil | தமிழ் | `ta-IN` |
| 8 | French | Français | `fr-FR` | 17 | Hindi | हिन्दी | `hi-IN` |
| 9 | Polish | Polski | `pl-PL` | 18 | Slovenian | Slovenščina | `sl-SI` |

> See **[`FEATURES.md`](FEATURES.md#supported-languages-18-built-in-100-offline)** for full localization details and how NetSpeedDash handles mixed-script fonts cleanly.

<br>
<img src="docs/assets/readme-divider.svg" alt="" width="100%">
<br>

## <a id="command-line"></a>Command-Line Modes

| Binary &amp; Arguments | Behavior |
| :--- | :--- |
| `netspeeddash-widget.exe` | Starts the always-on taskbar / floating speed widget |
| `netspeeddash.exe --dashboard` | Opens the on-demand Dashboard (Live Monitor tab) |
| `netspeeddash.exe --usage` | Opens directly to Data Usage analytics |
| `netspeeddash.exe --speedtest` | Opens directly to the Speed Test tab |
| `netspeeddash.exe --settings` | Opens directly to Appearance &amp; Customization |
| `netspeeddash.exe --tab=system` | Opens directly to System Settings &amp; Language |
| `netspeeddash.exe --diagnose` | Prints runtime, IPC, adapter, and local storage health |

<br>

## <a id="building-from-source"></a>Building from Source (Windows 11 x64)

Prerequisites: **Rust (`x86_64-pc-windows-msvc`)** via [rustup.rs](https://rustup.rs/), MSVC Build Tools, and optionally [Inno Setup 6](https://jrsoftware.org/isinfo.php) + Windows SDK (`makeappx.exe`).

```powershell
# 1. Default release binaries (netspeeddash.exe + netspeeddash-widget.exe) + test suite
cargo build --release
cargo test --release

# 2. Microsoft Store MSIX build verification (disables external updater & UAC task scheduling)
cargo check --features msstore --bins

# 3. Inno Setup installer -> dist\NetSpeedDash-Setup-1.0.1.exe
.\scripts\build_installer.ps1

# 4. Microsoft Store MSIX package -> dist\NetSpeedDash-1.0.1-x64.msix
.\packaging\msix\build-msix.ps1
```

<br>
<img src="docs/assets/readme-divider.svg" alt="" width="100%">
<br>

## <a id="code-signing-policy"></a>Code signing policy

Free code signing provided by SignPath.io, certificate by SignPath Foundation

- **Committers and reviewers:** [Jinsu J (`@jinsu-2005`)](https://github.com/jinsu-2005)
- **Approvers:** [Jinsu J (`@jinsu-2005`)](https://github.com/jinsu-2005)
- **Privacy Policy:** This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. See [PRIVACY.md](PRIVACY.md) and <https://jinsu-2005.github.io/NetSpeedDash/privacy.html>.
- **Full Policy &amp; Verification Steps:** See [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) and [`https://jinsu-2005.github.io/NetSpeedDash/code-signing.html`](https://jinsu-2005.github.io/NetSpeedDash/code-signing.html).

<br>

## License, Governance &amp; Brand Notice

- **Source Code:** Licensed under the **GNU General Public License v3.0** — see [LICENSE](LICENSE).
- **Name, Logo &amp; Icons:** Protected under the separate **Trademark &amp; Brand Notice** — see [LICENSE-brand.txt](LICENSE-brand.txt).
- **Community &amp; Security:** See [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md), [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), and [PRIVACY.md](PRIVACY.md).
- **Copyright &copy; 2026 Jinsu J.**
