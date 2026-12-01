param(
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

$env:PATH = "$env:USERPROFILE\.cargo\bin;C:\GCC\mingw64\bin;$env:PATH"

$cargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"') {
    throw "Failed to read package version from Cargo.toml"
}
$AppVersion = $Matches[1]

if (-not $SkipCargoBuild) {
    Write-Host "[1/3] Building NetSpeedDash v$AppVersion release binary..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }
}

$ExePath = Join-Path $RepoRoot "target\release\netspeeddash.exe"
$WidgetExePath = Join-Path $RepoRoot "target\release\netspeeddash-widget.exe"
$IconPath = Join-Path $RepoRoot "assets\netspeed.ico"
$LicensePath = Join-Path $RepoRoot "LICENSE"
$BrandLicensePath = Join-Path $RepoRoot "LICENSE-brand.txt"
$IssPath = Join-Path $RepoRoot "installer\NetSpeedDash.iss"

foreach ($req in @($ExePath, $WidgetExePath, $IconPath, $LicensePath, $BrandLicensePath, $IssPath)) {
    if (-not (Test-Path $req)) {
        throw "Required installer artifact not found: $req"
    }
}

Write-Host "[2/3] Verified release binaries:" -ForegroundColor Green
Write-Host "      App    : $ExePath ($((Get-Item $ExePath).Length) bytes)" -ForegroundColor Green
Write-Host "      Widget : $WidgetExePath ($((Get-Item $WidgetExePath).Length) bytes)" -ForegroundColor Green

$SignToolExe = $null
if ($env:SIGN_CERT_PATH -and (Test-Path $env:SIGN_CERT_PATH)) {
    $stCmd = Get-Command "signtool.exe" -ErrorAction SilentlyContinue
    if ($stCmd) {
        $SignToolExe = $stCmd.Source
    } else {
        $SignToolExe = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if ($SignToolExe) {
        foreach ($bin in @($ExePath, $WidgetExePath)) {
            Write-Host "[SignTool] Signing $bin..." -ForegroundColor Cyan
            $signArgs = @("sign", "/f", $env:SIGN_CERT_PATH, "/fd", "SHA256", "/tr", "http://timestamp.digicert.com", "/td", "SHA256")
            if ($env:SIGN_CERT_PASSWORD) { $signArgs += @("/p", $env:SIGN_CERT_PASSWORD) }
            & $SignToolExe @signArgs $bin
            if ($LASTEXITCODE -ne 0) { throw "signtool failed on $bin" }
        }
    }
}

$IsccCandidates = @(
    "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
    "C:\Program Files\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
)

$IsccExe = $null
$Cmd = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
if ($Cmd) {
    $IsccExe = $Cmd.Source
} else {
    foreach ($cand in $IsccCandidates) {
        if (Test-Path $cand) {
            $IsccExe = $cand
            break
        }
    }
}

if (-not $IsccExe) {
    Write-Host ""
    Write-Host "[INFO] Inno Setup 6 (ISCC.exe) is not installed on this machine yet." -ForegroundColor Yellow
    Write-Host "Install it via winget, then re-run this script:" -ForegroundColor Yellow
    Write-Host "  winget install JRSoftware.InnoSetup" -ForegroundColor White
    Write-Host "  .\scripts\build_installer.ps1" -ForegroundColor White
    exit 0
}

Write-Host "[3/3] Compiling installer via Inno Setup ($IsccExe)..." -ForegroundColor Cyan
& $IsccExe "/DMyAppVersion=$AppVersion" $IssPath
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe failed with exit code $LASTEXITCODE"
}

$OutExe = Join-Path $RepoRoot "dist\NetSpeedDash-Setup-$AppVersion.exe"
if (Test-Path $OutExe) {
    if ($SignToolExe -and $env:SIGN_CERT_PATH) {
        Write-Host "[SignTool] Signing $OutExe..." -ForegroundColor Cyan
        $signArgs = @("sign", "/f", $env:SIGN_CERT_PATH, "/fd", "SHA256", "/tr", "http://timestamp.digicert.com", "/td", "SHA256")
        if ($env:SIGN_CERT_PASSWORD) { $signArgs += @("/p", $env:SIGN_CERT_PASSWORD) }
        & $SignToolExe @signArgs $OutExe
        if ($LASTEXITCODE -ne 0) { throw "signtool failed on $OutExe" }
    } else {
        Write-Host "[INFO] Unsigned local build (set SIGN_CERT_PATH / SIGN_CERT_PASSWORD to enable Authenticode signing)." -ForegroundColor DarkGray
    }
    Write-Host "Created installer: $OutExe ($((Get-Item $OutExe).Length) bytes)" -ForegroundColor Green
} else {
    throw "Expected installer output not found at $OutExe"
}
