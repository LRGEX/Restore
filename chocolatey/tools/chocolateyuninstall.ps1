$ErrorActionPreference = 'Stop'

$installDir = Join-Path $env:LOCALAPPDATA 'LRGEX-Restore'
$exePath = Join-Path $installDir 'LRGEXRestore.exe'

if (Test-Path $exePath) {
    Remove-Item $exePath -Force
}
if ((Test-Path $installDir) -and -not (Get-ChildItem $installDir)) {
    Remove-Item $installDir -Force
}
Write-Warning "Your cloud backup folder (LRGEX-saves) is NOT touched by uninstall."