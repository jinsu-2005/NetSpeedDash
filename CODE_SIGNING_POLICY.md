# Code signing policy

Free code signing provided by SignPath.io, certificate by SignPath Foundation

This document describes the code signing practices, repository roles, build provenance guarantees, and verification steps for official non-Store Windows releases of **NetSpeedDash** published from `https://github.com/jinsu-2005/NetSpeedDash`.

---

## Code Signing Roles

All commits, releases, and signing requests are governed by the project maintainer with multi-factor authentication (MFA) enforced on both GitHub and SignPath.io:

- **Committers and reviewers:** [Jinsu J (`@jinsu-2005`)](https://github.com/jinsu-2005)
- **Approvers:** [Jinsu J (`@jinsu-2005`)](https://github.com/jinsu-2005)

Every public code signing request requires explicit manual approval by the Approver after verifying build provenance and source commit integrity.

---

## Privacy Policy Disclosure

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it

All configuration settings, real-time speed samples, Wi-Fi usage logs, and optional per-app usage records remain 100% locally stored on your Windows PC. NetSpeedDash makes zero background telemetry or analytics connections. External network requests happen strictly upon user action or explicit user setting:

- **Manual Speed Test:** Connects to Cloudflare's public Speed Test edge endpoints (`speed.cloudflare.com`) only when you click **Start Test**.
- **Optional Update Check (GitHub Releases build only):** Checks `api.github.com/repos/jinsu-2005/NetSpeedDash/releases/latest` only when you click **Check for updates** or keep **Check for updates when opening dashboard** enabled. (Microsoft Store MSIX builds disable update checking completely.)

See the full [Privacy Policy (PRIVACY.md)](PRIVACY.md) and web policy at <https://jinsu-2005.github.io/NetSpeedDash/privacy.html>.

---

## Build Provenance & 2-Pass Signing Pipeline

1. **Verifiable GitHub-Hosted Builds:** Every release artifact is compiled strictly from source in this repository on clean, ephemeral GitHub-hosted `windows-latest` runners with deterministic Cargo configuration checked into source control.
2. **PE Metadata Integrity:** Both executables (`netspeeddash.exe` and `netspeeddash-widget.exe`) and the Inno Setup installer (`NetSpeedDash-Setup-<version>.exe`) embed matching PE `VERSIONINFO` resources (`ProductName = "NetSpeedDash"`, matching `ProductVersion`/`FileVersion`, and `CompanyName = "Jinsu J"`), verified before signing.
3. **2-Pass Signing (Installer + Inner Binaries):**
   - **Pass 1:** `netspeeddash.exe` and `netspeeddash-widget.exe` are submitted to SignPath (`artifact-configuration: binaries`) and Authenticode-signed using SHA-256.
   - **Packaging:** Those signed executables are bundled into both `NetSpeedDash-Portable-<version>-x64.zip` and the Inno Setup installer `NetSpeedDash-Setup-<version>.exe`.
   - **Pass 2:** `NetSpeedDash-Setup-<version>.exe` is submitted to SignPath (`artifact-configuration: installer`) and Authenticode-signed using SHA-256.
4. **Dual-Track Distribution:**
   - **Microsoft Store (`MSIX`):** Packaged with `--features msstore` and signed directly by Microsoft Store certification.
   - **Direct & Freeware Portals:** Distributed via GitHub Releases, WinGet, and freeware portals from this repository. *(Before SignPath Foundation approval completes, preview/initial assets are published with `SHA256SUMS.txt` checksums until SignPath certificates are attached.)*

---

## Verifying Authenticode Signatures & Checksums

After downloading a signed release asset, run the following commands in PowerShell on Windows 11:

```powershell
# Verify Authenticode signatures on the installer and installed executables
Get-AuthenticodeSignature .\NetSpeedDash-Setup-1.0.1.exe | Format-List Status, SignerCertificate, TimeStamperCertificate
Get-AuthenticodeSignature "$env:LOCALAPPDATA\Programs\NetSpeedDash\netspeeddash.exe" | Format-List Status, SignerCertificate
Get-AuthenticodeSignature "$env:LOCALAPPDATA\Programs\NetSpeedDash\netspeeddash-widget.exe" | Format-List Status, SignerCertificate

# Verify SHA-256 checksum against SHA256SUMS.txt from the GitHub Release
Get-FileHash .\NetSpeedDash-Setup-1.0.1.exe -Algorithm SHA256
Get-FileHash .\NetSpeedDash-Portable-1.0.1-x64.zip -Algorithm SHA256
```
