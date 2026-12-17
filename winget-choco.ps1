# LRGEX Restore - Winget + Chocolatey submission script
# SEPARATE from deploy.ps1. Run AFTER deploy.ps1 completes successfully.
#
# Usage:
#   .\deploy.ps1          <- step 1: build + sign + upload + GitHub release
#   .\winget-choco.ps1    <- step 2: generate winget manifests + choco package
#
# This script READS the deployed manifest (latest.json) to get the version
# and SHA-256 hash - always matches what's actually on the server.

$ErrorActionPreference = "Stop"

function Fail($step, $reason) {
    Write-Host ""
    Write-Host "  FAILED at $step" -ForegroundColor Red
    Write-Host "  Reason: $reason" -ForegroundColor Red
    Write-Host "  ========================================" -ForegroundColor Red
    exit 1
}

function Check($label, $condition, $detail) {
    if ($condition) {
        Write-Host "  [OK] $label" -ForegroundColor Green
    } else {
        Write-Host "  [FAIL] $label - $detail" -ForegroundColor Red
        return $false
    }
    return $true
}

$DOWNLOAD_BASE = "https://download.lrgex.com/app/rst/lrgex-restore"
$EXE_NAME = "LRGEXRestore.exe"
$PROJECT_ROOT = $PSScriptRoot
Set-Location $PROJECT_ROOT

Write-Host ""
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  LRGEX Restore - Package Submission" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan
Write-Host ""

# ========== STEP 1: Read deployed manifest (source of truth) ==========
Write-Host "[1/5] Reading deployed manifest from $DOWNLOAD_BASE..." -ForegroundColor Yellow

try {
    $manifest = (Invoke-WebRequest "$DOWNLOAD_BASE/latest.json" -UseBasicParsing -TimeoutSec 15).Content | ConvertFrom-Json
} catch {
    Fail "Read manifest" "Cannot fetch $DOWNLOAD_BASE/latest.json - did deploy.ps1 run? ($_)"
}

$version = $manifest.version
$exeHash = $manifest.platforms.'windows-x86_64'.exe_sha256

# ========== VERIFICATION GATE 1: manifest is valid ==========
Write-Host ""
Write-Host "  Verification:" -ForegroundColor White
$gate1 = $true
if (-not (Check "Version extracted (semver)" ($version -match '^\d+\.\d+\.\d+$') "got '$version'")) { $gate1 = $false }
if (-not (Check "Hash extracted (64 chars)" ($exeHash.Length -eq 64) "got $($exeHash.Length) chars")) { $gate1 = $false }

# VERSION GUARD: Cargo.toml must match deployed latest.json - proves deploy.ps1
# was run AFTER the version bump. Refuses if either direction is stale.
$cargoRaw = Get-Content (Join-Path $PROJECT_ROOT "Cargo.toml") -Raw
if ($cargoRaw -notmatch '(?m)^version = "([^"]*)"') { Fail "Version" "Cannot read version from Cargo.toml" }
$cargoVersion = $matches[1]
if (-not (Check "Cargo.toml ($cargoVersion) == deployed ($version)" ($cargoVersion -eq $version) "version mismatch - run deploy.ps1 first")) {
    if ($cargoVersion -gt $version) {
        Fail "Version guard" "Local code is v$cargoVersion but deploy is v$version - deploy.ps1 not run after version bump. Run deploy.ps1 first."
    } else {
        Fail "Version guard" "Deploy is v$version but local code is v$cargoVersion - Cargo.toml was reverted or not committed. Fix the version first."
    }
}

if (-not $gate1) { Fail "Manifest" "latest.json is missing version or exe_sha256" }
Write-Host ""

# ========== STEP 2: Verify the deployed exe hash matches ==========
Write-Host "[2/5] Verifying deployed exe hash matches manifest..." -ForegroundColor Yellow

$exeTmp = Join-Path $env:TEMP "lrgex-pkg-verify.exe"
try {
    Invoke-WebRequest "$DOWNLOAD_BASE/$EXE_NAME`?v=$version" -OutFile $exeTmp -UseBasicParsing -TimeoutSec 120
} catch {
    Fail "Download" "Cannot download $DOWNLOAD_BASE/$EXE_NAME - server issue? ($_)"
}

$downloadedHash = (Get-FileHash $exeTmp -Algorithm SHA256).Hash.ToLowerInvariant()
Remove-Item $exeTmp -Force -ErrorAction SilentlyContinue

# ========== VERIFICATION GATE 2: deployed exe matches manifest ==========
if (-not (Check "Deployed exe hash == manifest hash" ($downloadedHash -eq $exeHash) "manifest=$exeHash downloaded=$downloadedHash")) {
    Fail "Hash mismatch" "The exe on the server doesn't match latest.json - CDN cache issue or stale deploy"
}
Write-Host ""
Write-Host "  Version:  $version" -ForegroundColor Green
Write-Host "  Hash:     $exeHash" -ForegroundColor Green
Write-Host ""

# ========== STEP 3: Generate winget manifests (3 YAML files) ==========
Write-Host "[3/5] Generating winget manifests..." -ForegroundColor Yellow

# Winget manifest pattern: MIRRORS the merged Compress manifests exactly
# - 3-part version (matches Cargo.toml + GitHub tag)
# - InstallerUrl = GitHub release asset (deploy.ps1 uploads the same exe there;
#   hash identical to the CDN copy - verified)
# - LicenseUrl branch = master (this repo's default branch - /main/ 404s and
#   fails winget URL validation, see PR #506547 first attempt)

$wingetVersion = "$version"
$wingetDir = Join-Path $PROJECT_ROOT "winget-manifest\$wingetVersion"
New-Item -ItemType Directory -Path $wingetDir -Force | Out-Null

# UPPERCASE hash for winget (opposite of chocolatey)
$upperHash = $exeHash.ToUpperInvariant()

# ManifestVersion: 1.6.0 EXACTLY - the proven value (not 1.4.x, not 1.9.0)

$yamlVersion = @"
PackageIdentifier: LRGEX.Restore
PackageVersion: $wingetVersion
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.6.0
"@

$yamlInstaller = @"
PackageIdentifier: LRGEX.Restore
PackageVersion: $wingetVersion
InstallerLocale: en-US
InstallerType: portable
Installers:
  - Architecture: x64
    InstallerUrl: https://github.com/LRGEX/Restore/releases/download/v$version/$EXE_NAME
    InstallerSha256: $upperHash
ManifestType: installer
ManifestVersion: 1.6.0
"@

$yamlLocale = @"
PackageIdentifier: LRGEX.Restore
PackageVersion: $wingetVersion
PackageLocale: en-US
Publisher: LRGEX
PublisherUrl: https://github.com/LRGEX/Restore
PackageName: LRGEX Restore
ShortDescription: Automatic folder backup, versioning, and restore after a Windows reinstall.
Description: Protects selected folders (game saves, app settings, projects) by backing them up to your cloud storage. After a Windows reinstall, restores every folder to its exact original path - even if your username or drive letters changed.
PackageUrl: https://github.com/LRGEX/Restore
License: GPL-3.0-or-later
LicenseUrl: https://github.com/LRGEX/Restore/blob/master/LICENSE
Tags:
  - backup
  - restore
  - game-saves
  - folder-sync
  - portable
  - cloud
Moniker: lrgex-restore
Commands:
  - LRGEXRestore
ManifestType: defaultLocale
ManifestVersion: 1.6.0
"@

# LF endings, no BOM - winget validation rejects CRLF and BOM
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$yamlVersion = $yamlVersion -replace "`r`n", "`n"
$yamlInstaller = $yamlInstaller -replace "`r`n", "`n"
$yamlLocale = $yamlLocale -replace "`r`n", "`n"

$yamlVersionPath = Join-Path $wingetDir "LRGEX.Restore.yaml"
$yamlInstallerPath = Join-Path $wingetDir "LRGEX.Restore.installer.yaml"
$yamlLocalePath = Join-Path $wingetDir "LRGEX.Restore.locale.en-US.yaml"

[System.IO.File]::WriteAllText($yamlVersionPath, $yamlVersion, $utf8NoBom)
[System.IO.File]::WriteAllText($yamlInstallerPath, $yamlInstaller, $utf8NoBom)
[System.IO.File]::WriteAllText($yamlLocalePath, $yamlLocale, $utf8NoBom)

# ========== VERIFICATION GATE 3: YAML files are clean ==========
Write-Host ""
Write-Host "  Winget manifest verification:" -ForegroundColor White
$gate3 = $true
$yamlFiles = @($yamlVersionPath, $yamlInstallerPath, $yamlLocalePath)

foreach ($f in $yamlFiles) {
    $fname = Split-Path $f -Leaf
    if (-not (Test-Path $f)) {
        Write-Host "  [FAIL] $fname does not exist" -ForegroundColor Red
        $gate3 = $false; continue
    }
    $bytes = [System.IO.File]::ReadAllBytes($f)
    $hasBom = ($bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF)
    $hasCRLF = ($bytes -contains 0x0D)
    $size = $bytes.Length

    if (-not (Check "$fname exists ($size bytes)" ($size -gt 50) "file too small")) { $gate3 = $false }
    if (-not (Check "$fname has no BOM" (-not $hasBom) "BOM detected")) { $gate3 = $false }
    if (-not (Check "$fname has LF endings" (-not $hasCRLF) "CRLF detected")) { $gate3 = $false }
}
if (-not (Check "Installer type is portable" ($yamlInstaller -match "InstallerType:\s*portable") "wrong installer type")) { $gate3 = $false }
if (-not (Check "ManifestVersion is 1.6.0" ($yamlInstaller -match "ManifestVersion:\s*1\.6\.0") "wrong version - must be exactly 1.6.0")) { $gate3 = $false }
if (-not (Check "Hash is UPPERCASE 64 chars" ($upperHash.Length -eq 64 -and $upperHash -ceq $upperHash.ToUpper()) "hash format wrong")) { $gate3 = $false }
if (-not $gate3) { Fail "Winget manifest" "One or more YAML files failed validation" }
Write-Host ""
Write-Host "  Winget manifests: $wingetDir" -ForegroundColor Green
Write-Host ""

# ========== STEP 4: Generate Chocolatey package ==========
Write-Host "[4/5] Generating Chocolatey package..." -ForegroundColor Yellow

# LOWERCASE hash for chocolatey (opposite of winget)
$lowerHash = $exeHash.ToLowerInvariant()

$chocoDir = Join-Path $PROJECT_ROOT "chocolatey"
$chocoTools = Join-Path $chocoDir "tools"
New-Item -ItemType Directory -Path $chocoTools -Force | Out-Null

$nuspecContent = @"
<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2015/06/nuspec.xsd">
  <metadata>
    <id>lrgex-restore</id>
    <version>$version</version>
    <title>LRGEX Restore</title>
    <authors>LRGEX</authors>
    <projectUrl>https://github.com/LRGEX/Restore</projectUrl>
    <projectSourceUrl>https://github.com/LRGEX/Restore</projectSourceUrl>
    <packageSourceUrl>https://github.com/LRGEX/Restore</packageSourceUrl>
    <iconUrl>https://cdn.jsdelivr.net/gh/LRGEX/Restore@v$version/assets/logo.png</iconUrl>
    <licenseUrl>https://github.com/LRGEX/Restore/blob/master/LICENSE</licenseUrl>
    <releaseNotes>https://github.com/LRGEX/Restore/releases/tag/v$version</releaseNotes>
    <requireLicenseAcceptance>false</requireLicenseAcceptance>
    <summary>Automatic folder backup, versioning, and restore after a Windows reinstall.</summary>
    <description>Protects selected folders (game saves, app settings, projects) by backing them up to your cloud storage. After a Windows reinstall, restores every folder to its exact original path - even if your username or drive letters changed. Portable, open source, works with any cloud service.</description>
    <tags>backup restore game-saves folder-sync portable cloud</tags>
  </metadata>
  <files>
    <file src="tools\**" target="tools" />
  </files>
</package>
"@

$chocoInstallContent = @"
`$ErrorActionPreference = 'Stop'

`$packageName = 'lrgex-restore'
`$installDir = Join-Path `$env:LOCALAPPDATA 'LRGEX-Restore'
New-Item -ItemType Directory -Path `$installDir -Force | Out-Null

`$exePath = Join-Path `$installDir '$EXE_NAME'
Get-ChocolateyWebFile -PackageName `$packageName -FileFullPath `$exePath -Url64bit 'https://github.com/LRGEX/Restore/releases/download/v$version/$EXE_NAME' -Checksum64 '$lowerHash' -ChecksumType64 'sha256'

Write-Host "LRGEX Restore downloaded to: `$exePath"
Write-Host "Run it to set up your backup folder (first-run wizard)."
"@

$chocoUninstallContent = @"
`$ErrorActionPreference = 'Stop'

`$installDir = Join-Path `$env:LOCALAPPDATA 'LRGEX-Restore'
`$exePath = Join-Path `$installDir '$EXE_NAME'

if (Test-Path `$exePath) {
    Remove-Item `$exePath -Force
}
if ((Test-Path `$installDir) -and -not (Get-ChildItem `$installDir)) {
    Remove-Item `$installDir -Force
}
Write-Warning "Your cloud backup folder (LRGEX-saves) is NOT touched by uninstall."
"@

$nuspecPath = Join-Path $chocoDir "lrgex-restore.nuspec"
$installPath = Join-Path $chocoTools "chocolateyinstall.ps1"
$uninstallPath = Join-Path $chocoTools "chocolateyuninstall.ps1"

[System.IO.File]::WriteAllText($nuspecPath, $nuspecContent, $utf8NoBom)
[System.IO.File]::WriteAllText($installPath, $chocoInstallContent, $utf8NoBom)
[System.IO.File]::WriteAllText($uninstallPath, $chocoUninstallContent, $utf8NoBom)

# ========== VERIFICATION GATE 4: Chocolatey files are clean ==========
Write-Host ""
Write-Host "  Chocolatey package verification:" -ForegroundColor White
$gate4 = $true

if (-not (Check "nuspec exists" (Test-Path $nuspecPath) "lrgex-restore.nuspec missing")) { $gate4 = $false }
if (-not (Check "chocolateyinstall.ps1 exists" (Test-Path $installPath) "tools/chocolateyinstall.ps1 missing")) { $gate4 = $false }
if (-not (Check "chocolateyuninstall.ps1 exists" (Test-Path $uninstallPath) "tools/chocolateyuninstall.ps1 missing")) { $gate4 = $false }
if (-not (Check "Hash is lowercase 64 chars" ($lowerHash.Length -eq 64 -and $lowerHash -ceq $lowerHash.ToLower()) "hash format wrong")) { $gate4 = $false }
if (-not (Check "Version in nuspec matches" ((Get-Content $nuspecPath -Raw) -match [regex]::Escape("<version>$version</version>")) "version mismatch")) { $gate4 = $false }

if (-not $gate4) { Fail "Chocolatey" "One or more package files failed validation" }
Write-Host ""
Write-Host "  Chocolatey package: $chocoDir" -ForegroundColor Green
Write-Host ""

# ========== STEP 5: Submission instructions ==========
Write-Host "[5/5] Ready to submit." -ForegroundColor Yellow
Write-Host ""

$onWinget = winget search LRGEX.Restore 2>$null | Select-String "LRGEX.Restore"

Write-Host "  WINGET SUBMISSION:" -ForegroundColor Cyan
if ($onWinget) {
    Write-Host "    Package already on winget - UPDATE (no PAT needed):" -ForegroundColor White
    Write-Host "    wingetcreate update LRGEX.Restore -u https://github.com/LRGEX/Restore/releases/download/v$version/$EXE_NAME -v $version -s -n" -ForegroundColor Cyan
    Write-Host "    (browser opens, sign in as LRGEX, PR created)" -ForegroundColor Gray
} else {
    Write-Host "    NEW package - first submission (needs PAT):" -ForegroundColor White
    Write-Host "    wingetcreate submit `"$wingetDir`" --token <PAT>" -ForegroundColor Cyan
    Write-Host "    PAT: https://github.com/settings/tokens (repo scope)" -ForegroundColor Gray
    Write-Host "    After: sign CLA on PR, delete PAT file" -ForegroundColor Gray
}
Write-Host ""
Write-Host "    MONITOR the PR! Check every 5 min. NEVER 'just wait'." -ForegroundColor Yellow
Write-Host "    Playbook: doc/winget-chocolatey-submission-guideline.md" -ForegroundColor Gray
Write-Host ""

Write-Host "  CHOCOLATEY SUBMISSION:" -ForegroundColor Cyan
Write-Host "    cd $chocoDir" -ForegroundColor White
Write-Host "    choco pack lrgex-restore.nuspec" -ForegroundColor Cyan
Write-Host "    choco push lrgex-restore.$version.nupkg --source https://push.chocolatey.org/" -ForegroundColor Cyan
Write-Host "    (API key: choco apikey -k <key> --source https://push.chocolatey.org/)" -ForegroundColor Gray
Write-Host ""

# ========== FINAL REPORT ==========
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  ALL CHECKS PASSED - READY TO SUBMIT" -ForegroundColor Green
Write-Host "========================================" -ForegroundColor Cyan
Write-Host ""
Write-Host "  Version:       $version (winget: $wingetVersion)" -ForegroundColor White
Write-Host "  SHA-256:       $exeHash" -ForegroundColor White
Write-Host "  Winget:        $wingetDir (3 YAML files, verified)" -ForegroundColor White
Write-Host "  Chocolatey:    $chocoDir (nuspec + install + uninstall, verified)" -ForegroundColor White
Write-Host "  Download URL:  $DOWNLOAD_BASE/$EXE_NAME" -ForegroundColor White
Write-Host ""
Write-Host "  Manifest hash == deployed exe hash: VERIFIED" -ForegroundColor Green
Write-Host "  YAML LF endings + no BOM:            VERIFIED" -ForegroundColor Green
Write-Host "  ManifestVersion 1.6.0:               VERIFIED" -ForegroundColor Green
Write-Host "  Hash UPPERCASE (winget):             VERIFIED" -ForegroundColor Green
Write-Host "  Hash lowercase (choco):              VERIFIED" -ForegroundColor Green
Write-Host "  nuspec version == manifest version:  VERIFIED" -ForegroundColor Green
Write-Host ""
Write-Host "========================================" -ForegroundColor Cyan
