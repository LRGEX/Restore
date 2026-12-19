$ErrorActionPreference = 'Stop'

if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'LRGEX Restore requires 64-bit Windows.'
}

$packageArgs = @{
    packageName    = 'lrgex-restore'
    fileType       = 'exe'
    url64bit       = 'https://github.com/LRGEX/Restore/releases/download/v1.7.5/LRGEXRestore-Setup.exe'
    checksum64     = 'c91501d2984780b1304de9ef460060b118ecf45f61207563b55816441d2a92fe'
    checksumType64 = 'sha256'
    softwareName   = 'LRGEX Restore*'
    silentArgs     = '/VERYSILENT /NORESTART /NOCANCEL /SP- /ALLUSERS'
    validExitCodes = @(0, 3010)
}

Install-ChocolateyPackage @packageArgs