$ErrorActionPreference = 'Stop'

$packageName = 'lrgex-restore'
$installDir = Join-Path $env:LOCALAPPDATA 'LRGEX-Restore'
New-Item -ItemType Directory -Path $installDir -Force | Out-Null

$exePath = Join-Path $installDir 'LRGEXRestore.exe'
Get-ChocolateyWebFile -PackageName $packageName -FileFullPath $exePath -Url64bit 'https://github.com/LRGEX/Restore/releases/download/v1.7.4/LRGEXRestore.exe' -Checksum64 '32a8c3db06a384c8229b562d9c1abfb1fe64e946826242d3859dbe2e228b9c01' -ChecksumType64 'sha256'

Write-Host "LRGEX Restore downloaded to: $exePath"
Write-Host "Run it to set up your backup folder (first-run wizard)."