# Security Policy

## Supported Versions

Only the latest published release of **NetSpeedDash** on [GitHub Releases](https://github.com/jinsu-2005/NetSpeedDash/releases/latest) and the **Microsoft Store** receives security updates.

## Architectural Security Guarantees

- **Zero Telemetry:** NetSpeedDash makes zero background analytics or tracking calls. Network requests occur strictly when the user runs a manual Speed Test (`speed.cloudflare.com`) or, in non-Store builds, when the on-demand Dashboard checks `api.github.com/repos/jinsu-2005/NetSpeedDash/releases/latest`.
- **Dual-Process Isolation (`netspeeddash-widget.exe` + `netspeeddash.exe`):** The always-on taskbar/floating widget is compiled into its own minimal Win32/Direct2D binary without UI frameworks, update checkers, or HTTP update downloaders.
- **Cross-Integrity Isolation:** When optional elevated per-app tracking (`NetSpeedDashBar`) is enabled in direct builds, Named Pipe IPC restricts access strictly to authenticated users via explicit SDDL DACLs and deserializes strictly typed JSON messages without executing arbitrary commands.
- **Code Signing & Executable Verification:** Official GitHub Releases are verified and signed via our 2-pass pipeline documented in [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) (`netspeeddash.exe`, `netspeeddash-widget.exe`, and `NetSpeedDash-Setup-<version>.exe`). In-app updates validate downloaded installers (`> 1 MB` + Windows PE `MZ` header) before invoking Inno Setup, while Microsoft Store builds (`--features msstore`) disable external installers completely and receive updates solely from Microsoft Store.

## Reporting a Vulnerability

If you discover a security vulnerability (especially related to elevation, Named Pipe IPC, ETW parsing, database handling, or updates), please **do not** open a public GitHub issue with exploit details.

Instead, report it privately via GitHub Security Advisories at <https://github.com/jinsu-2005/NetSpeedDash/security/advisories/new> or contact **Jinsu J** (`@jinsu-2005`) via [GitHub](https://github.com/jinsu-2005).
