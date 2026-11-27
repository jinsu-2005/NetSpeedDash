param(
    [string]$Version = "",
    [string]$IdentityName = "JinsuJ.NetSpeedDash",
    [string]$Publisher = "CN=Jinsu J",
    [string]$PublisherDisplayName = "Jinsu J",
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"
$MsixRoot = $PSScriptRoot
$RepoRoot = Split-Path -Parent (Split-Path -Parent $MsixRoot)
Set-Location $RepoRoot

$env:PATH = "$env:USERPROFILE\.cargo\bin;C:\GCC\mingw64\bin;$env:PATH"

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargo = Get-Content "Cargo.toml" -Raw
    if ($cargo -notmatch '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"') {
        throw "Failed reading version from Cargo.toml"
    }
    $Version = $Matches[1]
}
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Version '$Version' must be X.Y.Z"
}
$Version4 = "$Version.0"

if (-not $SkipCargoBuild) {
    Write-Host "[1/4] Building NetSpeedDash v$Version (--release --features msstore)..." -ForegroundColor Cyan
    cargo build --release --features msstore
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release --features msstore failed with exit code $LASTEXITCODE"
    }
}

$MainExe = Join-Path $RepoRoot "target\release\netspeeddash.exe"
$WidgetExe = Join-Path $RepoRoot "target\release\netspeeddash-widget.exe"
$AssetsDir = Join-Path $MsixRoot "Assets"
$TemplateManifest = Join-Path $MsixRoot "AppxManifest.xml"

foreach ($req in @($MainExe, $WidgetExe, $AssetsDir, $TemplateManifest)) {
    if (-not (Test-Path $req)) {
        throw "Required MSIX input missing: $req"
    }
}

$StageDir = Join-Path $MsixRoot "stage"
if (Test-Path $StageDir) {
    Remove-Item $StageDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path "$StageDir\Assets" | Out-Null

Copy-Item $MainExe "$StageDir\netspeeddash.exe" -Force
Copy-Item $WidgetExe "$StageDir\netspeeddash-widget.exe" -Force
Copy-Item "LICENSE" "$StageDir\LICENSE" -Force
Copy-Item "LICENSE-brand.txt" "$StageDir\LICENSE-brand.txt" -Force
Copy-Item "$AssetsDir\*.png" "$StageDir\Assets\" -Force

$ManifestOut = Join-Path $StageDir "AppxManifest.xml"
$manifestContent = (Get-Content $TemplateManifest -Raw) `
    -replace "__PACKAGE_IDENTITY_NAME__", [System.Security.SecurityElement]::Escape($IdentityName) `
    -replace "__PACKAGE_PUBLISHER__", [System.Security.SecurityElement]::Escape($Publisher) `
    -replace "__PACKAGE_VERSION__", $Version4 `
    -replace "__PUBLISHER_DISPLAY_NAME__", [System.Security.SecurityElement]::Escape($PublisherDisplayName)
[System.IO.File]::WriteAllText($ManifestOut, $manifestContent, [System.Text.UTF8Encoding]::new($false))

Write-Host "[2/4] Staged MSIX payload in $StageDir" -ForegroundColor Green

function Find-WinSdkTool([string]$ToolName) {
    $cmd = Get-Command $ToolName -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $found = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\$ToolName" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    return $found
}

$MakeAppx = Find-WinSdkTool "makeappx.exe"
$MakePri = Find-WinSdkTool "makepri.exe"

if (-not $MakeAppx) {
    Write-Host ""
    Write-Host "[INFO] Windows 10/11 SDK (makeappx.exe) is not installed on this machine." -ForegroundColor Yellow
    Write-Host "MSIX payload is staged and ready at: $StageDir" -ForegroundColor Yellow
    Write-Host "Install Windows SDK, then pack the MSIX package:" -ForegroundColor Yellow
    Write-Host "  winget install Microsoft.WindowsSDK.10.0.26100" -ForegroundColor White
    Write-Host "  .\packaging\msix\build-msix.ps1 -SkipCargoBuild -IdentityName `"<PartnerCenterIdentity>`" -Publisher `"<PartnerCenterPublisher>`"" -ForegroundColor White
    exit 0
}

if ($MakePri) {
    Write-Host "[3/4] Generating resources.pri via makepri.exe..." -ForegroundColor Cyan
    $PriCfg = Join-Path $MsixRoot "priconfig.xml"
    $NeedCleanupPri = $false
    if (-not (Test-Path $PriCfg)) {
        & $MakePri createconfig /cf "$PriCfg" /dq en-US /o | Out-Null
        $NeedCleanupPri = $true
    }
    Push-Location $StageDir
    try {
        & $MakePri new /pr "$StageDir" /cf "$PriCfg" /mn "$ManifestOut" /of "$StageDir\resources.pri" /o
        if ($LASTEXITCODE -ne 0) {
            throw "makepri.exe failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
        if ($NeedCleanupPri -and (Test-Path $PriCfg)) {
            Remove-Item $PriCfg -Force
        }
    }
}

$DistDir = Join-Path $RepoRoot "dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
$OutMsix = Join-Path $DistDir "NetSpeedDash-$Version-x64.msix"
if (Test-Path $OutMsix) {
    Remove-Item $OutMsix -Force
}

Write-Host "[4/4] Packing MSIX via makeappx.exe..." -ForegroundColor Cyan
& $MakeAppx pack /d "$StageDir" /p "$OutMsix" /l /o
if ($LASTEXITCODE -ne 0) {
    throw "makeappx.exe failed with exit code $LASTEXITCODE"
}

Write-Host ""
Write-Host "Created Store-ready MSIX: $OutMsix ($((Get-Item $OutMsix).Length) bytes)" -ForegroundColor Green
Write-Host "Note: Microsoft Partner Center signs the uploaded .msix automatically during Store submission." -ForegroundColor DarkGray
Write-Host "To run Windows App Certification Kit (WACK) locally:" -ForegroundColor DarkGray
Write-Host "  appcert.exe test -apptype desktop -packagefullname `"NetSpeedDash`" -reportoutputpath dist\wack-report.xml" -ForegroundColor White
