$ErrorActionPreference = 'Stop'

$packageName = 'lrgex-restore'
$uninstaller = $null

$machineKey = Get-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\LRGEX Restore_is1' -ErrorAction SilentlyContinue
if ($machineKey -and $machineKey.UninstallString) {
    $uninstaller = $machineKey.UninstallString.Trim('"')
}

if (-not $uninstaller) {
    $userKey = Get-ItemProperty -Path 'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\LRGEX Restore_is1' -ErrorAction SilentlyContinue
    if ($userKey -and $userKey.UninstallString) {
        $uninstaller = $userKey.UninstallString.Trim('"')
    }
}

if ($uninstaller) {
    Uninstall-ChocolateyPackage `
        -PackageName $packageName `
        -FileType exe `
        -SilentArgs '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' `
        -File $uninstaller
} else {
    Write-Warning "LRGEX Restore uninstaller not found in registry. Manual cleanup may be needed."
}

Write-Warning "Your cloud backup folder is NOT touched by uninstall."