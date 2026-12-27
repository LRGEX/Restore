$ErrorActionPreference = 'Stop'

if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'LRGEX Restore requires 64-bit Windows.'
}

$packageArgs = @{
    packageName    = 'lrgex-restore'
    fileType       = 'exe'
    url64bit       = 'https://github.com/LRGEX/Restore/releases/download/v1.8.0/LRGEXRestore-Setup.exe'
    checksum64     = '100fd334e9e17a067677fdd4119a66361d63e54ad9704de144a877a4df2f9329'
    checksumType64 = 'sha256'
    softwareName   = 'LRGEX Restore*'
    silentArgs     = '/VERYSILENT /NORESTART /NOCANCEL /SP- /ALLUSERS'
    validExitCodes = @(0, 3010)
}

Install-ChocolateyPackage @packageArgs