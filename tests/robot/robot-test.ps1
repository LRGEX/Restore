<#
The robot test: uses the finished installer like a customer, on a clean Windows computer of GitHub.

It installs the public version, makes backups with it, updates to the new version and then checks
everything a customer relies on. A failed test does not stop the others.

Started by .github/workflows/ci.yml. It changes the registry, PATH, the Task Scheduler and the
installed programs, so it refuses to run anywhere else.
#>
param(
    [Parameter(Mandatory)][string]$NewSetup,
    [Parameter(Mandatory)][string]$Results
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'STOP: this test only runs on a computer of GitHub. Nothing was changed.'
}
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)

# ==================== WHAT IS TESTED ====================

$publicSetup = "https://github.com/$env:GITHUB_REPOSITORY/releases/latest/download/LRGEXRestore-Setup.exe"
$appName = 'LRGEX Restore'
$exeName = 'LRGEXRestore.exe'
$userApp = "$env:LOCALAPPDATA\Programs\$appName"
$allUsersApp = "$env:ProgramFiles\$appName"
$homeKey = 'HKCU:\SOFTWARE\LRGEX\Restore'
$menuKey = 'HKCU:\Software\Classes\Directory\shell\LRGEXRestore'
$taskName = 'LRGEX-Restore-Rust'

$work = 'C:\Robot'
$data = "$work\Data"
$cloud = "$work\Cloud\LRGEX-Restore"          # the backup folder
$list = "$cloud\.lrgex\junction-config.json"
$lastRun = "$cloud\.lrgex\last-sync-complete"
$normal = "$data\Saves"
$plain = "$data\R"
$special = "$data\R&D"
$game = "$data\Game"
$protected = $normal, $plain, $special, "$data\حفظ الألعاب", $game
$withoutAutoRestore = @($plain)

New-Item -ItemType Directory $work, $data, $cloud, $Results -Force | Out-Null

# ==================== TOOLS ====================

$script:tests = [Collections.Generic.List[object]]::new()
$script:baselineReady = $false
$script:tempLocks = [Collections.Generic.List[object]]::new()
$script:tempProcs = [Collections.Generic.List[object]]::new()
$script:tempVhds = [Collections.Generic.List[string]]::new()
$script:cleanListBytes = $null
$script:cleanBakBytes = $null

function Register-TempLock($stream) { if ($stream) { $script:tempLocks.Add($stream) } }
function Register-TempProcess($proc) { if ($proc) { $script:tempProcs.Add($proc) } }
function Register-TempVhd([string]$diskPath) { if ($diskPath) { $script:tempVhds.Add($diskPath) } }

function Dismount-Vhd([string]$diskPath) {
    if (-not $diskPath -or -not (Test-Path -LiteralPath $diskPath)) { return }
    $dp = "$work\detach-vhd.txt"
    try {
        Set-Content $dp "select vdisk file=`"$diskPath`"`ndetach vdisk"
        diskpart /s $dp | Out-Null
    } catch {}
    Remove-Item -LiteralPath $diskPath, $dp -Force -ErrorAction SilentlyContinue
}

# Releases every temporary lock, child process, open window and mounted VHD from the test.
function Clear-TestResources {
    try { Close-Window } catch {}
    foreach ($l in @($script:tempLocks)) { try { $l.Dispose() } catch {} }
    $script:tempLocks.Clear()
    foreach ($p in @($script:tempProcs)) {
        try {
            if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue; $p.WaitForExit(5000) | Out-Null }
        } catch {}
    }
    $script:tempProcs.Clear()
    foreach ($v in @($script:tempVhds)) { Dismount-Vhd $v }
    $script:tempVhds.Clear()
    if ($script:looks) { $script:looks.Clear() }
}

# One shared recovery after ANY failed test so one failure never cascades into later tests.
function Reset-AfterFailure {
    try {
        # Kill any stray LRGEXRestore processes (window or background sync) before resetting state.
        Get-Process ([IO.Path]::GetFileNameWithoutExtension($exeName)) -ErrorAction SilentlyContinue |
            Stop-Process -Force -ErrorAction SilentlyContinue
        # Detach any leftover robot VHD files and clean temporary Epic manifests.
        foreach ($vhd in @(Get-ChildItem -LiteralPath $work -Filter '*.vhd' -File -ErrorAction SilentlyContinue)) {
            Dismount-Vhd $vhd.FullName
        }
        Remove-Item "$env:ProgramData\Epic\EpicGamesLauncher\Data\Manifests\lrgex-robot-*.item" -Force -ErrorAction SilentlyContinue
        # Restore junction-config.json / .bak if a test failed while they were damaged or modified to format 99.
        $listOk = $false
        if (Test-Path -LiteralPath $list) {
            try {
                $doc = Get-Content -LiteralPath $list -Raw | ConvertFrom-Json
                if ($null -ne $doc.Junctions -and ($null -eq $doc.Format -or [int]$doc.Format -le 1)) { $listOk = $true }
            } catch {}
        }
        if (-not $listOk -and $null -ne $script:cleanListBytes) {
            [IO.File]::WriteAllBytes($list, $script:cleanListBytes)
            if ($null -ne $script:cleanBakBytes) { [IO.File]::WriteAllBytes("$list.bak", $script:cleanBakBytes) }
        }
        # Reconnect the real $cloud home and make sure the schedule is enabled.
        $curHome = (Get-ItemProperty $homeKey -ErrorAction SilentlyContinue).HomePath
        $curTask = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        if ($curHome -ne $cloud -or -not $curTask -or -not (Test-Path $menuKey)) {
            Lr-Run init $cloud --direct --yes | Out-Null
        }
        Enable-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue | Out-Null
        # Reset settings to baseline defaults.
        Lr-Run config set interval 1440 | Out-Null
        Lr-Run config set max-versions 2 | Out-Null
        Lr-Run config set exclusions ' ' | Out-Null
        # Restore exact protected list: remove any extra folders, re-add any missing baseline folder.
        $rList = Lr-Run list --json
        if ($rList.Code -eq 0) {
            $curFolders = @((($rList.Out | ConvertFrom-Json).folders))
            foreach ($f in $curFolders) {
                if ($f.path -notin $protected) {
                    Lr-Run remove $f.path --delete-backup --yes | Out-Null
                }
            }
            $curPaths = @($curFolders.path)
            foreach ($p in $protected) {
                if ($p -notin $curPaths) {
                    if (-not (Test-Path -LiteralPath $p)) { New-Item -ItemType Directory $p -Force | Out-Null }
                    Lr-Run add $p --no-sync | Out-Null
                }
                $wantAr = if ($p -in $withoutAutoRestore) { 'off' } else { 'on' }
                Lr-Run config set auto-restore $p $wantAr | Out-Null
            }
        }
        # Remove extra folders under $data and known temporary scratch folders.
        foreach ($item in @(Get-ChildItem -LiteralPath $data -Force -ErrorAction SilentlyContinue)) {
            if ($item.FullName -notin $protected) {
                Remove-Item -LiteralPath $item.FullName -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
        foreach ($tmpDir in "$work\EmptyDestination", "$work\Too big", "$work\SecondDiskSaves", "$work\wal_snap", "$work\wpn-check", "$work\Small", "$env:APPDATA\LRGEXOldDiskStory") {
            Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
        }
        # Restore any baseline folder that was left missing or empty on disk.
        foreach ($p in $protected) {
            $hasFiles = (Test-Path -LiteralPath $p) -and (@(Get-ChildItem -LiteralPath $p -Recurse -File -Force -ErrorAction SilentlyContinue).Count -gt 0)
            if (-not $hasFiles) {
                Lr-Run restore $p --yes | Out-Null
            }
        }
        # Clear stray per-PC problem/old-backup state files left by a failed test and sync clean.
        Remove-Item "$env:LOCALAPPDATA\LRGEX\Restore\problem-state-*.json" -Force -ErrorAction SilentlyContinue
        Remove-Item "$env:LOCALAPPDATA\LRGEX\Restore\old-backups-*.json" -Force -ErrorAction SilentlyContinue
        Lr-Run sync | Out-Null
    } catch {
        Write-Host "      [reset-warn] $($_.Exception.Message)" -ForegroundColor Yellow
    }
}

function Test([string]$name, [scriptblock]$body) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    if ($script:baselineReady -and (Test-Path -LiteralPath $list)) {
        try {
            $doc = Get-Content -LiteralPath $list -Raw | ConvertFrom-Json
            if ($null -ne $doc.Junctions -and ($null -eq $doc.Format -or [int]$doc.Format -le 1)) {
                $script:cleanListBytes = [IO.File]::ReadAllBytes($list)
                if (Test-Path -LiteralPath "$list.bak") { $script:cleanBakBytes = [IO.File]::ReadAllBytes("$list.bak") }
            }
        } catch {}
    }
    try {
        $proof = "$(& $body)"
        $ok = $true
    } catch {
        $proof = "$($_.Exception.Message)"
        $ok = $false
    } finally {
        Clear-TestResources
        if (-not $ok -and $script:baselineReady) {
            Reset-AfterFailure
        }
    }
    $script:tests.Add([pscustomobject]@{ Test = $name; Passed = $ok; Seconds = [int]$clock.Elapsed.TotalSeconds; Proof = $proof.Trim() })
    Write-Host ('{0}  {1}' -f $(if ($ok) { 'PASS' } else { 'FAIL' }), $name) -ForegroundColor $(if ($ok) { 'Green' } else { 'Red' })
    Write-Host "      $($proof.Trim())"
}

function Need($ok, [string]$message) { if (-not $ok) { throw $message } }

# Runs `lr` like a customer who has just opened a new terminal.
function Lr-Run {
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
    $errors = "$work\stderr.txt"
    $out = (& lr.cmd @args 2>$errors) -join "`n"
    $code = $LASTEXITCODE
    $text = ("$out`n$(Get-Content $errors -Raw)" -replace '\s+', ' ').Trim()
    [pscustomobject]@{ Code = $code; Out = $out; Text = $text; Short = "'lr $args' -> exit code ${code}: " + $text.Substring(0, [Math]::Min(300, $text.Length)) }
}

function Good { $r = Lr-Run @args; Need ($r.Code -eq 0) $r.Short; $r }
function Json { (Good @args '--json').Out | ConvertFrom-Json }

function Get-Protected {
    @((Json list).folders | Sort-Object path | ForEach-Object { "$($_.path)|$([bool]$_.auto_restore)" }) -join "`n"
}

# Every file below a folder with its content, as "relative path|hash".
function Get-Files([string]$folder) {
    @(Get-ChildItem -LiteralPath $folder -Recurse -File -Force | ForEach-Object {
        "$($_.FullName.Substring($folder.Length))|$((Get-FileHash -LiteralPath $_.FullName).Hash)"
    } | Sort-Object)
}

function Need-Same($expected, $actual, [string]$what) {
    $different = @(Compare-Object @($expected) @($actual) | ForEach-Object { "$($_.SideIndicator) $($_.InputObject)" })
    Need (@($expected).Count -gt 0) "Nothing to compare: $what"
    Need ($different.Count -eq 0) "$($different.Count) differences in ${what}: $(($different | Select-Object -First 3) -join ' / ')"
}

function Clear-Folder([string]$folder) { Get-ChildItem -LiteralPath $folder -Force | Remove-Item -Recurse -Force }
function Get-Backups { @(Get-Files "$cloud\backup") + @(Get-Files "$cloud\_versions") }

function New-RandomFile([string]$path, [long]$size) {
    New-Item -ItemType Directory (Split-Path $path) -Force | Out-Null
    $bytes = [byte[]]::new($size)
    [Random]::Shared.NextBytes($bytes)
    [IO.File]::WriteAllBytes($path, $bytes)
}

function Install([string]$setup, [string]$forWhom) {
    $p = Start-Process $setup -ArgumentList '/VERYSILENT', '/NORESTART', '/SUPPRESSMSGBOXES', $forWhom -Wait -PassThru
    Need ($p.ExitCode -eq 0) "The installer ended with exit code $($p.ExitCode)"
}

function Uninstall([string]$folder) {
    Start-Process "$folder\unins000.exe" -ArgumentList '/VERYSILENT', '/NORESTART', '/SUPPRESSMSGBOXES' -Wait
    # The uninstaller continues for a moment in a copy of itself
    for ($i = 0; $i -lt 30 -and (Test-Path $folder); $i++) { Start-Sleep 1 }
    Need (-not (Test-Path $folder)) "$folder is still there"
}

# One home, one schedule, one right-click entry and one `lr`, all for the same backup folder.
function Need-OneOfEverything {
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
    $commands = @(Get-Command lr.cmd -All -ErrorAction SilentlyContinue)
    Need ($commands.Count -eq 1) "$($commands.Count) times lr.cmd in PATH: $($commands.Source -join ', ')"
    $registered = (Get-ItemProperty $homeKey).HomePath
    Need ($registered -eq $cloud) "The backup folder is '$registered'"
    $tasks = @(Get-ScheduledTask | Where-Object { "$($_.Actions.Execute)" -like "*$exeName*" })
    Need ($tasks.Count -eq 1 -and $tasks[0].TaskName -eq $taskName) "$($tasks.Count) scheduled tasks: $($tasks.TaskName -join ', ')"
    Need ("$($tasks[0].Actions.Execute)".Trim('"') -eq "$cloud\$exeName") "The schedule starts $($tasks[0].Actions.Execute)"
    $menu = (Get-ItemProperty -LiteralPath "$menuKey\command").'(default)'
    Need ("$menu" -like "*$cloud\$exeName*") "The right-click menu starts '$menu'"
    "one lr ($($commands[0].Source)), one backup folder, one schedule, one right-click entry"
}

# Pause the Windows scheduled task while taking approved screenshots so a background
# sync cannot fire mid-capture and turn the green bar amber. Always re-enables in finally.
function With-SchedulePaused([scriptblock]$body) {
    $task = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    $wasEnabled = $task -and ($task.State -ne 'Disabled')
    if ($wasEnabled) {
        Disable-ScheduledTask -TaskName $taskName | Out-Null
        for ($i = 0; $i -lt 60; $i++) {
            $st = (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue).State
            if ($st -ne 'Running') { break }
            Start-Sleep -Milliseconds 500
        }
    }
    try {
        & $body
    } finally {
        if ($wasEnabled) {
            Enable-ScheduledTask -TaskName $taskName | Out-Null
        }
    }
}

. "$PSScriptRoot\window.ps1"

# ==================== THE PUBLIC VERSION, AS THE CUSTOMER HAS IT TODAY ====================

Write-Host "`n== The public version" -ForegroundColor Cyan
Invoke-WebRequest $publicSetup -OutFile "$work\public.exe"
Install "$work\public.exe" '/CURRENTUSER'
$oldVersion = (Get-Item "$userApp\$exeName").VersionInfo.ProductVersion.Trim()

foreach ($folder in $normal, $plain, $special, "$data\حفظ الألعاب", "$game\111\savedata") {
    New-RandomFile "$folder\small.txt" 1KB
    New-RandomFile "$folder\sub folder\middle.dat" 200KB
    New-RandomFile "$folder\big.dat" 3MB
}
# 1.7.5 has no commands and its first setup needs clicks. So this writes the same files that its
# setup writes. The backups are made by the public version itself.
Copy-Item "$userApp\$exeName" $cloud
New-Item -ItemType Directory "$cloud\.lrgex" -Force | Out-Null
Set-Content "$cloud\.lrgex\home" 'LRGEX Restore Home' -NoNewline
New-Item $homeKey -Force | Out-Null
Set-ItemProperty $homeKey HomePath $cloud
@{
    Junctions = @($protected | ForEach-Object {
        @{ SourcePath = $_; AutoRestore = $_ -notin $withoutAutoRestore; Created = '2026-01-01 12:00:00 PM'; IsGame = $false }
    })
    SyncIntervalMinutes = 1440; ExcludedNames = @(); MaxVersions = 2
} | ConvertTo-Json -Depth 4 | Set-Content $list -Encoding utf8NoBOM

function Backup-WithPublicVersion {
    Remove-Item $lastRun -ErrorAction SilentlyContinue
    Start-Process "$cloud\$exeName" -ArgumentList '-sync' -Wait
    if (-not (Test-Path $lastRun)) { throw "The public version made no backup.`n$(Get-Content "$cloud\.lrgex\sync.log" -Tail 20 | Out-String)" }
}
Backup-WithPublicVersion
$first = @{}; foreach ($folder in $protected) { $first[$folder] = Get-Files $folder }
Start-Sleep 2
foreach ($folder in $protected) { New-RandomFile "$folder\small.txt" 2KB; New-RandomFile "$folder\new.txt" 1KB }
Backup-WithPublicVersion
$second = @{}; foreach ($folder in $protected) { $second[$folder] = Get-Files $folder }
$allFiles = Get-Files $data
$oldBackups = Get-Backups
$oldList = @($protected | Sort-Object | ForEach-Object { "$_|$($_ -notin $withoutAutoRestore)" }) -join "`n"
Write-Host "Version $oldVersion made $($oldBackups.Count) backup files of $($protected.Count) folders."

# ==================== UPDATE ====================

Write-Host "`n== The update" -ForegroundColor Cyan

Test 'Update with the installer' {
    Install $NewSetup '/CURRENTUSER'
    $version = (Json version).version
    Need ((Get-Item "$userApp\$exeName").VersionInfo.ProductVersion.Trim() -eq $version) "lr says $version"
    Need-Same $allFiles (Get-Files $data) 'the files of the customer'
    Need-Same $oldBackups (Get-Backups) 'the backups'
    Need ((Get-Protected) -eq $oldList) "The list changed: $(Get-Protected)"
    "$oldVersion -> $version, no file, backup or setting changed"
}

Test 'Connect the existing backup folder, twice' {
    foreach ($i in 1, 2) { $r = Good init $cloud --direct --yes }
    Need ((Get-Protected) -eq $oldList) "The list changed: $(Get-Protected)"
    Need-Same $oldBackups (Get-Backups) 'the backups'
    Need-OneOfEverything
}
$script:baselineReady = $true

Test 'Update from the public version makes no From before this Windows entry' {
    $oldLists = @(Get-ChildItem "$env:LOCALAPPDATA\LRGEX\Restore\old-backups-*.json" -ErrorAction SilentlyContinue)
    Need ($oldLists.Count -eq 0) "Update from $oldVersion should NOT create an old-backups list, found: $($oldLists.Name -join ', ')"
    $folders = @((Json list).folders)
    foreach ($f in $folders) {
        Need (-not $f.from_before_windows) "Unexpected From before this Windows flag after update on $($f.name)"
    }
    "update from $oldVersion created no old-backups list and no From before this Windows entry"
}

Test 'Restore the backups of the public version' {
    foreach ($folder in $protected) { Clear-Folder $folder }
    Good restore --all --yes | Out-Null
    foreach ($folder in $protected) { Need-Same $second[$folder] (Get-Files $folder) $folder }
    "$($allFiles.Count) files are the same"
}

Test 'Restore the older versions of the public version' {
    foreach ($folder in $protected) {
        $id = @((Json versions $folder).versions.id | Sort-Object)[0]
        Need $id "No older version of $folder"
        Good versions restore $folder $id --yes | Out-Null
        Need-Same $first[$folder] (Get-Files $folder) $folder
    }
    "$($protected.Count) folders are as they were in the first backup"
}

# ==================== EVERY DAY ====================

Write-Host "`n== Every day" -ForegroundColor Cyan

Test 'Back up, lose the files, restore' {
    foreach ($folder in $protected) { New-RandomFile "$folder\today.txt" 5KB }
    $now = Get-Files $data
    Good sync | Out-Null
    foreach ($folder in $protected) { Remove-Item -LiteralPath $folder -Recurse -Force }
    Good restore --all --yes | Out-Null
    Need-Same $now (Get-Files $data) 'the files'
    "$($now.Count) files are the same"
}

Test 'Auto-restore brings a missing folder back, and only when it is on' {
    $before = Get-Files $normal
    Remove-Item -LiteralPath $normal, $plain -Recurse -Force
    Lr-Run sync | Out-Null
    Need-Same $before (Get-Files $normal) $normal
    Need (-not (Test-Path -LiteralPath $plain)) "$plain came back, but auto-restore is off for it"
    Good restore $plain --yes | Out-Null
    'the folder with auto-restore came back, the other one waited'
}

Test 'The Windows schedule makes a backup' {
    $localSyncGlob = "$env:LOCALAPPDATA\LRGEX\Restore\last-sync-*"
    try {
        Good config set interval 1 | Out-Null
        # Wait if the newly registered 1-minute task happened to start immediately.
        for ($i = 0; $i -lt 60; $i++) {
            if ((Get-ScheduledTask $taskName).State -ne 'Running') { break }
            Start-Sleep -Milliseconds 500
        }
        Remove-Item $localSyncGlob -ErrorAction SilentlyContinue

        # Scheduled start 1: backs up scheduled_1.txt and removes legacy shared marker.
        New-RandomFile "$normal\scheduled_1.txt" 5KB
        Start-ScheduledTask $taskName
        $m1File = $null
        for ($i = 0; $i -lt 90; $i++) {
            $m1File = Get-ChildItem $localSyncGlob -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($m1File -and (Get-ScheduledTask $taskName).State -ne 'Running') { break }
            Start-Sleep 1
        }
        Need ([bool]$m1File) "No per-PC sync marker after 90 seconds. Task result: $((Get-ScheduledTaskInfo $taskName).LastTaskResult)"
        Need (-not (Test-Path $lastRun)) "Old shared marker $lastRun was not removed"
        $m1 = [long](Get-Content $m1File.FullName -Raw).Trim()

        # Scheduled start 2 (one real 1-minute interval after start 1): must also run and back up scheduled_2.txt!
        New-RandomFile "$normal\scheduled_2.txt" 5KB
        while (([DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - $m1) -lt 60) {
            Start-Sleep 1
        }
        Start-ScheduledTask $taskName
        $m2 = $m1
        for ($i = 0; $i -lt 90; $i++) {
            $cur = Get-ChildItem $localSyncGlob -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($cur) {
                $val = [long](Get-Content $cur.FullName -Raw).Trim()
                if ($val -gt $m1 -and (Get-ScheduledTask $taskName).State -ne 'Running') {
                    $m2 = $val
                    break
                }
            }
            Start-Sleep 1
        }
        Need ($m2 -gt $m1) "Second scheduled start one interval later did not advance marker (m1=$m1, m2=$m2)"

        $now = Get-Files $normal
        Clear-Folder $normal
        Good restore $normal --yes | Out-Null
        Need-Same $now (Get-Files $normal) $normal
        'two scheduled starts one interval apart both made backups (and old shared marker removed)'
    } finally {
        Good config set interval 1440 | Out-Null
    }
}

Test 'Difficult files: 2,000 files, long paths, strange names, hidden, read-only and empty' {
    $folder = "$data\Difficult"
    $long = $folder; foreach ($i in 1..12) { $long += "\a folder with a long name number $i" }
    foreach ($i in 1..2000) {
        $dir = "$folder\many\$($i % 40)"
        [IO.Directory]::CreateDirectory($dir) | Out-Null
        [IO.File]::WriteAllText("$dir\file $i.txt", "content $i")
    }
    [IO.Directory]::CreateDirectory($long) | Out-Null
    [IO.File]::WriteAllText("$long\deep.txt", 'deep')
    foreach ($name in 'اسم عربي.txt', '日本語.txt', 'émoji 🎮.txt', "it's 100% & [1] {2} ^ !.txt", '.dotfile') { [IO.File]::WriteAllText("$folder\$name", $name) }
    [IO.File]::WriteAllText("$folder\empty.txt", '')
    foreach ($attribute in 'Hidden', 'ReadOnly', 'System') {
        [IO.File]::WriteAllText("$folder\$attribute.txt", $attribute)
        [IO.File]::SetAttributes("$folder\$attribute.txt", $attribute)
    }
    [IO.File]::WriteAllText("$folder\no-archive.txt", 'clean')
    [IO.File]::SetAttributes("$folder\no-archive.txt", 'Normal')
    $emptyHidden = "$folder\empty_hidden"
    $emptyNested = "$folder\empty_parent\empty_readonly"
    [IO.Directory]::CreateDirectory($emptyHidden) | Out-Null
    [IO.Directory]::CreateDirectory($emptyNested) | Out-Null

    # Give representative files (including the >400-char deep path) and empty folders distinct creation dates & marks
    $cDate1 = [DateTime]::new(2021, 6, 15, 10, 20, 30, [DateTimeKind]::Utc)
    $cDate2 = [DateTime]::new(2020, 3, 10, 8, 0, 0, [DateTimeKind]::Utc)
    [IO.File]::SetCreationTimeUtc("$folder\Hidden.txt", $cDate1)
    [IO.File]::SetCreationTimeUtc("$folder\System.txt", $cDate2)
    [IO.File]::SetCreationTimeUtc("$folder\no-archive.txt", $cDate2)
    [IO.File]::SetCreationTimeUtc("\\?\$long\deep.txt", $cDate1)
    [IO.File]::SetAttributes("\\?\$long\deep.txt", ([IO.FileAttributes]::Hidden -bor [IO.FileAttributes]::ReadOnly))
    [IO.Directory]::SetCreationTimeUtc($emptyHidden, $cDate1)
    [IO.File]::SetAttributes($emptyHidden, ([IO.FileAttributes]::Hidden -bor [IO.FileAttributes]::System))
    [IO.Directory]::SetCreationTimeUtc($emptyNested, $cDate2)
    [IO.File]::SetAttributes($emptyNested, [IO.FileAttributes]::ReadOnly)

    $markMask = [int]([IO.FileAttributes]::ReadOnly -bor [IO.FileAttributes]::Hidden -bor [IO.FileAttributes]::System -bor [IO.FileAttributes]::Archive)
    $metaTargets = @(
        @{ Path = "$folder\Hidden.txt"; IsDir = $false },
        @{ Path = "$folder\ReadOnly.txt"; IsDir = $false },
        @{ Path = "$folder\System.txt"; IsDir = $false },
        @{ Path = "$folder\no-archive.txt"; IsDir = $false },
        @{ Path = "\\?\$long\deep.txt"; IsDir = $false },
        @{ Path = $emptyHidden; IsDir = $true },
        @{ Path = $emptyNested; IsDir = $true }
    )
    $metaBefore = foreach ($t in $metaTargets) {
        $a = ([int][IO.File]::GetAttributes($t.Path)) -band $markMask
        $c = if ($t.IsDir) { [IO.Directory]::GetCreationTimeUtc($t.Path) } else { [IO.File]::GetCreationTimeUtc($t.Path) }
        [pscustomobject]@{ Path = $t.Path; IsDir = $t.IsDir; Marks = $a; Ctime = $c }
    }

    $now = Get-Files $folder
    try {
        Good add $folder | Out-Null
        Remove-Item -LiteralPath $folder -Recurse -Force
        Good restore $folder --yes | Out-Null
        Need-Same $now (Get-Files $folder) $folder
        foreach ($m in $metaBefore) {
            if ($m.IsDir) {
                Need ([IO.Directory]::Exists($m.Path)) "Empty folder missing after restore: $($m.Path)"
                $gotC = [IO.Directory]::GetCreationTimeUtc($m.Path)
            } else {
                $gotC = [IO.File]::GetCreationTimeUtc($m.Path)
            }
            $gotA = ([int][IO.File]::GetAttributes($m.Path)) -band $markMask
            Need ($gotA -eq $m.Marks) "Marks changed on $($m.Path): got $gotA want $($m.Marks)"
            $diff = [Math]::Abs(($gotC - $m.Ctime).TotalSeconds)
            Need ($diff -le 2) "Creation date changed on $($m.Path): got $gotC want $($m.Ctime)"
        }
        "$($now.Count) files + empty folders, marks & creation dates are the same, longest path has $($long.Length + 9) letters"
    } finally {
        Lr-Run remove $folder --delete-backup --yes | Out-Null
        Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Test 'Every command, in text and in JSON' {
    $before = Get-Protected
    $export = "$work\list.json"
    $commands = @('status'), @('list'), @('versions', $normal), @('log'), @('config', 'show'), @('scan'), @('help'), @('version'),
        @('config', 'set', 'interval', '1440'), @('config', 'set', 'max-versions', '2'), @('config', 'set', 'exclusions', 'node_modules,*.tmp'),
        @('config', 'set', 'exclusions', ' '), @('config', 'set', 'auto-restore', $plain, 'on'), @('config', 'set', 'auto-restore', $plain, 'off'),
        @('config', 'export', $export), @('config', 'import', $export, '--yes'), @('sync', $normal)
    foreach ($command in $commands) {
        Good @command | Out-Null
        Need (Json @command) "No JSON: $command"
    }
    Good --help | Out-Null
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    Need-OneOfEverything | Out-Null
    "$($commands.Count) commands"
}

Test 'R and R&D are never mixed up' {
    $before = Get-Protected
    $files = Get-Files $data
    Good remove $special | Out-Null
    $now = Get-Protected
    Need ($now -notlike "*$special|*") "$special is still in the list"
    Need ($now -like "*$plain|*") "$plain left the list"
    Good add $special | Out-Null
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    # CMD cuts this at the &, so `lr` must stop
    $cut = cmd /d /c "(lr remove $special) 2>&1"
    Need ("$cut" -like '*Did you mean*') "It did not stop: $cut"
    Need ((Get-Protected) -eq $before) 'The list changed'
    Need-Same $files (Get-Files $data) 'the files'
    'only the exact folder was removed and added, the cut path stopped'
}

Test 'Find Game Saves finds games and no programs' {
    New-RandomFile "$env:LOCALAPPDATA\RobotGame\Saved\SaveGames\slot1.sav" 1KB
    New-RandomFile "$env:APPDATA\Sekiro\76561190000000001\S0000.sl2" 1KB
    New-RandomFile "$env:APPDATA\RobotProgram\settings.json" 1KB
    $found = (Json scan).found
    foreach ($path in "$env:LOCALAPPDATA\RobotGame\Saved\SaveGames", "$env:APPDATA\Sekiro") {
        $hit = @($found | Where-Object protect_path -eq $path)
        Need ($hit.Count -eq 1 -and $hit[0].sure -and $hit[0].size_bytes -eq 1KB) "$path was not found once, with its size: $($hit | ConvertTo-Json -Compress)"
    }
    Need (@($found | Where-Object name -like 'Sekiro: Shadows Die Twice').Count -eq 1) 'The real name of the game is missing'
    Need (-not ($found.protect_path -like '*RobotProgram*')) 'It offered a program'
    foreach ($place in $env:USERPROFILE, $env:LOCALAPPDATA, $env:APPDATA, [Environment]::GetFolderPath('MyDocuments')) {
        Need ($found.protect_path -notcontains $place) "It offered all of $place"
    }
    "$($found.Count) found: $($found.name -join ', ')"
}

Test 'After a restore the save moves to the new player ID' {
    $sekiro = "$env:APPDATA\Sekiro"
    try {
        foreach ($folder in $sekiro) { Good add $folder | Out-Null; Remove-Item $folder -Recurse -Force }
        Remove-Item -LiteralPath $game -Recurse -Force
        Good restore --all --yes | Out-Null
        $oldGame = Get-Files "$game\111"; $oldSekiro = Get-Files "$sekiro\76561190000000001"
        # The customer starts one game today and the other one later
        New-Item -ItemType Directory "$game\222" | Out-Null
        Good sync | Out-Null
        Need-Same $oldGame (Get-Files "$game\222") 'the first game'
        New-Item -ItemType Directory "$sekiro\76561190000000002" | Out-Null
        Good sync | Out-Null
        Need-Same $oldSekiro (Get-Files "$sekiro\76561190000000002") 'the second game'
        Need-Same $oldGame (Get-Files "$game\111") 'the old ID of the first game'
        'both games found their save, the old IDs are unchanged'
    } finally {
        Remove-Item "$game\222" -Recurse -Force -ErrorAction SilentlyContinue
        Lr-Run remove $sekiro --delete-backup --yes | Out-Null
    }
}

Test 'Adding a known game by hand lights up its game circle' {
    $sekiro = "$env:APPDATA\Sekiro"
    $before = Get-Protected
    try {
        Good add $sekiro --no-sync | Out-Null
        $entry = @((Json list).folders | Where-Object path -eq $sekiro)
        Need ($entry.Count -eq 1 -and $entry[0].is_game -eq $true) "Sekiro was not marked as a game: $($entry | ConvertTo-Json -Compress)"
        'Sekiro added by hand has is_game = true'
    } finally {
        Good remove $sekiro --delete-backup --yes | Out-Null
        Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    }
}

# ==================== WHEN SOMETHING GOES WRONG ====================

Write-Host "`n== When something goes wrong" -ForegroundColor Cyan

Test 'Wrong command, missing folder, question without a person' {
    foreach ($case in @(2, 'nonsense'), @(1, 'add', "$data\does not exist"), @(1, 'restore', "$data\does not exist", '--yes'), @(2, 'restore', $normal)) {
        $command = @($case | Select-Object -Skip 1)
        $r = Lr-Run @command
        Need ($r.Code -eq $case[0]) "Expected exit code $($case[0]): $($r.Short)"
    }
    'exit codes 2, 1, 1 and 2, nothing was done'
}

Test 'The backup file is locked by the cloud drive' {
    $archive = @(Get-ChildItem "$cloud\backup" -Recurse -File | Where-Object Name -like 'Saves*')[0].FullName
    Need $archive 'No backup of Saves found'
    $hash = (Get-FileHash $archive).Hash
    New-RandomFile "$normal\locked.txt" 5KB
    $lock = [IO.File]::Open($archive, 'Open', 'Read', 'None')
    try { $r = Lr-Run sync $normal } finally { $lock.Close() }
    Need ($r.Code -eq 1) "It said that everything is fine: $($r.Short)"
    Need ((Get-FileHash $archive).Hash -eq $hash) 'The last good backup was changed'
    Good sync $normal | Out-Null
    'it told the truth, kept the last good backup, and worked again afterwards'
}

Test 'Restore while a game keeps a file open' {
    New-RandomFile "$normal\not backed up.txt" 5KB
    $before = Get-Files $normal
    $lock = [IO.File]::Open("$normal\not backed up.txt", 'Open', 'Read', 'None')
    try { $r = Lr-Run restore $normal --yes } finally { $lock.Close() }
    Need ($r.Code -eq 1) "It said that everything is fine: $($r.Short)"
    Need-Same $before (Get-Files $normal) $normal
    'it failed with a message and the folder is exactly as before'
}

Test 'The folder list is damaged' {
    $good = [IO.File]::ReadAllBytes($list); $goodCopy = [IO.File]::ReadAllBytes("$list.bak")
    $before = Get-Protected; $backups = Get-Backups
    try {
        foreach ($file in $list, "$list.bak") { [IO.File]::WriteAllText($file, 'damaged') }
        $r = Lr-Run sync
        Need ($r.Code -eq 1) "It said that everything is fine: $($r.Short)"
        foreach ($file in $list, "$list.bak") { Need ([IO.File]::ReadAllText($file) -eq 'damaged') "It wrote over $file" }
        Need-Same $backups (Get-Backups) 'the backups'
        [IO.File]::WriteAllBytes("$list.bak", $goodCopy)
        $now = Get-Protected
        Need ($now -eq $before) "The copy is not up to date, these folders are not protected any more: $((Compare-Object ($before -split "`n") ($now -split "`n")).InputObject -join ', ')"
    } finally {
        [IO.File]::WriteAllBytes($list, $good); [IO.File]::WriteAllBytes("$list.bak", $goodCopy)
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    'it stopped, changed nothing, and recovered by itself from the copy'
}

Test 'The power goes off in the middle of a backup' {
    $folder = "$data\Large"
    $p = $null
    try {
        foreach ($i in 1..4) { New-RandomFile "$folder\$i.dat" 100MB }
        $one = Get-Files $folder
        Good add $folder | Out-Null

        $backupDir = @(Get-ChildItem "$cloud\backup" -Directory | Where-Object Name -like 'Large_*')[0].FullName
        Need $backupDir 'Backup directory for Large was not found'

        # Cut power only once the new temporary archive exists on disk and has data written while
        # the backup process is still running. If the runner finishes before we catch it, add more
        # incompressible data and retry (up to 3 attempts), never passing without testing the cut.
        $cut = $false
        $cutProof = ''
        $fileCount = 4
        for ($attempt = 1; $attempt -le 3 -and -not $cut; $attempt++) {
            if ($attempt -gt 1) {
                for ($j = 1; $j -le 4; $j++) {
                    $fileCount++
                    New-RandomFile "$folder\$fileCount.dat" 100MB
                }
                $one = Get-Files $folder
                Good sync $folder | Out-Null
            }
            for ($k = 1; $k -le $fileCount; $k++) { New-RandomFile "$folder\$k.dat" 100MB }

            $p = Start-Process "$userApp\$exeName" -ArgumentList 'sync', "`"$folder`"" -PassThru -WindowStyle Hidden
            Register-TempProcess $p
            $clock = [Diagnostics.Stopwatch]::StartNew()
            while (-not $p.HasExited -and $clock.Elapsed.TotalSeconds -lt 120) {
                $tmp = Get-ChildItem -LiteralPath $backupDir -Filter 'lrgex_*.tar.zst.tmp' -File -ErrorAction SilentlyContinue | Select-Object -First 1
                if ($tmp -and $tmp.Length -gt 0) {
                    $seenSize = $tmp.Length
                    $seenTmp = $tmp.FullName
                    if (-not $p.HasExited) {
                        try { Stop-Process -Id $p.Id -Force -ErrorAction Stop } catch {}
                        $p.WaitForExit()
                        # A normal finished sync always renames or removes its .tmp archive before exiting.
                        # The .tmp file remaining after the kill proves a real mid-write cut before swap.
                        if (Test-Path -LiteralPath $seenTmp) {
                            $cut = $true
                            $cutProof = "cut attempt $attempt at $([Math]::Round($seenSize / 1MB, 1)) MB written of $($fileCount * 100) MB"
                        }
                        break
                    }
                }
                Start-Sleep -Milliseconds 10
            }
            if (-not $p.HasExited) {
                Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
                $p.WaitForExit()
            }
        }
        Need $cut 'The backup could not be caught mid-write in 3 attempts (up to 1200 MB), so nothing was tested'

        Clear-Folder $folder
        Good restore $folder --yes | Out-Null
        Need-Same $one (Get-Files $folder) 'the restored previous complete backup after power cut'

        Good sync | Out-Null
        "the last complete backup could be restored ($cutProof), and the next backup worked"
    } finally {
        if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue; $p.WaitForExit() }
        Lr-Run remove $folder --delete-backup --yes | Out-Null
        Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Test 'The disk of the backup folder is full, and back to the first backup folder' {
    $disk = "$work\small.vhd"; $mount = "$work\Small"
    New-Item -ItemType Directory $mount -Force | Out-Null
    $create = "create vdisk file=`"$disk`" maximum=80`nselect vdisk file=`"$disk`"`nattach vdisk`ncreate partition primary`nformat fs=ntfs quick`nassign mount=`"$mount`""
    Set-Content "$work\disk.txt" $create
    diskpart /s "$work\disk.txt" | Out-Null
    Need ($LASTEXITCODE -eq 0) 'The small disk could not be created'
    Register-TempVhd $disk
    $before = Get-Protected
    try {
        Good init "$mount\Full" --direct --yes | Out-Null
        New-RandomFile "$work\Too big\big.dat" 120MB
        $files = Get-Files "$work\Too big"
        $r = Lr-Run add "$work\Too big"
        Need ($r.Code -eq 1) "It said that everything is fine: $($r.Short)"
        Need-Same $files (Get-Files "$work\Too big") 'the files of the customer'
        $r = Lr-Run status
        Need ($r.Text -notmatch 'All (folders )?(are )?protected') "Status says it is protected: $($r.Short)"
    } finally {
        Good init $cloud --direct --yes | Out-Null
        Dismount-Vhd $disk
        Remove-Item -LiteralPath "$work\Too big", $mount, "$work\disk.txt" -Recurse -Force -ErrorAction SilentlyContinue
    }
    Need ((Get-Protected) -eq $before) 'The first list is different afterwards'
    Need-OneOfEverything | Out-Null
    'it told the truth, and the first backup folder works as before'
}

Test 'A Windows-drive folder stays on C: even when the old Windows disk is plugged in' {
    $used = @((Get-PSDrive -PSProvider FileSystem).Name)
    $letter = @('G','H','I','J','K','L','M','N','O','P','Q','R','S','T','U','V','W','X','Y','Z') |
        Where-Object { $_ -notin $used } | Select-Object -First 1
    Need ($null -ne $letter) 'No free drive letter for the old disk'
    $disk = "$work\old-windows.vhd"
    $script = "$work\old-disk.txt"
    $sysDrive = $env:SystemDrive
    $sysFolder = "$env:APPDATA\LRGEXOldDiskStory"
    $rel = $sysFolder.Substring(3)
    $oldFolder = "${letter}:\$rel"
    $before = Get-Protected

    $create = "create vdisk file=`"$disk`" maximum=80`nselect vdisk file=`"$disk`"`nattach vdisk`ncreate partition primary`nformat fs=ntfs quick`nassign letter=$letter"
    Set-Content $script $create
    diskpart /s $script | Out-Null
    Need ($LASTEXITCODE -eq 0) 'The old disk VHD could not be created'
    Register-TempVhd $disk

    try {
        $volId = Wait-For { (Get-Volume -DriveLetter $letter -ErrorAction SilentlyContinue).UniqueId } "Could not read volume GUID of ${letter}:" 20
        Need ($volId -match '(\{[^}]+\})') "Could not read volume GUID of ${letter}: ($volId)"
        $vhdGuid = $Matches[1]

        New-Item -ItemType Directory $sysFolder, $oldFolder -Force | Out-Null
        Set-Content "$sysFolder\save.txt" 'new-pc-v1' -NoNewline
        Set-Content "$oldFolder\save.txt" 'old-disk-v0' -NoNewline
        $oldBefore = Get-Files $oldFolder

        Good add $sysFolder | Out-Null

        foreach ($cfgFile in @($list, "$list.bak")) {
            if (Test-Path $cfgFile) {
                $doc = Get-Content $cfgFile -Raw | ConvertFrom-Json
                $hit = @($doc.Junctions | Where-Object { $_.SourcePath -like '*\LRGEXOldDiskStory' })
                Need ($hit.Count -eq 1) "Expected 1 matching folder in $cfgFile, found $($hit.Count)"
                $hit[0] | Add-Member -NotePropertyName VolumeId -NotePropertyValue $vhdGuid -Force
                [IO.File]::WriteAllText($cfgFile, ($doc | ConvertTo-Json -Depth 10), [Text.UTF8Encoding]::new($false))
            }
        }

        $listed = @((Json list).folders | Where-Object { $_.name -eq 'LRGEXOldDiskStory' })
        Need ($listed.Count -eq 1) "Folder missing from lr list: $($listed.Count)"
        Need ($listed[0].path -eq $sysFolder) "Folder moved off $sysDrive to '$($listed[0].path)'"
        Need (-not $listed[0].waiting_for_move) 'Folder was marked waiting for move'

        Set-Content "$sysFolder\save.txt" 'new-pc-v2' -NoNewline
        $newFiles = Get-Files $sysFolder
        Good sync $sysFolder | Out-Null

        Clear-Folder $sysFolder
        Good restore $sysFolder --yes | Out-Null
        Need-Same $newFiles (Get-Files $sysFolder) "restored files on $sysDrive"
        Need-Same $oldBefore (Get-Files $oldFolder) 'the old disk'
    } finally {
        $rm = Lr-Run remove $sysFolder --delete-backup --yes
        if ($rm.Code -ne 0) { Lr-Run remove $oldFolder --delete-backup --yes | Out-Null }
        Remove-Item -LiteralPath $sysFolder -Recurse -Force -ErrorAction SilentlyContinue
        Set-Content $script "select vdisk file=`"$disk`"`ndetach vdisk"
        diskpart /s $script | Out-Null
        Remove-Item -LiteralPath $disk, $script -Force -ErrorAction SilentlyContinue
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    Need-OneOfEverything | Out-Null
    "stayed on $sysDrive, ignored old disk ${letter}: ($vhdGuid), backup and restore used $sysDrive"
}

Test 'Backup folder on a second disk keeps every version separate and intact' {
    $used = @((Get-PSDrive -PSProvider FileSystem).Name)
    $letter = @('G','H','I','J','K','L','M','N','O','P','Q','R','S','T','U','V','W','X','Y','Z') |
        Where-Object { $_ -notin $used } | Select-Object -First 1
    Need ($null -ne $letter) 'No free drive letter for the second backup disk'
    $disk = "$work\second-backup-disk.vhd"
    $script = "$work\second-disk.txt"
    $secondHome = "${letter}:\LRGEX-SecondDisk"
    $src = "$work\SecondDiskSaves"
    $before = Get-Protected

    $create = "create vdisk file=`"$disk`" maximum=40`nselect vdisk file=`"$disk`"`nattach vdisk`ncreate partition primary`nformat fs=ntfs quick`nassign letter=$letter"
    Set-Content $script $create
    diskpart /s $script | Out-Null
    Need ($LASTEXITCODE -eq 0) 'The second backup disk VHD could not be created'
    Register-TempVhd $disk

    try {
        Good init $secondHome --direct --yes | Out-Null
        Good config set max-versions 5 | Out-Null
        New-Item -ItemType Directory $src -Force | Out-Null

        # Backup 1 (day 1)
        [IO.File]::WriteAllText("$src\shared.txt", 'day-1-content')
        [IO.File]::WriteAllText("$src\only_day1.txt", 'from-day-1')
        $day1 = Get-Files $src
        Good add $src | Out-Null

        Start-Sleep -Milliseconds 1100

        # Backup 2 (day 2)
        [IO.File]::WriteAllText("$src\shared.txt", 'day-2-content-longer')
        Remove-Item -LiteralPath "$src\only_day1.txt" -Force
        [IO.File]::WriteAllText("$src\only_day2.txt", 'from-day-2')
        $day2 = Get-Files $src
        Good sync $src | Out-Null

        Start-Sleep -Milliseconds 1100

        # Backup 3 (day 3)
        [IO.File]::WriteAllText("$src\shared.txt", 'day-3-newest-content-here')
        Remove-Item -LiteralPath "$src\only_day2.txt" -Force
        [IO.File]::WriteAllText("$src\only_day3.txt", 'from-day-3')
        $day3 = Get-Files $src
        Good sync $src | Out-Null

        # Zero leftover .tmp files in the second-disk backup folder
        $leftoverTmp = @(Get-ChildItem -LiteralPath "$secondHome\backup" -Recurse -Filter '*.tmp' -ErrorAction SilentlyContinue)
        Need ($leftoverTmp.Count -eq 0) "Leftover .tmp file(s) on second disk: $($leftoverTmp.Name -join ', ')"

        $vers = @((Json versions $src).versions | Where-Object { -not $_.is_before_restore })
        Need ($vers.Count -eq 2) "Expected 2 saved versions on second disk, got $($vers.Count)"

        # Restore live backup -> must match day 3
        Remove-Item -LiteralPath $src -Recurse -Force
        Good restore $src --yes | Out-Null
        Need-Same $day3 (Get-Files $src) 'live backup (day 3) on second disk'

        # Restore newer saved version -> must match day 2
        Remove-Item -LiteralPath $src -Recurse -Force
        Good versions restore $src $vers[0].id --yes | Out-Null
        Need-Same $day2 (Get-Files $src) "saved version $($vers[0].id) (day 2) on second disk"

        # Restore older saved version -> must match day 1
        Remove-Item -LiteralPath $src -Recurse -Force
        Good versions restore $src $vers[1].id --yes | Out-Null
        Need-Same $day1 (Get-Files $src) "saved version $($vers[1].id) (day 1) on second disk"
    } finally {
        Good init $cloud --direct --yes | Out-Null
        if (Test-Path $src) { Remove-Item -LiteralPath $src -Recurse -Force }
        Set-Content $script "select vdisk file=`"$disk`"`ndetach vdisk"
        diskpart /s $script | Out-Null
        Remove-Item -LiteralPath $disk, $script -Force -ErrorAction SilentlyContinue
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    Need-OneOfEverything | Out-Null
    "3 backups on second disk ${letter}: kept day 1, day 2 and day 3 separate and restorable"
}

# ==================== THE WINDOW ====================

Write-Host "`n== The window" -ForegroundColor Cyan
Set-Screen

Test 'The window opens, stays open, and closes with the X' {
    $path = [Environment]::GetEnvironmentVariable('Path', 'User')
    try {
        Open-Window
        Start-Sleep 12
        Need (-not $script:app.HasExited) 'The window closed by itself after some seconds'
        $extra = "$data\Added while open"
        New-RandomFile "$extra\a.txt" 1KB
        Good add $extra | Out-Null
        Wait-For { Find-Text "✓ $($protected.Count + 1) folders protected" } 'The new folder did not appear by itself' | Out-Null
        $second = Start-Process "$cloud\$exeName" -PassThru
        Register-TempProcess $second
        Need ($second.WaitForExit(30000)) 'The second window did not close by itself within 30 seconds'
        $open = @(Get-Process ([IO.Path]::GetFileNameWithoutExtension($exeName)) -ErrorAction SilentlyContinue)
        Need ($open.Count -eq 1) "$($open.Count) windows after a second start"
        Good remove $extra --delete-backup --yes | Out-Null
        Need ([Environment]::GetEnvironmentVariable('Path', 'User') -eq $path) 'PATH changed'
        Press-X
        Need ($script:app.WaitForExit(10000)) 'The app still runs 10 seconds after the X'
        Need-OneOfEverything
    } finally { Close-Window }
}

Test 'Every part of the window looks as approved' {
    With-SchedulePaused {
        # Remove any Before restore entries left by earlier restore tests so the approved pictures
        # stay unchanged (no orange dots when nothing is kept).
        foreach ($f in $protected) {
            foreach ($v in @((Json versions $f).versions | Where-Object { $_.is_before_restore })) {
                Good versions delete $f $v.id --yes | Out-Null
            }
        }
        # Always the same time in the green bar (today at 12:00 PM, so no date is added and it is fresh)
        $status = "$cloud\.lrgex\sync-status.json"
        Good sync | Out-Null
        Remove-Item "$env:LOCALAPPDATA\LRGEX\Restore\problem-state-*.json" -ErrorAction SilentlyContinue
        $now = Get-Content $status -Raw | ConvertFrom-Json
        $now.last_sync = "$(Get-Date -Format 'yyyy-MM-dd') 12:00:00 PM"
        $now | ConvertTo-Json | Set-Content $status -Encoding utf8NoBOM
        try {
            Open-Window
            Look 'main'
            Press 'Tools'; Look 'tools'
            Press 'Find Game Saves...'
            Wait-For { Find-Text 'Add Selected' } 'The list of games did not come' 60 | Out-Null
            Look 'games'
            Press 'Cancel'
            Press 'About'; Look 'about'; Press 'OK'
            Press-Tool 'Set Sync Interval...'; Look 'question'; Press 'Cancel'
            Press 'Versions' -row 'Saves'; Look 'versions' '^v\d+\.\d+\.\d+$|^\d{4}-\d\d-\d\d '; Press 'Close'
            Select-Row 'Saves' $normal; Look 'selected'; Select-Row 'Saves' ''
            # Minimized and back, five times: nothing may stay unpainted
            foreach ($i in 1..5) {
                [Win]::ShowWindow($script:window, 6) | Out-Null
                Wait-For { [Win]::IsIconic($script:window) } 'Window did not minimize' 10 | Out-Null
                [Win]::ShowWindow($script:window, 9) | Out-Null
                Wait-For { (-not [Win]::IsIconic($script:window)) -and (Get-Area).Width -gt 200 } 'Window did not restore' 10 | Out-Null
            }
            Show-InFront
            Look 'main'
            Need-Looks 8
        } finally { Close-Window; $script:looks.Clear() }
    }
}

Test 'Buttons: protect, switch, restore, stop protecting' {
    $before = Get-Protected
    $extra = "$data\Added by hand"
    New-RandomFile "$extra\a.txt" 1KB
    try {
        Open-Window
        Press 'Toggle Auto-Restore'; Answer 'Toggle' 'OK' '*Select a folder*'
        Press 'Stop Protecting'; Answer 'Remove' 'OK' '*Select a folder*'

        Write-Box $extra
        Press 'Protect Folder'; Answer 'Auto-Restore' 'Yes' '*Added by hand*'
        Wait-For { (Find-Text "✓ $($protected.Count + 1) folders protected") -and (@(Get-Shown | Where-Object Name -like 'Backed up *').Count -gt 0) } 'The new folder backup did not finish in the window' 60 | Out-Null
        Need ((Get-Protected) -like "*$extra|True*") 'The new folder is not in the list'

        Select-Row 'Saves' $normal
        Press 'Toggle Auto-Restore'
        Wait-For { Find-Text 'OFF' 'Saves' } 'Auto-restore did not switch off' | Out-Null
        Need ((Get-Protected) -like "*$normal|False*") 'Auto-restore is still on in the list'
        Press 'Toggle Auto-Restore'
        Wait-For { Find-Text 'ON' 'Saves' } 'Auto-restore did not switch on' | Out-Null

        Good sync | Out-Null
        $files = Get-Files $data
        Clear-Folder $normal
        Press 'Restore Now'
        Wait-For { Find-Text 'Restore Complete' } 'The restore did not finish' 60 | Out-Null
        Press 'OK'
        Need-Same $files (Get-Files $data) 'the files after restoring one folder'

        Select-Row 'Saves' ''    # no folder is selected any more
        Clear-Folder $normal; Clear-Folder $plain
        $empty = @(Get-ChildItem $data -Recurse -File -Force).Count
        Press 'Restore Now'; Answer 'Restore All' 'No' "*ALL $($protected.Count + 1) folders*"
        Need (@(Get-ChildItem $data -Recurse -File -Force).Count -eq $empty) 'It restored although the answer was No'
        Press 'Restore Now'; Answer 'Restore All' 'Yes'
        Wait-For { Find-Text 'Restore Complete' } 'The restore did not finish' 60 | Out-Null
        Press 'OK'
        Need-Same $files (Get-Files $data) 'the files after restoring all folders'

        Scroll-ListDown
        Select-Row 'Added by hand' $extra
        Press 'Stop Protecting'
        Answer 'Confirm Remove' 'Yes' "*'Added by hand'*"
        Answer 'Delete Backup?' 'Yes'
        Answer 'Done' 'OK' '*fully removed*'
        Need ((Get-Protected) -eq $before) "The list is different afterwards: $(Get-Protected)"
        Need-Same $files (Get-Files $data) 'the files after stop protecting'
        'every button did what it says'
    } finally {
        Close-Window
        Lr-Run remove $extra --delete-backup --yes | Out-Null
        if (Test-Path $extra) { Remove-Item $extra -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

Test 'Buttons: Browse' {
    $before = Get-Protected
    $extra = "$data\Added with Browse"
    New-RandomFile "$extra\a.txt" 1KB
    try {
        Open-Window
        Press 'Browse'; Choose-Path 'Select Folder' $extra
        Answer 'Add Folder' 'No' "*'Added with Browse'*"
        Wait-For { (Find-Text "✓ $($protected.Count + 1) folders protected") -and (@(Get-Shown | Where-Object Name -like 'Backed up *').Count -gt 0) } 'The new folder backup did not finish in the window' 60 | Out-Null
        Need ((Get-Protected) -like "*$extra|False*") 'The new folder is not in the list'
        Good remove $extra --delete-backup --yes | Out-Null
        Need ((Get-Protected) -eq $before) 'The list is different afterwards'
        'the folder was added, without auto-restore'
    } finally {
        Close-Window
        Lr-Run remove $extra --delete-backup --yes | Out-Null
        Remove-Item $extra -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Test 'The top bar shows clearly when a click is done' {
    With-SchedulePaused {
    $before = Get-Protected
    $problemDir = "$data\BarProblem"
    $failDir = "$data\BarFail"
    $extraDir = "$data\BarExtra"
    $lockBusy = $null
    $deniedFailDir = $false

    $getBarTone = {
        param($barEl, [string]$savePath = '')
        $area = Get-Area
        if ($savePath) {
            [Win]::SetCursorPos($area.Right + 100, $area.Top + 100) | Out-Null
            Start-Sleep -Milliseconds 150
        }
        $bmp = Get-Picture
        try {
            if ($savePath) {
                New-Item -ItemType Directory (Split-Path $savePath) -Force | Out-Null
                $bmp.Save($savePath)
            }
            # Sample the top strip of the 28px bar (11px above vertical center, above the 11px text)
            $sampleY = [Math]::Max(2, [Math]::Min($bmp.Height - 2, [int]($barEl.Y - $area.Y) - 11))
            $counts = @{ GREEN = 0; AMBER = 0; RED = 0 }
            foreach ($sx in 25, 120, 260) {
                $px = [Math]::Max(2, [Math]::Min($bmp.Width - 2, $sx))
                $c = $bmp.GetPixel($px, $sampleY)
                if ($c.G -ge 140 -and $c.R -le 110 -and $c.B -le 110) { $counts.GREEN++ }
                elseif ($c.R -ge 160 -and $c.G -ge 100 -and $c.B -le 60) { $counts.AMBER++ }
                elseif ($c.R -ge 160 -and $c.G -le 70 -and $c.B -le 70) { $counts.RED++ }
            }
            ($counts.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 1).Key
        } finally {
            $bmp.Dispose()
        }
    }

    try {
        New-Item -ItemType Directory $problemDir, $failDir, $extraDir -Force | Out-Null
        Set-Content "$problemDir\ok.txt" 'readable-file' -NoNewline
        Set-Content "$problemDir\busy.db" 'locked-non-empty-file' -NoNewline
        Set-Content "$failDir\a.txt" 'will-become-unreadable' -NoNewline
        Set-Content "$extraDir\a.txt" 'extra-folder-file' -NoNewline

        Good add $problemDir | Out-Null
        Good add $failDir | Out-Null
        Good add $extraDir | Out-Null

        # Create a real Day-1 AMBER problem on BarProblem (locked non-empty file).
        $lockBusy = [IO.File]::Open("$problemDir\busy.db", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        Register-TempLock $lockBusy
        Good sync $problemDir | Out-Null

        Open-Window
        $amberBar = Wait-For { @(Get-Shown | Where-Object Name -like '*BarProblem*will try again*')[-1] } 'Bar did not show the real AMBER problem on BarProblem' 20
        Need ((& $getBarTone $amberBar) -eq 'AMBER') "Expected AMBER bar before click, got $(& $getBarTone $amberBar)"

        # 1. Protect Folder on Saves (already in the list) while BarProblem is AMBER:
        #    green confirmation comes (capture picture for the owner), then AMBER returns after ~5s.
        Select-Row 'Saves' $normal
        Press 'Protect Folder'
        $greenBar = Wait-For { @(Get-Shown | Where-Object Name -like '✔ Saves is backed up (* file*)')[-1] } 'Bar did not show green confirmation after Protect Folder' 20
        $greenTone = & $getBarTone $greenBar "$Results\pictures\bar-done-green.png"
        Need ($greenTone -eq 'GREEN') "Expected GREEN bar for Saves backup, got $greenTone"

        $amberBack = Wait-For { @(Get-Shown | Where-Object Name -like '*BarProblem*will try again*')[-1] } 'Bar did not return to AMBER after 5 seconds' 15
        Need ((& $getBarTone $amberBack) -eq 'AMBER') "Expected AMBER bar after 5s expiry, got $(& $getBarTone $amberBack)"

        # 2. A backup that really fails: RED, never green, with reason in the bottom orange line.
        icacls $failDir /deny "${env:USERNAME}:(R)" | Out-Null
        $deniedFailDir = $true
        Scroll-ListDown
        Select-Row 'BarFail' $failDir
        Press 'Protect Folder'
        $redBar = Wait-For { @(Get-Shown | Where-Object Name -like 'BarFail was not backed up')[-1] } 'Bar did not show red failure message for BarFail' 20
        $redTone = & $getBarTone $redBar
        Need ($redTone -eq 'RED') "Expected RED bar for failed backup, got $redTone"
        Wait-For { @(Get-Shown | Where-Object Name -like '*source unreadable*')[-1] } 'Bottom status line did not show the failure reason' 10 | Out-Null
        icacls $failDir /remove:d $env:USERNAME | Out-Null
        $deniedFailDir = $false

        # 3. Toggle Auto-Restore replaces the bar immediately with green on/off message.
        Select-Row 'BarExtra' $extraDir
        Press 'Toggle Auto-Restore'
        $toggleOff = Wait-For { @(Get-Shown | Where-Object Name -like '✔ Auto-Restore is off for BarExtra')[-1] } 'Bar did not show green Auto-Restore off message' 20
        Need ((& $getBarTone $toggleOff) -eq 'GREEN') "Expected GREEN bar for Auto-Restore off, got $(& $getBarTone $toggleOff)"

        Press 'Toggle Auto-Restore'
        $toggleOn = Wait-For { @(Get-Shown | Where-Object Name -like '✔ Auto-Restore is on for BarExtra')[-1] } 'Bar did not show green Auto-Restore on message' 20
        Need ((& $getBarTone $toggleOn) -eq 'GREEN') "Expected GREEN bar for Auto-Restore on, got $(& $getBarTone $toggleOn)"

        # 4. Stop Protecting shows green no-longer-protected message.
        Press 'Stop Protecting'
        Answer 'Confirm Remove' 'Yes' "*'BarExtra'*"
        Answer 'Delete Backup?' 'Yes'
        Answer 'Done' 'OK' '*fully removed*'
        $stoppedBar = Wait-For { @(Get-Shown | Where-Object Name -like '✔ BarExtra is no longer protected')[-1] } 'Bar did not show green Stop Protecting message' 20
        Need ((& $getBarTone $stoppedBar) -eq 'GREEN') "Expected GREEN bar for Stop Protecting, got $(& $getBarTone $stoppedBar)"

        # 5. Solve the problem on BarProblem (and remove BarFail) -> after 5s, fresh health turns GREEN immediately (not after 30s).
        $lockBusy.Dispose(); $lockBusy = $null
        Good remove $failDir --delete-backup --yes | Out-Null
        Wait-For { Find-Text "✓ $($protected.Count + 1) folders protected" } 'Window did not refresh after removing BarFail' 15 | Out-Null
        Scroll-ListDown
        Select-Row 'BarProblem' $problemDir
        Press 'Protect Folder'
        $solvedBar = Wait-For { @(Get-Shown | Where-Object Name -like '✔ BarProblem is backed up (* file*)')[-1] } 'Bar did not show green confirmation for solved BarProblem' 20
        Need ((& $getBarTone $solvedBar) -eq 'GREEN') "Expected GREEN bar for solved BarProblem, got $(& $getBarTone $solvedBar)"
        $freshGreen = Wait-For { @(Get-Shown | Where-Object Name -like '✔ * folders protected*')[-1] } 'Bar did not return to fresh GREEN normal status right after 5s' 15
        Need ((& $getBarTone $freshGreen) -eq 'GREEN') "Expected fresh GREEN normal bar after solving problem, got $(& $getBarTone $freshGreen)"

        'amber -> green done (picture saved) -> amber back, red on failure, green on Toggle and Stop Protecting, fresh green after solving'
    } finally {
        Close-Window
        if ($lockBusy) { try { $lockBusy.Dispose() } catch {}; $lockBusy = $null }
        if ($deniedFailDir) { icacls $failDir /remove:d $env:USERNAME 2>$null | Out-Null }
        foreach ($d in @($problemDir, $failDir, $extraDir)) {
            Lr-Run remove $d --delete-backup --yes | Out-Null
            Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue
        }
        Good sync | Out-Null
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    }
}

Test 'A restore names the program that has the folder open' {
    $before = Get-Protected
    $folder = "$data\Open folder"
    New-RandomFile "$folder\sub\a.txt" 1KB
    $program = $null
    try {
        Good add $folder | Out-Null
        New-RandomFile "$folder\sub\a.txt" 1KB
        $changed = Get-Files $folder
        $program = Start-Process ping -ArgumentList '-n', '600', '127.0.0.1' -WorkingDirectory "$folder\sub" -PassThru -WindowStyle Hidden
        $message = 'This folder is open in PING. Close it and restore again. Nothing was changed.'

        $r = Lr-Run restore $folder --yes
        Need ($r.Code -eq 1 -and $r.Text -like "*$message*") "lr did not name the program: $($r.Short)"
        Need-Same $changed (Get-Files $folder) 'the files after the refused restore'

        Open-Window
        Scroll-ListDown
        Select-Row 'Open folder' $folder
        Press 'Restore Now'
        Wait-For { Find-Text 'Restore Failed' } 'The window did not say that the restore failed' 60 | Out-Null
        Wait-For { @(Get-Shown | Where-Object Name -like "*$message*")[-1] } 'The window did not name the program' | Out-Null
        Need-Same $changed (Get-Files $folder) 'the files after the refused restore in the window'
        Press 'OK'

        # The program is closed: the same restore works.
        Stop-Process -Id $program.Id -Force; $program.WaitForExit()
        Press 'Restore Now'
        Wait-For { Find-Text 'Restore Complete' } 'The restore did not work after the program was closed' 60 | Out-Null
        "lr and the window both said: $message"
    } finally {
        Close-Window
        if ($program -and -not $program.HasExited) { Stop-Process -Id $program.Id -Force; $program.WaitForExit() }
        Good remove $folder --delete-backup --yes | Out-Null
        Remove-Item $folder -Recurse -Force
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
}

Test 'A damaged backup is refused in lr and in the window, without changing anything' {
    $before = Get-Protected
    $folder = "$data\DamagedBackupTest"
    try {
        New-Item -ItemType Directory $folder -Force | Out-Null
        New-RandomFile "$folder\payload.bin" 300KB
        Set-Content "$folder\note.txt" 'v1-backup' -NoNewline
        Good add $folder | Out-Null

        $backupFile = Get-ChildItem -LiteralPath "$cloud\backup" -Recurse -Filter 'DamagedBackupTest_*.tar.zst' -File | Select-Object -First 1
        Need ($null -ne $backupFile) 'Backup archive for DamagedBackupTest not found'
        $goodBytes = [IO.File]::ReadAllBytes($backupFile.FullName)

        # Modify local folder so we can prove byte-for-byte that nothing changed on failure.
        Set-Content "$folder\note.txt" 'local-customer-edit' -NoNewline
        Set-Content "$folder\pc_only.txt" 'keep-untouched' -NoNewline
        $localBefore = Get-Files $folder

        # Flip 40 bytes in the middle of the .tar.zst archive (exact CLI repro).
        $badBytes = [byte[]]$goodBytes.Clone()
        $mid = [int]($badBytes.Length / 2)
        for ($i = $mid; $i -lt ($mid + 40); $i++) { $badBytes[$i] = $badBytes[$i] -bxor 0xFF }
        [IO.File]::WriteAllBytes($backupFile.FullName, $badBytes)

        # 1. No older version yet: lr restore refuses, exit 1, omits "Try an older version."
        $r1 = Lr-Run restore $folder --yes
        Need ($r1.Code -eq 1) "Expected exit 1 on damaged backup, got $($r1.Code): $($r1.Short)"
        Need ($r1.Text -like '*This backup is damaged. Nothing was changed.*') "Unexpected lr message: $($r1.Short)"
        Need ($r1.Text -notlike '*Try an older version.*') "Must not suggest older version when none exists: $($r1.Short)"
        Need-Same $localBefore (Get-Files $folder) 'local files after refused lr restore (no older version)'
        Need (@(Get-ChildItem -LiteralPath $data -Force -Filter '.lrgex_restore_*' -ErrorAction SilentlyContinue).Count -eq 0) 'Temp restore folder stayed behind'

        # 2. Give it a real older version (restore good backup -> sync v2 -> corrupt live backup).
        [IO.File]::WriteAllBytes($backupFile.FullName, $goodBytes)
        Start-Sleep -Milliseconds 1100
        New-RandomFile "$folder\payload.bin" 300KB
        Good sync $folder | Out-Null
        $v2Bytes = [IO.File]::ReadAllBytes($backupFile.FullName)
        $badV2 = [byte[]]$v2Bytes.Clone()
        $mid2 = [int]($badV2.Length / 2)
        for ($i = $mid2; $i -lt ($mid2 + 40); $i++) { $badV2[$i] = $badV2[$i] -bxor 0xFF }
        [IO.File]::WriteAllBytes($backupFile.FullName, $badV2)

        Set-Content "$folder\note.txt" 'local-customer-edit-2' -NoNewline
        $localBefore2 = Get-Files $folder
        $versionsBefore = @((Json versions $folder).versions).Count
        Need ($versionsBefore -ge 1) 'Expected at least 1 older version'

        $expectedMsg = 'This backup is damaged. Nothing was changed. Try an older version.'

        # 2a. lr restore with older version present: exit 1 + exact message + nothing changed.
        $r2 = Lr-Run restore $folder --yes
        Need ($r2.Code -eq 1) "Expected exit 1 with older version, got $($r2.Code): $($r2.Short)"
        Need ($r2.Text -like "*$expectedMsg*") "Unexpected lr message with older version: $($r2.Short)"
        Need-Same $localBefore2 (Get-Files $folder) 'local files after refused lr restore (with older version)'
        Need (@((Json versions $folder).versions).Count -eq $versionsBefore) 'Versions changed after refused lr restore'
        Need (@(Get-ChildItem -LiteralPath $data -Force -Filter '.lrgex_restore_*' -ErrorAction SilentlyContinue).Count -eq 0) 'Temp restore folder stayed behind after lr'

        # 2b. Window Restore Now: shows Restore Failed + exact message + nothing changed.
        Open-Window
        Scroll-ListDown
        Select-Row 'DamagedBackupTest' $folder
        Press 'Restore Now'
        Wait-For { Find-Text 'Restore Failed' } 'Window did not show Restore Failed for damaged backup' 60 | Out-Null
        Wait-For { @(Get-Shown | Where-Object Name -like "*$expectedMsg*")[-1] } 'Window did not show damaged backup message' 15 | Out-Null
        Press 'OK'
        Need-Same $localBefore2 (Get-Files $folder) 'local files after refused window restore'
        Need (@((Json versions $folder).versions).Count -eq $versionsBefore) 'Versions changed after refused window restore'
        Need (@(Get-ChildItem -LiteralPath $data -Force -Filter '.lrgex_restore_*' -ErrorAction SilentlyContinue).Count -eq 0) 'Temp restore folder stayed behind after window'

        "lr and the window both refused the damaged backup cleanly ($expectedMsg)"
    } finally {
        Close-Window
        Lr-Run remove $folder --delete-backup --yes | Out-Null
        Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction SilentlyContinue
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
}

Test 'Buttons: the older versions of a folder' {
    New-RandomFile "$normal\version.txt" 1KB; Good sync $normal | Out-Null
    $wanted = Get-Files $normal
    Start-Sleep 2
    New-RandomFile "$normal\version.txt" 1KB; Good sync $normal | Out-Null
    $newest = @((Json versions $normal).versions | Where-Object { -not $_.is_before_restore })[0].display
    try {
        Open-Window
        Press 'Versions' -row 'Saves'
        Press 'Preview'; Answer 'Preview' 'OK' '*Select a version*'
        $others = @(Get-Process).Id
        Press $newest; Press 'Preview'
        $previewMsg = Wait-For { @(Get-Shown).Name | Where-Object { $_ -match '^(Opened in archiver|Preview opened in Explorer)\.$' } | Select-Object -First 1 } 'The preview did not open'
        if ($previewMsg -eq 'Opened in archiver.') {
            $zfm = Wait-For { @(Get-Process 7zFM -ErrorAction SilentlyContinue | Where-Object Id -notin $others) } '7zFM did not appear after preview' 10
            $zfm | Stop-Process -Force -ErrorAction SilentlyContinue
        }
        Press 'Restore'; Answer 'Confirm Restore' 'Yes'; Answer 'Restored' 'OK' '*successfully*'
        Need-Same $wanted (Get-Files $normal) 'the older version'
        "version $newest came back"
    } finally { Close-Window; Good restore $normal --yes | Out-Null }
}

Test 'Restore keeps new files, shows Before restore with Delete, works for games and SQLite' {
    With-SchedulePaused {
    $before = Get-Protected
    $appDir = "$data\ProgramNotes"
    $plainDir = "$data\PlainAdded"
    $gameDir = "$data\Saved Games\RobotKeepGame"
    $dbDir = "$data\AppSqlDb"
    $status = "$cloud\.lrgex\sync-status.json"
    try {
        # 1. Normal folder: backed up twice (so it has a normal older version too), then recreated with a new file + one edited file.
        New-Item -ItemType Directory $appDir -Force | Out-Null
        Set-Content "$appDir\old.txt" 'from-backup-v0' -NoNewline
        Set-Content "$appDir\shared.txt" 'backup-v0' -NoNewline
        Good add $appDir | Out-Null
        Start-Sleep -Milliseconds 1100
        Set-Content "$appDir\old.txt" 'from-backup' -NoNewline
        Set-Content "$appDir\shared.txt" 'backup-v1' -NoNewline
        Good sync $appDir | Out-Null

        Set-Content "$appDir\new_customer.txt" 'keep-this-new-file' -NoNewline
        Set-Content "$appDir\shared.txt" 'edited-on-new-pc' -NoNewline

        # Also a folder that was only added (synced twice for an older version) and never restored.
        New-Item -ItemType Directory $plainDir -Force | Out-Null
        Set-Content "$plainDir\note.txt" 'v1' -NoNewline
        Good add $plainDir | Out-Null
        Start-Sleep -Milliseconds 1100
        Set-Content "$plainDir\note.txt" 'v2' -NoNewline
        Good sync $plainDir | Out-Null

        # Clear any saved entries on other folders so kept-dot.png is clean.
        foreach ($f in $protected) {
            foreach ($v in @((Json versions $f).versions | Where-Object { $_.is_before_restore })) {
                Good versions delete $f $v.id --yes | Out-Null
            }
        }

        # Pin status bar timestamp for deterministic picture comparison (today at 12:00 PM).
        Remove-Item "$env:LOCALAPPDATA\LRGEX\Restore\problem-state-*.json" -ErrorAction SilentlyContinue
        $now = Get-Content $status -Raw | ConvertFrom-Json
        $now.last_sync = "$(Get-Date -Format 'yyyy-MM-dd') 12:00:00 PM"
        $now | ConvertTo-Json | Set-Content $status -Encoding utf8NoBOM

        Open-Window
        # Verify the never-restored folder has no orange dot and no Saved for you box.
        $plainInfo = (Json list).folders | Where-Object { $_.name -eq 'PlainAdded' }
        Need ($plainInfo.before_restore_count -eq 0 -and -not $plainInfo.from_before_windows) 'Never-restored folder should have no saved entries'
        Scroll-ListDown
        Press 'Versions' -row 'PlainAdded'
        Wait-For { Find-Text 'Close' } 'Versions window did not open for PlainAdded' | Out-Null
        Need (-not (Find-Text 'Saved for you')) 'Never-restored folder must not show Saved for you box'
        Need (-not (Find-Text 'Delete')) 'Never-restored folder must not show Delete button'
        Press 'Close'
        # Remove PlainAdded before capturing kept-dot.png so kept-dot.png stays identical to approved.
        Close-Window
        Good remove $plainDir --delete-backup --yes | Out-Null
        Remove-Item -LiteralPath $plainDir -Recurse -Force -ErrorAction SilentlyContinue

        Open-Window
        Scroll-ListDown
        Select-Row 'ProgramNotes' $appDir
        Press 'Restore Now'
        Wait-For { Find-Text 'Restore Complete' } 'Restore did not complete' 60 | Out-Null
        Need ((@(Get-Shown).Name -join ' ') -like '*1 file that was here before the restore is saved in Versions.*') 'Restore Complete did not mention the saved file in Versions'
        Press 'OK'

        Need ((Get-Content "$appDir\old.txt" -Raw) -eq 'from-backup') 'Backup file did not return'
        Need ((Get-Content "$appDir\shared.txt" -Raw) -eq 'backup-v1') 'Conflicting file did not restore from backup'
        Need ((Get-Content "$appDir\new_customer.txt" -Raw) -eq 'keep-this-new-file') 'PC-only customer file was lost'
        $listEntry = (Json list).folders | Where-Object { $_.name -eq 'ProgramNotes' }
        Need ($listEntry.before_restore_count -eq 1 -and $listEntry.before_restore_files -eq 1) 'lr list did not report 1 kept file'

        # Capture picture of the main window showing the orange dot on Versions (unchanged).
        Scroll-ListDown
        Select-Row 'ProgramNotes' ''  # deselect row for clean main picture
        Look 'kept-dot'

        # Open Versions, verify Saved for you box + Older versions section, capture versions-delete picture.
        Scroll-ListDown
        Press 'Versions' -row 'ProgramNotes'
        $brDisplay = (Json versions $appDir).versions[0].display
        Need ($brDisplay -like '1 file from before the restore,*') "Unexpected saved entry label: $brDisplay"
        Wait-For { Find-Text 'Saved for you' } 'Saved for you box did not appear' | Out-Null
        Wait-For { Find-Text "Don't need it any more? Select it and press Delete." } 'Saved for you hint did not appear' | Out-Null
        Wait-For { Find-Text 'Older versions' } 'Older versions heading did not appear' | Out-Null
        Look 'versions-delete' '^v\d+\.\d+\.\d+$|\d{4}-\d\d-\d\d |\d{1,2} (Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) '

        # Preview saved entry.
        $others = @(Get-Process).Id
        Press $brDisplay
        Press 'Preview'
        $previewMsg = Wait-For { @(Get-Shown).Name | Where-Object { $_ -match '^(Opened in archiver|Preview opened in Explorer)\.$' } | Select-Object -First 1 } 'Preview of Before restore did not open'
        if ($previewMsg -eq 'Opened in archiver.') {
            $zfm = Wait-For { @(Get-Process 7zFM -ErrorAction SilentlyContinue | Where-Object Id -notin $others) } '7zFM did not appear after preview' 10
            $zfm | Stop-Process -Force -ErrorAction SilentlyContinue
        }

        # Restore saved entry: brings back ONLY its file without touching the rest.
        Press 'Restore'
        Answer 'Confirm Restore' 'Yes'
        Answer 'Restored' 'OK' '*successfully*'
        Need ((Get-Content "$appDir\shared.txt" -Raw) -eq 'edited-on-new-pc') 'Restoring Before restore did not return edited file'
        Need ((Get-Content "$appDir\old.txt" -Raw) -eq 'from-backup') 'Restoring Before restore touched unrelated backup file'
        Need ((Get-Content "$appDir\new_customer.txt" -Raw) -eq 'keep-this-new-file') 'Restoring Before restore touched PC-only file'

        # Delete every saved entry via the Versions Delete button and verify the box disappears without a restart.
        Scroll-ListDown
        Press 'Versions' -row 'ProgramNotes'
        while ($true) {
            $brEntries = @((Json versions $appDir).versions | Where-Object { $_.is_before_restore })
            if ($brEntries.Count -eq 0) { break }
            $beforeDelCount = $brEntries.Count
            Press $brEntries[0].display
            Press 'Delete'
            Answer 'Delete Saved Entry' 'Yes' '*Delete this file from before the restore for good?*'
            Wait-For { @((Json versions $appDir).versions | Where-Object { $_.is_before_restore }).Count -lt $beforeDelCount } 'Saved entry was not deleted' 20 | Out-Null
        }
        Wait-For { -not (Find-Text 'Saved for you') } 'Saved for you box stayed visible after deleting last saved entry' | Out-Null
        Need (-not (Find-Text 'Delete')) 'Delete button stayed visible after deleting last saved entry'
        if (Find-Text 'Close') { Press 'Close' }
        $afterDel = (Json list).folders | Where-Object { $_.name -eq 'ProgramNotes' }
        Need ($afterDel.before_restore_count -eq 0) 'Saved entries were not deleted'
        Close-Window

        # 2. Game folder: replaced completely (never mixed), whole PC save kept in Before restore.
        New-Item -ItemType Directory $gameDir -Force | Out-Null
        Set-Content "$gameDir\slot1.sav" 'backup-game-v1' -NoNewline
        Good add $gameDir | Out-Null
        Set-Content "$gameDir\slot1.sav" 'new-pc-game-v2' -NoNewline
        Set-Content "$gameDir\slot2.sav" 'new-pc-extra-slot' -NoNewline

        $gr = Json restore $gameDir --yes
        Need ($gr.total_kept_files -eq 2) "Expected 2 kept game files, got $($gr.total_kept_files)"
        Need ((Get-Content "$gameDir\slot1.sav" -Raw) -eq 'backup-game-v1') 'Game backup did not restore'
        Need (-not (Test-Path "$gameDir\slot2.sav")) 'Game folder mixed old and new saves'
        $gameBrId = $gr.results[0].before_restore_id
        Good versions restore $gameDir $gameBrId --yes | Out-Null
        Need ((Get-Content "$gameDir\slot1.sav" -Raw) -eq 'new-pc-game-v2') 'Game Before restore did not return slot1'
        Need ((Get-Content "$gameDir\slot2.sav" -Raw) -eq 'new-pc-extra-slot') 'Game Before restore did not return slot2'

        # 3. Real SQLite database in WAL mode: companions kept with DB, no corrupt WAL left behind.
        New-Item -ItemType Directory $dbDir -Force | Out-Null
        $pyInit = "import sqlite3; c=sqlite3.connect(r'$dbDir\app.db'); c.execute('PRAGMA journal_mode=WAL'); c.execute('CREATE TABLE t(v TEXT)'); c.execute(""INSERT INTO t VALUES ('from-backup')""); c.commit(); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); c.close()"
        python -c $pyInit
        Need ($LASTEXITCODE -eq 0) 'Could not create SQLite DB'
        Good add $dbDir | Out-Null

        # Write an uncheckpointed WAL transaction and preserve the live -wal/-shm on disk.
        $walTmp = "$work\wal_snap"
        New-Item -ItemType Directory $walTmp -Force | Out-Null
        $pyWal = "import sqlite3, shutil, os; c=sqlite3.connect(r'$dbDir\app.db'); c.execute('PRAGMA journal_mode=WAL'); c.execute('PRAGMA wal_autocheckpoint=0'); c.execute(""INSERT INTO t VALUES ('only-on-new-pc')""); c.commit(); [shutil.copy2(r'$dbDir\\'+n, r'$walTmp\\'+n) for n in ('app.db','app.db-wal','app.db-shm') if os.path.exists(r'$dbDir\\'+n)]; c.close()"
        python -c $pyWal
        Need ($LASTEXITCODE -eq 0) 'Could not create SQLite WAL state'
        Copy-Item "$walTmp\*" $dbDir -Force
        Need (Test-Path "$dbDir\app.db-wal") 'SQLite WAL file was not staged'

        $dr = Json restore $dbDir --yes
        Need (-not (Test-Path "$dbDir\app.db-wal")) 'Stale SQLite WAL leaked after restore'
        Need (-not (Test-Path "$dbDir\app.db-shm")) 'Stale SQLite SHM leaked after restore'
        $pyCheck = "import sqlite3; c=sqlite3.connect(r'$dbDir\app.db'); assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok'; rows=[r[0] for r in c.execute('SELECT v FROM t')]; assert rows==['from-backup'], rows; c.close()"
        python -c $pyCheck
        Need ($LASTEXITCODE -eq 0) 'Restored SQLite DB failed integrity or row check'

        # Restoring Before restore brings back the WAL transaction cleanly!
        $dbBrId = $dr.results[0].before_restore_id
        Good versions restore $dbDir $dbBrId --yes | Out-Null
        $pyCheck2 = "import sqlite3; c=sqlite3.connect(r'$dbDir\app.db'); assert c.execute('PRAGMA integrity_check').fetchone()[0]=='ok'; rows=[r[0] for r in c.execute('SELECT v FROM t')]; assert 'only-on-new-pc' in rows, rows; c.close()"
        python -c $pyCheck2
        Need ($LASTEXITCODE -eq 0) 'Before restore SQLite DB did not keep WAL rows'

        Need-Looks 2
    } finally {
        Close-Window
        $script:looks.Clear()
        foreach ($d in @($appDir, $plainDir, $gameDir, $dbDir)) {
            Lr-Run remove $d --delete-backup --yes | Out-Null
            Remove-Item $d -Recurse -Force -ErrorAction SilentlyContinue
        }
        Remove-Item "$work\wal_snap" -Recurse -Force -ErrorAction SilentlyContinue
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    'kept new files, orange dot, Saved for you box + Delete, game replace, and SQLite WAL all worked'
    }
}

Test 'Versions hover hint fits inside the first visible row and a scrolled row' {
    With-SchedulePaused {
    $before = Get-Protected
    $firstFolder = @((Json list).folders)[0]
    $firstPath = $firstFolder.path
    $firstName = $firstFolder.name
    $bottomDir = "$data\HintScrolledRow"
    $status = "$cloud\.lrgex\sync-status.json"
    $firstEditFile = Get-ChildItem -LiteralPath $firstPath -File -Recurse | Select-Object -First 1
    $origBytes = [IO.File]::ReadAllBytes($firstEditFile.FullName)
    try {
        # Give the FIRST visible row a 1-file saved entry so its Versions button gets the hover hint.
        [IO.File]::WriteAllText($firstEditFile.FullName, 'temporary-edit-for-first-row-hint')
        Good restore $firstPath --yes | Out-Null

        # Give a scrolled bottom row a 1-file saved entry too.
        New-Item -ItemType Directory $bottomDir -Force | Out-Null
        Set-Content "$bottomDir\file.txt" 'v1' -NoNewline
        Good add $bottomDir | Out-Null
        Set-Content "$bottomDir\file.txt" 'v2' -NoNewline
        Good restore $bottomDir --yes | Out-Null

        # Pin status bar timestamp for deterministic picture comparison (today at 12:00 PM).
        Remove-Item "$env:LOCALAPPDATA\LRGEX\Restore\problem-state-*.json" -ErrorAction SilentlyContinue
        $now = Get-Content $status -Raw | ConvertFrom-Json
        $now.last_sync = "$(Get-Date -Format 'yyyy-MM-dd') 12:00:00 PM"
        $now | ConvertTo-Json | Set-Content $status -Encoding utf8NoBOM

        Open-Window
        $area = Get-Area
        $header = Wait-For { Find-Text 'Folder' } 'Column header Folder missing'
        $protectBtn = Wait-For { Find-Text 'Protect Folder' } 'Protect Folder button missing'
        $firstFiles = (@((Json list).folders | Where-Object path -eq $firstPath)[0]).before_restore_files
        $firstHintText = if ($firstFiles -eq 1) { '1 file that was here before the restore' } else { "$firstFiles files that were here before the restore" }
        $scrolledHintText = '1 file that was here before the restore'

        # 1. Hover over Versions in the FIRST visible row (no scrolling) and check full visibility + picture.
        $btn1 = Hover 'Versions' -row $firstName
        $hint1 = Wait-For { Find-Text $firstHintText } 'Hover hint did not appear on the first visible row'
        Need ($hint1.Place.Top -ge $header.Place.Bottom) "First-row hint cut off at top: hint.Top=$($hint1.Place.Top) header.Bottom=$($header.Place.Bottom)"
        Need ($hint1.Place.Bottom -le $protectBtn.Place.Top) "First-row hint cut off at bottom: hint.Bottom=$($hint1.Place.Bottom) protect.Top=$($protectBtn.Place.Top)"
        Need ($hint1.Place.Left -ge $area.X) "First-row hint cut off at left: hint.Left=$($hint1.Place.Left) area.X=$($area.X)"
        Need ($hint1.Place.Right -le $btn1.Place.Left) "First-row hint overlaps Versions button: hint.Right=$($hint1.Place.Right) btn.Left=$($btn1.Place.Left)"
        Need ($hint1.Place.Width -ge 150) "First-row hint too narrow: $($hint1.Place.Width)"
        Look 'versions-hint' -KeepCursor

        # 2. Scroll down and hover over Versions in the scrolled row.
        Scroll-ListDown
        $btn2 = Hover 'Versions' -row 'HintScrolledRow'
        $hint2 = Wait-For { Find-Text $scrolledHintText } 'Hover hint did not appear on the scrolled row'
        Need ($hint2.Place.Top -ge $header.Place.Bottom) "Scrolled-row hint cut off at top: hint.Top=$($hint2.Place.Top) header.Bottom=$($header.Place.Bottom)"
        Need ($hint2.Place.Bottom -le $protectBtn.Place.Top) "Scrolled-row hint cut off at bottom: hint.Bottom=$($hint2.Place.Bottom) protect.Top=$($protectBtn.Place.Top)"
        Need ($hint2.Place.Left -ge $area.X) "Scrolled-row hint cut off at left: hint.Left=$($hint2.Place.Left) area.X=$($area.X)"
        Need ($hint2.Place.Right -le $btn2.Place.Left) "Scrolled-row hint overlaps Versions button: hint.Right=$($hint2.Place.Right) btn.Left=$($btn2.Place.Left)"
        Need ($hint2.Place.Width -ge 150) "Scrolled-row hint too narrow: $($hint2.Place.Width)"

        Close-Window
        Need-Looks 1
    } finally {
        Close-Window
        $script:looks.Clear()
        [IO.File]::WriteAllBytes($firstEditFile.FullName, $origBytes)
        foreach ($v in @((Json versions $firstPath).versions | Where-Object { $_.is_before_restore })) {
            Good versions delete $firstPath $v.id --yes | Out-Null
        }
        Lr-Run remove $bottomDir --delete-backup --yes | Out-Null
        Remove-Item -LiteralPath $bottomDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    'hover hint fit cleanly inside both the first visible row and a scrolled row'
    }
}

Test 'Tools: every line of the menu' {
    $before = Get-Protected
    $export = "$work\from the window.json"
    $games = "$env:LOCALAPPDATA\RobotGame\Saved\SaveGames"
    try {
        Open-Window
        Press-Tool 'Junction Health Check'; Answer 'Backup Health Check' 'OK' "*$($protected.Count) of $($protected.Count) folders backed up*"
        Press-Tool 'View Sync Log'; Answer 'Sync Log (last 50 lines)' 'OK' '*20*'
        Press-Tool 'Repair Missing Folders...'; Answer 'Repair Paths' 'OK' '*nothing to repair*'

        Press-Tool 'Export Configuration'; Choose-Path 'Save As' $export; Answer 'Export Complete' 'OK'
        Need (Test-Path $export) 'There is no exported file'
        Good config set max-versions 9 | Out-Null
        Press-Tool 'Import Configuration'; Choose-Path 'Open' $export; Answer 'Import Complete' 'OK'
        Need ((Json config show).max_versions -eq 2) 'The import did not bring the old setting back'
        Need ((Get-Protected) -eq $before) 'The list is different after the import'

        Press-Tool 'Right-Click Sync: ON   (click to disable)'; Answer 'Right-Click Sync' 'OK' '*removed*'
        Need (-not (Test-Path $menuKey)) 'The right-click entry is still there'
        Press-Tool 'Right-Click Sync: OFF   (click to enable)'; Answer 'Right-Click Sync' 'OK' '*ENABLED*'
        Need-OneOfEverything | Out-Null

        foreach ($case in @(
            @('Set Sync Interval...', 'abc', 'Invalid', '*whole number*'),
            @('Set Sync Interval...', '720', 'Sync Interval', '*720 minute*'),
            @('Set Sync Interval...', '1440', 'Sync Interval', '*1440 minute*'),
            @('Set Max Versions...', '0', 'Invalid', '*1 or more*'),
            @('Set Max Versions...', '3', 'Max Versions', '*last 3 version*'),
            @('Set Max Versions...', '2', 'Max Versions', '*last 2 version*'),
            @('Manage Exclusions...', 'node_modules, *.tmp', 'Exclusions Updated', '*node_modules, `*.tmp*'),
            @('Manage Exclusions...', '', 'Exclusions Updated', '*(none)*'),
            @('Unlink from Windows...', 'no', 'Unlink', '*Cancelled*')
        )) {
            Press-Tool $case[0]; Write-Box $case[1]; Press 'OK'; Answer $case[2] 'OK' $case[3]
        }
        $config = Json config show
        Need ($config.sync_interval_minutes -eq 1440 -and $config.max_versions -eq 2 -and @($config.excluded_names).Count -eq 0) "The settings are: $($config | ConvertTo-Json -Compress)"

        Press-Tool 'Find Game Saves...'
        Wait-For { Find-Text 'Add Selected' } 'The list of games did not come' 60 | Out-Null
        if (Find-Text 'Select All') { Press 'Select All' }
        Press 'Deselect All'
        Press 'RobotGame'
        Press 'Add Selected'
        Wait-For { Find-Text 'Added 1 folder(s)' } 'The game was not added' 60 | Out-Null
        Need ((Get-Protected) -like "*RobotGame*") 'The game is not in the list'
        Good remove $games --delete-backup --yes | Out-Null
        Need ((Get-Protected) -eq $before) 'The list is different afterwards'
        'every line did what it says'
    } finally { Close-Window }
}

Test 'Find Game Saves puts other-drive saves at the bottom, unticked, with no text cut off' {
    $used = @((Get-PSDrive -PSProvider FileSystem).Name)
    $letter = @('G','H','I','J','K','L','M','N','O','P','Q','R','S','T','U','V','W','X','Y','Z') |
        Where-Object { $_ -notin $used } | Select-Object -First 1
    Need ($null -ne $letter) 'No free drive letter for the other-drive scan VHD'
    $disk = "$work\scan-other-drive.vhd"
    $script = "$work\scan-other-drive.txt"
    $epicDir = "$env:ProgramData\Epic\EpicGamesLauncher\Data\Manifests"
    $epicItem = "$epicDir\lrgex-robot-other-drive.item"
    $longGameName = 'A Very Long Robot Game Title For Testing No Text Cutoff'
    $before = Get-Protected

    $create = "create vdisk file=`"$disk`" maximum=80`nselect vdisk file=`"$disk`"`nattach vdisk`ncreate partition primary`nformat fs=ntfs quick`nassign letter=$letter"
    Set-Content $script $create
    diskpart /s $script | Out-Null
    Need ($LASTEXITCODE -eq 0) 'The other-drive scan VHD could not be created'
    Register-TempVhd $disk

    try {
        $vhdParent = "${letter}:\CloudBox"
        $vhdHome = "$vhdParent\LRGEX-Restore"
        $otherGameRoot = "$vhdParent\$longGameName"
        $otherGameSave = "$otherGameRoot\Saves"
        New-Item -ItemType Directory $vhdHome, $otherGameSave, $epicDir -Force | Out-Null
        New-RandomFile "$otherGameSave\slot1.sav" 1KB
        Set-Content $epicItem (@{ InstallLocation = $otherGameRoot } | ConvertTo-Json -Compress) -Encoding utf8NoBOM

        Good init $vhdHome --direct --yes | Out-Null

        # 1. CLI scan: normal C: save first (skip_reason = null), other-drive save at bottom (Not on your Windows drive)
        $found = @((Json scan).found)
        Need ($found.Count -ge 2) "Expected at least 2 found saves, got $($found.Count)"
        $normalHit = @($found | Where-Object name -eq 'RobotGame')
        Need ($normalHit.Count -eq 1 -and $normalHit[0].sure -eq $true -and $null -eq $normalHit[0].skip_reason) "RobotGame should be sure and normal: $($normalHit | ConvertTo-Json -Compress)"
        $last = $found[-1]
        Need ($last.name -eq $longGameName -and $last.sure -eq $true -and $last.skip_reason -eq 'Not on your Windows drive') "Other-drive save was not at the bottom with its note: $($last | ConvertTo-Json -Compress)"

        $scanText = (Good scan).Out
        $otherLine = @($scanText -split "`r?`n" | Where-Object { $_ -like "*$longGameName*" })[0]
        Need ($otherLine -like '*Not on your Windows drive') "lr scan line did not end with the note: $otherLine"

        # 2. GUI window: RobotGame is above the other-drive save, note is visible and not cut off,
        #    and clicking Add Selected adds RobotGame but NOT the other-drive save.
        $script:app = Start-Process "$vhdHome\$exeName" -PassThru
        Use-OpenWindow
        Press-Tool 'Find Game Saves...'
        Wait-For { Find-Text 'Add Selected' } 'The list of games did not come' 60 | Out-Null

        $area = Get-Area
        $selectAll = Wait-For { Find-Text 'Select All' } 'Select All was not shown (all items were unexpectedly ticked)'
        $normalText = Wait-For { Find-Text 'RobotGame' } 'RobotGame is not visible in Find Game Saves'
        $noteText = Wait-For { Find-Text 'Not on your Windows drive' } 'Not on your Windows drive note is not visible'
        $longText = Wait-For { Find-Text $longGameName } 'Long game name is not visible'
        Need ($normalText.Y -lt $noteText.Y) "Normal save (Y=$($normalText.Y)) was not above other-drive save (Y=$($noteText.Y))"
        Need ($noteText.Place.Left -ge $area.X -and $noteText.Place.Right -le ($area.X + $area.Width)) "Note was cut off horizontally: $($noteText.Place)"
        Need ($longText.Place.Left -ge $area.X -and $longText.Place.Right -le ($area.X + $area.Width)) "Long game name was cut off horizontally: $($longText.Place)"

        # Save a visual screenshot of the other-drive + long-name state in robot-results for inspection
        # and verify the drawn tick boxes directly in its pixels (fails if empty boxes disappear).
        $picDir = "$Results\pictures"
        New-Item -ItemType Directory $picDir -Force | Out-Null
        $bmp = [Drawing.Bitmap]::new($area.Width, $area.Height)
        $g = [Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($area.Location, [Drawing.Point]::Empty, $area.Size)
        $bmp.Save("$picDir\games-other-drive.png")
        $g.Dispose()

        $checkTickBox = {
            param([Drawing.Bitmap]$img, [int]$x0, [int]$y0, [int]$x1, [int]$y1, [bool]$wantChecked, [string]$label)
            $minX = 99999; $maxX = -1; $minY = 99999; $maxY = -1; $orangeCount = 0
            for ($py = $y0; $py -le $y1; $py++) {
                for ($px = $x0; $px -le $x1; $px++) {
                    $c = $img.GetPixel($px, $py)
                    if ($c.R -ge 160 -and $c.G -ge 90 -and $c.B -le 90) {
                        $orangeCount++
                        if ($px -lt $minX) { $minX = $px }; if ($px -gt $maxX) { $maxX = $px }
                        if ($py -lt $minY) { $minY = $py }; if ($py -gt $maxY) { $maxY = $py }
                    }
                }
            }
            $bw = $maxX - $minX + 1; $bh = $maxY - $minY + 1
            Need ($orangeCount -ge 40 -and $bw -ge 14 -and $bw -le 24 -and $bh -ge 14 -and $bh -le 24) "$label tick box not drawn (orange=$orangeCount, box=${bw}x${bh} in $x0..$x1,$y0..$y1)"

            # All four sides of the box border must have orange pixels
            $midX = [int](($minX + $maxX) / 2); $midY = [int](($minY + $maxY) / 2)
            $hasOrange = { param($ax, $ay, $bx, $by)
                for ($py = $ay; $py -le $by; $py++) {
                    for ($px = $ax; $px -le $bx; $px++) {
                        $c = $img.GetPixel($px, $py)
                        if ($c.R -ge 160 -and $c.G -ge 90 -and $c.B -le 90) { return $true }
                    }
                }
                return $false
            }
            Need (& $hasOrange ($midX - 2) $minY ($midX + 2) ($minY + 1)) "$label missing top border"
            Need (& $hasOrange ($midX - 2) ($maxY - 1) ($midX + 2) $maxY) "$label missing bottom border"
            Need (& $hasOrange $minX ($midY - 2) ($minX + 1) ($midY + 2)) "$label missing left border"
            Need (& $hasOrange ($maxX - 1) ($midY - 2) $maxX ($midY + 2)) "$label missing right border"

            # Inspect the interior (inset 4px from outer border)
            $innerTotal = 0; $innerOrange = 0; $innerDark = 0
            for ($py = $minY + 4; $py -le $maxY - 4; $py++) {
                for ($px = $minX + 4; $px -le $maxX - 4; $px++) {
                    $c = $img.GetPixel($px, $py)
                    $innerTotal++
                    if ($c.R -ge 160 -and $c.G -ge 90 -and $c.B -le 90) { $innerOrange++ }
                    elseif ($c.R -lt 70 -and $c.G -lt 70 -and $c.B -lt 70) { $innerDark++ }
                }
            }
            if ($wantChecked) {
                Need ($innerOrange -ge ($innerTotal * 0.45) -and $innerDark -ge 10) "$label should be filled orange with dark tick (inner=$innerTotal, orange=$innerOrange, dark=$innerDark)"
            } else {
                Need ($innerOrange -eq 0 -and $innerDark -ge ($innerTotal * 0.8)) "$label should be empty inside (inner=$innerTotal, orange=$innerOrange, dark=$innerDark)"
            }
        }

        try {
            $dlgLeft = [int](($area.Width - 520) / 2)
            $dlgRight = $dlgLeft + 520
            $saY = $selectAll.Y - $area.Y
            $row1Y = ($normalText.Y - $area.Y) + 14
            $row4Y = $noteText.Y - $area.Y
            & $checkTickBox $bmp ($dlgLeft + 22) ($saY - 14) ($dlgLeft + 54) ($saY + 14) $false 'Select All'
            & $checkTickBox $bmp ($dlgRight - 52) ($row1Y - 16) ($dlgRight - 22) ($row1Y + 16) $true 'Ticked row (RobotGame)'
            & $checkTickBox $bmp ($dlgRight - 52) ($row4Y - 16) ($dlgRight - 22) ($row4Y + 16) $false 'Unticked row (other-drive)'
        } finally {
            $bmp.Dispose()
        }

        $expectedAddCount = @($found | Where-Object { $_.sure -and $null -eq $_.skip_reason }).Count
        Need ($expectedAddCount -ge 1) 'No normal saves found to add'

        Press 'Add Selected'
        Wait-For { Find-Text "Added $expectedAddCount folder(s)" } "Add Selected did not finish with Added $expectedAddCount folder(s)" 60 | Out-Null
        $addedNow = Get-Protected
        Need ($addedNow -like '*RobotGame*') 'Normal save RobotGame was not added by Add Selected'
        Need (-not ($addedNow -like "*$longGameName*")) 'Other-drive save was unexpectedly added by Add Selected'
        Close-Window

        'normal save ticked at top, other-drive save at bottom unticked with full note and long name visible'
    } finally {
        Close-Window
        Remove-Item -LiteralPath $epicItem -Force -ErrorAction SilentlyContinue
        Good init $cloud --direct --yes | Out-Null
        Set-Content $script "select vdisk file=`"$disk`"`ndetach vdisk"
        diskpart /s $script | Out-Null
        Remove-Item -LiteralPath $disk, $script -Force -ErrorAction SilentlyContinue
    }
    Need ((Get-Protected) -eq $before) 'The list is different afterwards'
}

Test 'Unlink from Windows, and the first setup by hand' {
    $before = Get-Protected; $backups = Get-Backups
    try {
        Open-Window
        Press-Tool 'Unlink from Windows...'; Write-Box 'yes'; Press 'OK'; Answer 'Unlinked' 'OK'
        Need ($script:app.WaitForExit(10000)) 'The app still runs after the unlink'
        Wait-For { -not (Test-Path $menuKey) -and -not (Get-ScheduledTask $taskName -ErrorAction SilentlyContinue) } 'The schedule or the right-click entry is still there' 30 | Out-Null

        $script:app = Start-Process "$userApp\$exeName" -PassThru
        Answer 'First Run Setup' 'OK'
        Choose-Path 'Select destination folder' $cloud
        Answer 'Setup Complete' 'OK' "*found and connected*$cloud*"
        $script:app = Wait-For { Get-Process ([IO.Path]::GetFileNameWithoutExtension($exeName)) | Where-Object Path -eq "$cloud\$exeName" } 'The app did not start from the backup folder'
        Use-OpenWindow
        Wait-For { Find-Text "✓ $($protected.Count) folders protected" } 'The folders are not in the window' | Out-Null
        Need ((Get-Protected) -eq $before) 'The list is different afterwards'
        Need-Same $backups (Get-Backups) 'the backups'
        Need-OneOfEverything
    } finally {
        Close-Window
        if (-not (Get-ItemProperty $homeKey -ErrorAction SilentlyContinue).HomePath) { Good init $cloud --direct --yes | Out-Null }
    }
}

Test 'First setup on an empty folder asks, creates LRGEX-Restore, and reconnects the real backup folder' {
    $before = Get-Protected; $backups = Get-Backups
    $empty = "$work\EmptyDestination"
    $created = "$empty\LRGEX-Restore"
    Remove-Item $empty -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory $empty -Force | Out-Null
    try {
        Open-Window
        Press-Tool 'Unlink from Windows...'; Write-Box 'yes'; Press 'OK'; Answer 'Unlinked' 'OK'
        Need ($script:app.WaitForExit(10000)) 'The app still runs after the unlink'
        Wait-For { -not (Test-Path $menuKey) -and -not (Get-ScheduledTask $taskName -ErrorAction SilentlyContinue) } 'The schedule or the right-click entry is still there' 30 | Out-Null

        $script:app = Start-Process "$userApp\$exeName" -PassThru
        Answer 'First Run Setup' 'OK'
        Choose-Path 'Select destination folder' $empty
        Answer 'How to use this folder?' 'Yes' "*$empty*"
        Answer 'Setup Complete' 'OK' "*$created*"
        $script:app = Wait-For { Get-Process ([IO.Path]::GetFileNameWithoutExtension($exeName)) | Where-Object Path -eq "$created\$exeName" } 'The app did not start from the new LRGEX-Restore subfolder'
        Use-OpenWindow
        Wait-For { Find-Text 'No folders protected yet' } 'The empty home did not open cleanly' | Out-Null
        Need (Test-Path "$created\.lrgex\home") 'The new LRGEX-Restore subfolder was not created'

        Press-Tool 'Unlink from Windows...'; Write-Box 'yes'; Press 'OK'; Answer 'Unlinked' 'OK'
        Need ($script:app.WaitForExit(10000)) 'The temporary app still runs after the unlink'
        Wait-For { -not (Test-Path $menuKey) -and -not (Get-ScheduledTask $taskName -ErrorAction SilentlyContinue) } 'The temporary schedule or right-click entry is still there' 30 | Out-Null

        $script:app = Start-Process "$userApp\$exeName" -PassThru
        Answer 'First Run Setup' 'OK'
        Choose-Path 'Select destination folder' $cloud
        Answer 'Setup Complete' 'OK' "*found and connected*$cloud*"
        $script:app = Wait-For { Get-Process ([IO.Path]::GetFileNameWithoutExtension($exeName)) | Where-Object Path -eq "$cloud\$exeName" } 'The app did not start from the real backup folder'
        Use-OpenWindow
        Wait-For { Find-Text "✓ $($protected.Count) folders protected" } 'The folders are not back in the window' | Out-Null
        Need ((Get-Protected) -eq $before) 'The list is different afterwards'
        Need-Same $backups (Get-Backups) 'the backups'
        Need-OneOfEverything
    } finally {
        Close-Window
        Remove-Item $empty -Recurse -Force -ErrorAction SilentlyContinue
        if ((Get-ItemProperty $homeKey -ErrorAction SilentlyContinue).HomePath -ne $cloud) {
            Good init $cloud --direct --yes | Out-Null
        }
    }
}

Test 'First setup finds the backup folder below a picked parent folder' {
    $before = Get-Protected; $backups = Get-Backups
    try {
        Open-Window
        Press-Tool 'Unlink from Windows...'; Write-Box 'yes'; Press 'OK'; Answer 'Unlinked' 'OK'
        Need ($script:app.WaitForExit(10000)) 'The app still runs after the unlink'
        Wait-For { -not (Test-Path $menuKey) -and -not (Get-ScheduledTask $taskName -ErrorAction SilentlyContinue) } 'The schedule or the right-click entry is still there' 30 | Out-Null

        $script:app = Start-Process "$userApp\$exeName" -PassThru
        Answer 'First Run Setup' 'OK'
        Choose-Path 'Select destination folder' $work
        Answer 'Found your backup folder' 'Yes' "*$cloud*"
        Answer 'Setup Complete' 'OK' "*found and connected*$cloud*"
        $script:app = Wait-For { Get-Process ([IO.Path]::GetFileNameWithoutExtension($exeName)) | Where-Object Path -eq "$cloud\$exeName" } 'The app did not start from the found backup folder'
        Use-OpenWindow
        Wait-For { Find-Text "✓ $($protected.Count) folders protected" } 'The folders are not in the window' | Out-Null
        Need ((Get-Protected) -eq $before) 'The list is different afterwards'
        Need-Same $backups (Get-Backups) 'the backups'
        Need-OneOfEverything
    } finally {
        Close-Window
        if ((Get-ItemProperty $homeKey -ErrorAction SilentlyContinue).HomePath -ne $cloud) {
            Good init $cloud --direct --yes | Out-Null
        }
    }
}

Test 'Locked file across two days turns red and Windows receives one notification' {
    $lockDir = "$data\LockedBackupTest"
    $busyFile = "$lockDir\busy.db"
    $zeroFile = "$lockDir\empty.lock"
    $stateDir = "$env:LOCALAPPDATA\LRGEX\Restore"
    $aumidKey = 'HKCU:\Software\Classes\AppUserModelId\LRGEX.Restore'
    $protoKey = 'HKCU:\Software\Classes\lrgex-restore'
    $lockBusy = $null
    $lockZero = $null
    $wpnCopy = "$work\wpn-check"
    try {
        New-Item -ItemType Directory $lockDir -Force | Out-Null
        New-RandomFile "$lockDir\ok.txt" 1KB
        New-RandomFile $busyFile 2KB
        [IO.File]::WriteAllBytes($zeroFile, [byte[]]@())
        Good add $lockDir --no-sync | Out-Null

        # Exclusively lock both a real 2 KB file and a 0-byte lockfile.
        $lockBusy = [IO.File]::Open($busyFile, 'Open', 'ReadWrite', 'None')
        $lockZero = [IO.File]::Open($zeroFile, 'Open', 'ReadWrite', 'None')

        # Day 1 real -sync run: AMBER (will try again), NOT green, NOT red, NO notification.
        Remove-Item "$stateDir\last-sync-*" -ErrorAction SilentlyContinue
        Start-Process "$cloud\$exeName" -ArgumentList '-sync' -Wait
        $st1 = Json status
        Need ($st1.health_status -eq 'AMBER') "Day 1 locked file must be AMBER, got $($st1.health_status): $($st1.health_label)"
        $prob1 = @($st1.problem_folders | Where-Object { $_.name -eq 'LockedBackupTest' })
        Need ($prob1.Count -eq 1) "Expected 1 problem folder on Day 1, got $($prob1.Count)"
        Need ($prob1[0].skipped_names -contains 'busy.db') "Expected busy.db in skipped_names: $($prob1[0].skipped_names -join ', ')"
        Need ($prob1[0].skipped_names -notcontains 'empty.lock') "0-byte empty.lock must never be counted as a problem"

        # Age the real per-PC state file back by 3 days to simulate Day 2 after the 2-day limit.
        $stateFiles = @(Get-ChildItem "$stateDir\problem-state-*.json" -ErrorAction SilentlyContinue)
        Need ($stateFiles.Count -ge 1) "No per-PC problem-state file found in $stateDir"
        $stateFile = $stateFiles | Sort-Object LastWriteTime -Descending | Select-Object -First 1
        $stateObj = Get-Content $stateFile.FullName -Raw | ConvertFrom-Json
        $threeDaysAgoDay = (Get-Date).AddDays(-3).ToString('yyyy-MM-dd')
        foreach ($prop in $stateObj.folders.PSObject.Properties) {
            if ($prop.Value.name -eq 'LockedBackupTest') {
                foreach ($itemProp in $prop.Value.skipped_items.PSObject.Properties) {
                    $itemProp.Value.clock.first_seen_ts = [long]$itemProp.Value.clock.first_seen_ts - (3 * 86400)
                    $itemProp.Value.clock.days = @($threeDaysAgoDay)
                }
            }
        }
        $stateObj | ConvertTo-Json -Depth 10 | Set-Content $stateFile.FullName -Encoding utf8NoBOM

        # Day 2 (after limit) real -sync run while window is closed -> RED + ONE Windows notification!
        Remove-Item "$stateDir\last-sync-*" -ErrorAction SilentlyContinue
        Start-Process "$cloud\$exeName" -ArgumentList '-sync' -Wait
        $st2 = Json status
        Need ($st2.health_status -eq 'RED') "Day 2 locked file must be RED, got $($st2.health_status): $($st2.health_label)"
        Need ($st2.health_label -like '*LockedBackupTest*' -and $st2.health_label -like '*busy.db*') "RED label must name folder and file: $($st2.health_label)"

        # Verify HKCU notification registration (name, icon, and protocol click handler).
        Need (Test-Path $aumidKey) "AUMID registry key missing: $aumidKey"
        $aumidProps = Get-ItemProperty $aumidKey
        Need ($aumidProps.DisplayName -eq 'LRGEX Restore') "AUMID DisplayName was '$($aumidProps.DisplayName)'"
        Need ($aumidProps.IconUri -and (Test-Path $aumidProps.IconUri)) "AUMID IconUri missing on disk: $($aumidProps.IconUri)"
        Need (Test-Path "$protoKey\shell\open\command") "Protocol handler key missing: $protoKey"
        $protoCmd = (Get-ItemProperty "$protoKey\shell\open\command").'(default)'
        Need ($protoCmd -like "*$cloud\$exeName*") "Protocol handler points to '$protoCmd'"

        # Prove Windows itself received the notification by reading Windows' own wpndatabase.db.
        $wpnSrc = "$env:LOCALAPPDATA\Microsoft\Windows\Notifications\wpndatabase.db"
        Need (Test-Path $wpnSrc) "Windows notification database not found at $wpnSrc"
        # Wait up to 20s for WpnUserService to flush the delivered toast to wpndatabase.
        $py = 'import sqlite3, sys; c = sqlite3.connect(sys.argv[1]); rows = c.execute("SELECT h.PrimaryId, n.Payload FROM Notification n JOIN NotificationHandler h ON n.HandlerId = h.RecordId WHERE h.PrimaryId = ?", ("LRGEX.Restore",)).fetchall(); c.close(); print("\n".join((r[1].decode("utf-8", "ignore") if isinstance(r[1], (bytes, bytearray)) else str(r[1])) for r in rows))'
        $wpnProof = Wait-For {
            Remove-Item $wpnCopy -Recurse -Force -ErrorAction SilentlyContinue
            New-Item -ItemType Directory $wpnCopy -Force | Out-Null
            foreach ($suffix in '', '-wal', '-shm') {
                $srcFile = "$wpnSrc$suffix"
                if (Test-Path $srcFile) {
                    $inStream = [IO.File]::Open($srcFile, 'Open', 'Read', 'ReadWrite')
                    try {
                        $outStream = [IO.File]::Create("$wpnCopy\wpndatabase.db$suffix")
                        try { $inStream.CopyTo($outStream) } finally { $outStream.Dispose() }
                    } finally { $inStream.Dispose() }
                }
            }
            $payloads = (& python -c $py "$wpnCopy\wpndatabase.db") -join "`n"
            if ($payloads -like '*LockedBackupTest*' -and $payloads -like '*busy.db*' -and $payloads -like '*lrgex-restore:open*') {
                $payloads
            }
        } "Windows wpndatabase.db did not record LRGEX.Restore toast for LockedBackupTest/busy.db" 20
        Need ([bool]$wpnProof) "Windows wpndatabase.db did not record LRGEX.Restore toast for LockedBackupTest/busy.db"

        # Clicking the notification (protocol activation) after -sync exited opens the window.
        Start-Process 'lrgex-restore:open'
        $script:app = Wait-For { Get-Process ([IO.Path]::GetFileNameWithoutExtension($exeName)) | Where-Object Path -eq "$cloud\$exeName" } 'Protocol click did not open LRGEX Restore' 30
        Use-OpenWindow
        Need (@(Get-Shown).Name -like '*LockedBackupTest*') 'Window health bar does not show LockedBackupTest problem'
        Close-Window

        # Unlock and sync -> problem clears cleanly to GREEN.
        $lockBusy.Dispose(); $lockBusy = $null
        $lockZero.Dispose(); $lockZero = $null
        Remove-Item "$stateDir\last-sync-*" -ErrorAction SilentlyContinue
        Start-Process "$cloud\$exeName" -ArgumentList '-sync' -Wait
        $st3 = Json status
        Need ($st3.health_status -eq 'GREEN') "After unlock, health must return to GREEN, got $($st3.health_status): $($st3.health_label)"
        'Day 1 AMBER, Day 2 RED, Windows wpndatabase.db recorded LRGEX.Restore toast, protocol click opened window, unlock restored GREEN'
    } finally {
        if ($lockBusy) { $lockBusy.Dispose() }
        if ($lockZero) { $lockZero.Dispose() }
        Close-Window
        Remove-Item $wpnCopy -Recurse -Force -ErrorAction SilentlyContinue
        if ((Get-Protected) -like "*$lockDir*") {
            Good remove $lockDir --delete-backup --yes | Out-Null
        }
        Remove-Item $lockDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Test 'A backup folder of a newer version is never changed' {
    $good = [IO.File]::ReadAllText($list)
    $newer = $good -replace '"Format": \d+', '"Format": 99'
    Need ($newer -ne $good) 'There is no format number in the list'
    $backups = Get-Backups
    try {
        [IO.File]::WriteAllText($list, $newer)
        foreach ($command in @('sync'), @('add', "$data\Saves"), @('config', 'set', 'max-versions', '5')) {
            $r = Lr-Run @command
            Need ($r.Code -eq 1 -and $r.Text -like '*newer version*') $r.Short
        }
        $script:app = Start-Process "$cloud\$exeName" -PassThru
        Answer 'Folder List Unreadable' 'OK' '*newer version*Please update*'
        Use-OpenWindow
        Need (@(Get-Shown).Name -like '*from a newer version*') 'The green bar does not say it'
        Need ([IO.File]::ReadAllText($list) -eq $newer) 'The list was changed'
        Need-Same $backups (Get-Backups) 'the backups'
        'it stopped, changed nothing, and asked for an update'
    } finally { Close-Window; [IO.File]::WriteAllText($list, $good) }
}

Test 'Locked home-id files never stop the daily backup or the window' {
    $stateDir = "$env:LOCALAPPDATA\LRGEX\Restore"
    $homeIdFile = "$cloud\.lrgex\home-id"
    $localIdFile = "$stateDir\connected-home-id"
    $localSyncGlob = "$stateDir\last-sync-*"
    $lockHomeId = $null
    $lockLocalId = $null
    try {
        # Ensure both home-id files exist on this already-connected PC.
        Good sync | Out-Null
        Need (Test-Path $homeIdFile) "Missing $homeIdFile"
        Need (Test-Path $localIdFile) "Missing $localIdFile"

        # Lock BOTH home-id files exclusively (worst-case cloud drive + local lock).
        $lockHomeId = [IO.File]::Open($homeIdFile, 'Open', 'ReadWrite', 'None')
        $lockLocalId = [IO.File]::Open($localIdFile, 'Open', 'ReadWrite', 'None')

        # 1. Real scheduled backup must still run and back up the new file!
        Remove-Item $localSyncGlob -ErrorAction SilentlyContinue
        New-RandomFile "$normal\locked_id_day.txt" 3KB
        Start-ScheduledTask $taskName
        $marker = $null
        for ($i = 0; $i -lt 90; $i++) {
            $marker = Get-ChildItem $localSyncGlob -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($marker -and (Get-ScheduledTask $taskName).State -ne 'Running') { break }
            Start-Sleep 1
        }
        Need ([bool]$marker) "Scheduled backup did not complete while home-id files were locked (LastTaskResult=$((Get-ScheduledTaskInfo $taskName).LastTaskResult))"

        # 2. Opening the window while both ID files are locked must still succeed!
        Open-Window
        Wait-For { Find-Text "✓ $($protected.Count) folders protected" } 'Window did not open cleanly while home-id files were locked' | Out-Null
        Close-Window

        # 3. Verify the new file really made it into the backup!
        $expected = Get-Files $normal
        Clear-Folder $normal
        Good restore $normal --yes | Out-Null
        Need-Same $expected (Get-Files $normal) $normal
        'scheduled backup and window both succeeded while home-id and connected-home-id were locked'
    } finally {
        Close-Window
        if ($lockHomeId) { $lockHomeId.Dispose() }
        if ($lockLocalId) { $lockLocalId.Dispose() }
    }
}

Test 'After a real format, new small files and 5 backups never overwrite the old backup' {
    $fmtKeep = "$data\FormatKeepOld"
    $fmtRestoreFirst = "$data\FormatRestoreFirst"
    $stateDir = "$env:LOCALAPPDATA\LRGEX\Restore"
    $before = Get-Protected
    try {
        # 1. Seed two folders with many files on the "old Windows" and back them up.
        for ($i = 1; $i -le 20; $i++) { New-RandomFile "$fmtKeep\file_$i.dat" 4KB }
        for ($i = 1; $i -le 5; $i++) { New-RandomFile "$fmtKeep\sub\deep_$i.txt" 2KB }
        for ($i = 1; $i -le 10; $i++) { New-RandomFile "$fmtRestoreFirst\doc_$i.txt" 3KB }
        $oldKeepFiles = Get-Files $fmtKeep
        $oldRFFiles = Get-Files $fmtRestoreFirst
        Good add $fmtKeep --no-sync | Out-Null
        Good config set auto-restore $fmtKeep off | Out-Null
        Good sync $fmtKeep | Out-Null
        Good add $fmtRestoreFirst --no-sync | Out-Null
        Good config set auto-restore $fmtRestoreFirst off | Out-Null
        Good sync $fmtRestoreFirst | Out-Null

        # 2. Simulate a real format: remove app hooks, per-PC state, and customer folders
        #    while keeping ONLY the backup folder ($cloud).
        Remove-Item $homeKey, $menuKey -Recurse -Force -ErrorAction SilentlyContinue
        Unregister-ScheduledTask $taskName -Confirm:$false -ErrorAction SilentlyContinue
        Remove-Item $stateDir -Recurse -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $fmtKeep, $fmtRestoreFirst -Recurse -Force

        # 3. Connect the existing backup folder on the "new Windows".
        Good init $cloud --direct --yes | Out-Null
        Need (@(Get-ChildItem "$stateDir\old-backups-*.json" -ErrorAction SilentlyContinue).Count -eq 1) 'Connect after format did not write old-backups-*.json'

        # 4. Second case: connect and restore first -> NO orange dot and NO From before this Windows entry.
        Good restore $fmtRestoreFirst --yes | Out-Null
        Need-Same $oldRFFiles (Get-Files $fmtRestoreFirst) $fmtRestoreFirst
        for ($n = 1; $n -le 3; $n++) {
            [IO.File]::WriteAllText("$fmtRestoreFirst\after_restore.txt", "change-$n")
            Good sync $fmtRestoreFirst | Out-Null
        }
        $rfList = @((Json list).folders | Where-Object path -eq $fmtRestoreFirst)[0]
        Need (-not $rfList.from_before_windows) 'Restore-first folder must not have from_before_windows'
        Need ($rfList.before_restore_count -eq 0) 'Restore-first folder must have no orange dot (before_restore_count = 0)'
        $rfBtw = @((Json versions $fmtRestoreFirst).versions | Where-Object { $_.kind -eq 'before_this_windows' })
        Need ($rfBtw.Count -eq 0) "Restore-first folder must have 0 From before this Windows entries, got $($rfBtw.Count)"

        # 5. First case: new small files appear in $fmtKeep before restoring, then 5 changed backups run.
        New-Item -ItemType Directory $fmtKeep -Force | Out-Null
        [IO.File]::WriteAllText("$fmtKeep\fresh_app.ini", 'fresh-init')
        [IO.File]::WriteAllText("$fmtKeep\fresh_log.txt", 'log-0')
        for ($n = 1; $n -le 5; $n++) {
            [IO.File]::WriteAllText("$fmtKeep\fresh_log.txt", "log-$n")
            Good sync $fmtKeep | Out-Null
        }

        $keepList = @((Json list).folders | Where-Object path -eq $fmtKeep)[0]
        Need ($keepList.from_before_windows -eq $true) 'FormatKeepOld must report from_before_windows = true after 5 backups'
        $keepBtw1 = @((Json versions $fmtKeep).versions | Where-Object { $_.kind -eq 'before_this_windows' })
        Need ($keepBtw1.Count -eq 1) "Expected exactly 1 From before this Windows entry after format 1, got $($keepBtw1.Count)"
        Need ($keepBtw1[0].display -like 'Backup from your old Windows,*') "Unexpected display label: $($keepBtw1[0].display)"
        $win1EntryId = $keepBtw1[0].id
        $win2KeepFiles = Get-Files $fmtKeep

        # 6. SECOND format without restoring or deleting entry 1: Windows 2's backup must ALSO be preserved!
        Remove-Item $homeKey, $menuKey -Recurse -Force -ErrorAction SilentlyContinue
        Unregister-ScheduledTask $taskName -Confirm:$false -ErrorAction SilentlyContinue
        Remove-Item $stateDir -Recurse -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $fmtKeep -Recurse -Force
        Good init $cloud --direct --yes | Out-Null

        New-Item -ItemType Directory $fmtKeep -Force | Out-Null
        [IO.File]::WriteAllText("$fmtKeep\win3_only.ini", 'win3-0')
        for ($n = 1; $n -le 3; $n++) {
            [IO.File]::WriteAllText("$fmtKeep\win3_only.ini", "win3-$n")
            Good sync $fmtKeep | Out-Null
        }

        $keepBtw2 = @((Json versions $fmtKeep).versions | Where-Object { $_.kind -eq 'before_this_windows' })
        Need ($keepBtw2.Count -eq 2) "Expected 2 From before this Windows entries after 2 formats, got $($keepBtw2.Count)"
        $win2Entry = @($keepBtw2 | Where-Object { $_.id -ne $win1EntryId })[0]
        Need ($null -ne $win2Entry) 'Missing second From before this Windows entry'

        # 7. Restore BOTH entries: entry 1 gives back all 25 Windows-1 files, entry 2 gives back Windows-2 files!
        Good versions restore $fmtKeep $win1EntryId --yes | Out-Null
        Need-Same $oldKeepFiles (Get-Files $fmtKeep) "$fmtKeep (Windows 1)"
        Good versions restore $fmtKeep $win2Entry.id --yes | Out-Null
        Need-Same $win2KeepFiles (Get-Files $fmtKeep) "$fmtKeep (Windows 2)"

        # 8. Customer can delete both 'From before this Windows' entries cleanly.
        Good versions delete $fmtKeep $win1EntryId --yes | Out-Null
        Good versions delete $fmtKeep $win2Entry.id --yes | Out-Null
        $keepAfter = @((Json list).folders | Where-Object path -eq $fmtKeep)[0]
        Need (-not $keepAfter.from_before_windows) 'From before this Windows entries were not deleted'

        # Leave a clean sync so unchanged $protected folders clear their old-backups list entries.
        Good sync | Out-Null
        'both formats kept their own From before this Windows entry and restored identically; restore-first left no dot or entry'
    } finally {
        if (-not (Get-ItemProperty $homeKey -ErrorAction SilentlyContinue).HomePath) {
            Good init $cloud --direct --yes | Out-Null
        }
        foreach ($f in $fmtKeep, $fmtRestoreFirst) {
            Lr-Run remove $f --delete-backup --yes | Out-Null
            Remove-Item -LiteralPath $f -Recurse -Force -ErrorAction SilentlyContinue
        }
        Need ((Get-Protected) -eq $before) 'The list is different afterwards'
    }
}

# ==================== REMOVE AND INSTALL AGAIN ====================

$script:baselineReady = $false
Write-Host "`n== Remove and install again" -ForegroundColor Cyan

Test 'Uninstall keeps every file and backup' {
    $files = Get-Files $data; $backups = Get-Backups
    # Ensure uninstall also cleans any remaining old-backups-*.json and connected-home-id files.
    New-Item -ItemType Directory "$env:LOCALAPPDATA\LRGEX\Restore" -Force | Out-Null
    Set-Content "$env:LOCALAPPDATA\LRGEX\Restore\old-backups-uninstallcheck.json" '{"entries":{"Test_12345678":null}}' -Encoding utf8NoBOM
    Uninstall $userApp
    Need-Same $files (Get-Files $data) 'the files'
    Need-Same $backups (Get-Backups) 'the backups'
    Need (([Environment]::GetEnvironmentVariable('Path', 'User') -split ';') -notcontains $userApp) 'The old PATH entry is still there'
    Need (-not (Test-Path 'HKCU:\Software\Classes\AppUserModelId\LRGEX.Restore')) 'Notification AUMID registry key was not removed on uninstall'
    Need (-not (Test-Path 'HKCU:\Software\Classes\lrgex-restore')) 'Notification protocol registry key was not removed on uninstall'
    Need (@(Get-ChildItem "$env:LOCALAPPDATA\LRGEX\Restore\last-sync-*" -ErrorAction SilentlyContinue).Count -eq 0) 'Per-PC last-sync marker was not removed on uninstall'
    Need (@(Get-ChildItem "$env:LOCALAPPDATA\LRGEX\Restore\old-backups-*.json" -ErrorAction SilentlyContinue).Count -eq 0) 'Per-PC old-backups list was not removed on uninstall'
    Need (-not (Test-Path "$env:LOCALAPPDATA\LRGEX\Restore\connected-home-id")) 'Per-PC connected-home-id was not removed on uninstall'
    'the program is gone, everything of the customer is still there, notification keys and local markers removed'
}

Test 'Without the installer: the window adds lr by itself' {
    $path = @([Environment]::GetEnvironmentVariable('Path', 'User') -split ';' | Where-Object { $_ })
    try {
        Open-Window
        Wait-For {
            (Test-Path "$cloud\lr.cmd") -and
            (([Environment]::GetEnvironmentVariable('Path', 'User') -split ';') -contains $cloud)
        } 'The window did not add lr to PATH within 20 seconds' 20 | Out-Null
        $proof = Need-OneOfEverything
        Need-Same (@($path) + $cloud) @([Environment]::GetEnvironmentVariable('Path', 'User') -split ';' | Where-Object { $_ }) 'PATH'
        Good status | Out-Null
        $proof
    } finally { Close-Window }
}

Test 'A new PC: install for all users and connect the backup folder' {
    # Everything of the old PC is gone, only the cloud drive with the backups came along
    Get-ChildItem $data -Force | Where-Object FullName -notin $protected | Remove-Item -Recurse -Force
    Good sync | Out-Null
    $files = Get-Files $data
    Remove-Item $homeKey, $menuKey -Recurse -Force
    Unregister-ScheduledTask $taskName -Confirm:$false
    $path = @([Environment]::GetEnvironmentVariable('Path', 'User') -split ';' | Where-Object { $_ -and $_ -ne $cloud }) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $path, 'User')
    Remove-Item $data -Recurse -Force
    Install $NewSetup '/ALLUSERS'
    $r = Lr-Run status
    Need ($r.Code -eq 3) "It is not set up yet, but: $($r.Short)"
    Good init $cloud --direct --yes | Out-Null
    Good restore --all --yes | Out-Null
    Need-Same $files (Get-Files $data) 'the files'
    $proof = Need-OneOfEverything
    "$($files.Count) files came back, $proof"
}

Test 'Uninstall for all users' {
    $backups = Get-Backups
    Uninstall $allUsersApp
    Need-Same $backups (Get-Backups) 'the backups'
    Need (([Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';') -notcontains $allUsersApp) 'The PATH entry is still there'
    'the program is gone, the backups are still there'
}

# ==================== REPORT ====================

Copy-Item "$cloud\.lrgex\*.log" $Results -ErrorAction SilentlyContinue
$script:tests | ConvertTo-Json | Set-Content "$Results\results.json" -Encoding utf8
$failed = @($script:tests | Where-Object { -not $_.Passed })
$table = @("## Robot test: $($script:tests.Count - $failed.Count) of $($script:tests.Count) passed", '', "$oldVersion -> new version, commit $env:GITHUB_SHA", '', '| | Test | Seconds |', '|---|---|---|')
$table += $script:tests | ForEach-Object { "| $(if ($_.Passed) { '✅' } else { '❌' }) | $($_.Test) | $($_.Seconds) |" }
$table | Add-Content $env:GITHUB_STEP_SUMMARY -Encoding utf8
Write-Host "`n$($script:tests.Count) tests, $($failed.Count) failed."
if ($failed) { exit 1 }
