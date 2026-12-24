# scripts/ci-path-changed.ps1 — Fail-closed in-job path gate (LRGEX Guideline B2 #5).
# Outputs STRICTLY "true" or "false" on stdout (diagnostic details on stderr).
# Any unknown diff/base/ref fails closed -> "true" (always runs full build).

param(
    [Parameter(Mandatory = $true)][string]$EventName,
    [string]$BaseSha = "",
    [Parameter(Mandatory = $true)][string]$HeadSha,
    [string]$RefName = ""
)

$ErrorActionPreference = "Stop"

# Production push always runs full build + test + installer
if ($EventName -eq "push" -and $RefName -eq "master") {
    [Console]::Error.WriteLine("[path-gate] push to master -> true (always full build)")
    Write-Output "true"
    exit 0
}

# Missing or all-zero base SHA (new branch push) -> fail closed -> true
if ([string]::IsNullOrWhiteSpace($BaseSha) -or $BaseSha -match '^0+$') {
    [Console]::Error.WriteLine("[path-gate] base SHA missing/zero ('$BaseSha') -> true (fail closed)")
    Write-Output "true"
    exit 0
}

# Verify both commits exist locally
$ErrorActionPreference = "Continue"
& git cat-file -e "$BaseSha^{commit}" 2>$null
$hasBase = ($LASTEXITCODE -eq 0)
& git cat-file -e "$HeadSha^{commit}" 2>$null
$hasHead = ($LASTEXITCODE -eq 0)
$ErrorActionPreference = "Stop"

if (-not $hasBase -or -not $hasHead) {
    [Console]::Error.WriteLine("[path-gate] base/head commit not found locally (hasBase=$hasBase hasHead=$hasHead) -> true (fail closed)")
    Write-Output "true"
    exit 0
}

# PR uses merge-base three-dot diff; push uses two-dot diff from event.before
$range = if ($EventName -eq "pull_request") { "$BaseSha...$HeadSha" } else { "$BaseSha..$HeadSha" }

$ErrorActionPreference = "Continue"
$changed = & git diff --name-only $range 2>$null
$diffRc = $LASTEXITCODE
$ErrorActionPreference = "Stop"

if ($diffRc -ne 0 -or -not $changed -or $changed.Count -eq 0) {
    [Console]::Error.WriteLine("[path-gate] git diff failed or empty (rc=$diffRc) -> true (fail closed)")
    Write-Output "true"
    exit 0
}

# Build-relevant paths: Rust code, Slint UI, assets, Inno installer, Cargo/build, CI build workflow itself
$buildPattern = '^(src/|tests/|ui/|assets/|installer/|\.cargo/|Cargo\.toml$|Cargo\.lock$|build\.rs$|signing\.pub$|\.github/workflows/ci\.yml$|scripts/ci-path-changed\.ps1$)'

$hit = $changed | Where-Object { $_ -match $buildPattern }
if ($hit) {
    [Console]::Error.WriteLine("[path-gate] build-relevant file(s) changed: $($hit -join ', ') -> true")
    Write-Output "true"
} else {
    [Console]::Error.WriteLine("[path-gate] docs/non-build change only ($($changed -join ', ')) -> false")
    Write-Output "false"
}
