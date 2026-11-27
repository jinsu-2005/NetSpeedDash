# SignPath Foundation CI Setup Guide

This repository uses a **2-pass SignPath signing pipeline** in `.github/workflows/release.yml` using `signpath/github-action-submit-signing-request@v3`:

1. **Pass 1 (`binaries.xml`):** Authenticode-signs `netspeeddash.exe` and `netspeeddash-widget.exe` first.
2. **Repack:** Bundles those signed executables into `NetSpeedDash-Portable-<version>-x64.zip` and compiles Inno Setup (`installer/NetSpeedDash.iss`) wrapping the signed binaries.
3. **Pass 2 (`installer.xml`):** Authenticode-signs `NetSpeedDash-Setup-<version>.exe` and verifies `Get-AuthenticodeSignature` (`Status == Valid`) across all deliverables.

Until `vars.SIGNPATH_ORGANIZATION_ID` is configured in GitHub, releases publish cleanly unsigned with `SHA256SUMS.txt`. Once SignPath Foundation approves your OSS organization, configure the following items cleanly with zero workflow edits:

---

## 1. Upload Artifact Configurations in SignPath.io

Inside your SignPath project (`NetSpeedDash`):
- Create Artifact Configuration **`binaries`** from `.signpath/binaries.xml`.
- Create Artifact Configuration **`installer`** from `.signpath/installer.xml`.
- Configure Signing Policy **`release-signing`** linked to the **SignPath Foundation** certificate with manual approval enabled and GitHub Trusted Build System (`jinsu-2005/NetSpeedDash`, `windows-latest` GitHub-hosted runners only, branch/tag restrictions).

---

## 2. Configure GitHub Repository Secret & Variables

Open `https://github.com/jinsu-2005/NetSpeedDash/settings/secrets/actions`:

### Repository Secret (Required)
- **`SIGNPATH_API_TOKEN`** — REST API token for your SignPath CI user.

### Repository Variables
- **`SIGNPATH_ORGANIZATION_ID`** *(Required to enable signing)* — Your SignPath Organization ID (UUID).
- **`SIGNPATH_PROJECT_SLUG`** *(Optional, defaults to `NetSpeedDash`)*
- **`SIGNPATH_SIGNING_POLICY_SLUG`** *(Optional, defaults to `release-signing`)*
- **`SIGNPATH_BINARIES_CONFIG_SLUG`** *(Optional, defaults to `binaries`)*
- **`SIGNPATH_INSTALLER_CONFIG_SLUG`** *(Optional, defaults to `installer`)*

---

## 3. Releasing a Signed Version

Push a semver tag matching `Cargo.toml` (e.g. `v1.0.1`):
```powershell
git tag v1.0.1
git push origin v1.0.1
```
Then approve both SignPath signing requests in your SignPath dashboard when prompted during the GitHub Actions run.
