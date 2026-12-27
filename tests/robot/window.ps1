<#
The eyes and hands of the robot test: finds the texts of the window by name, presses the buttons with
the real mouse, answers the questions of Windows, and compares the window with the approved pictures.

To approve a changed look: download "robot-results" of the run, look at its folder "pictures", and
copy the new picture to tests/robot/pictures.
#>
Add-Type -AssemblyName System.Drawing, System.Windows.Forms, UIAutomationClient, UIAutomationTypes
Add-Type @'
using System; using System.Collections.Generic; using System.Runtime.InteropServices; using System.Text;
public static class Win {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref Point p);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int t, uint flags);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int how);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint what, IntPtr a, IntPtr b);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint what, int x, int y, int data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();

    delegate bool Each(IntPtr h, IntPtr extra);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each each, IntPtr extra);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr h, Each each, IntPtr extra);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint process);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder name, int size);
    [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr h, uint what, IntPtr size, StringBuilder text);

    // A question of Windows, or one part of it: a button, a text or a box.
    public class Part { public IntPtr Handle; public string Kind, Text; public int Id; }

    static Part Read(IntPtr h) {
        var kind = new StringBuilder(100); GetClassName(h, kind, 100);
        var text = new StringBuilder(9000); SendMessage(h, 0x0D, (IntPtr)9000, text);
        return new Part { Handle = h, Kind = kind.ToString(), Text = text.ToString(), Id = GetDlgCtrlID(h) };
    }
    public static List<Part> Questions(int process) {
        var found = new List<Part>();
        EnumWindows((h, _) => {
            uint owner; GetWindowThreadProcessId(h, out owner);
            if (owner == process && IsWindowVisible(h)) { var part = Read(h); if (part.Kind == "#32770") found.Add(part); }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static List<Part> Parts(IntPtr question) {
        var found = new List<Part>();
        EnumChildWindows(question, (h, _) => { found.Add(Read(h)); return true; }, IntPtr.Zero);
        return found;
    }

    // Counts the pixels that are clearly different, and paints them red in `b`.
    public static int Different(byte[] a, byte[] b) {
        int count = 0;
        for (int i = 0; i < a.Length; i += 4) {
            bool same = Math.Abs(a[i] - b[i]) < 48 && Math.Abs(a[i + 1] - b[i + 1]) < 48 && Math.Abs(a[i + 2] - b[i + 2]) < 48;
            if (same) continue;
            count++;
            b[i] = 0; b[i + 1] = 0; b[i + 2] = 255;
        }
        return count;
    }
}
'@
[Win]::SetProcessDPIAware() | Out-Null

$approved = "$PSScriptRoot\pictures"
$allowedPixels = 8
$script:app = $null       # the process of the open window
$script:window = [IntPtr]::Zero
$script:looks = [Collections.Generic.List[string]]::new()

# The screen of GitHub is smaller than the window, the lowest buttons would be behind the taskbar.
function Set-Screen {
    Set-DisplayResolution -Width 1920 -Height 1080 -Force | Out-Null
    Wait-For { [Windows.Forms.SystemInformation]::PrimaryMonitorSize.Height -ge 1080 } 'The screen is too small for the window'
}

# Asks again and again until there is an answer.
function Wait-For([scriptblock]$ask, [string]$problem, [int]$seconds = 20) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        try { $answer = & $ask } catch { $answer = $null }
        if ($answer) { return $answer }
        Start-Sleep -Milliseconds 200
    } while ($clock.Elapsed.TotalSeconds -lt $seconds)
    throw "$problem. $(Get-Situation)"
}

# What a person would see now, for the message of a failed test.
function Get-Situation {
    try {
        $screen = [Windows.Forms.SystemInformation]::VirtualScreen
        $picture = [Drawing.Bitmap]::new($screen.Width, $screen.Height)
        $graphics = [Drawing.Graphics]::FromImage($picture)
        $graphics.CopyFromScreen($screen.Location, [Drawing.Point]::Empty, $picture.Size)
        $picture.Save("$Results\problem-$(Get-Date -Format HHmmss).png")
        $graphics.Dispose(); $picture.Dispose()
        $questions = @([Win]::Questions($script:app.Id) | ForEach-Object { "[$($_.Text)] $(Get-DialogText $_)" })
        "Open questions: $($questions -join ' ; '). The window shows: $((Get-Shown).Name -join ' | ')"
    } catch { "The window cannot be read: $($_.Exception.Message)" }
}

# ==================== THE WINDOW ====================

# Opens the window from the backup folder and waits until it can be used.
function Open-Window {
    $script:app = Start-Process "$cloud\$exeName" -PassThru
    Use-OpenWindow
}

function Use-OpenWindow {
    # The app first makes an invisible window without a size, that is not the one
    Wait-For {
        $script:app.Refresh(); $script:window = $script:app.MainWindowHandle
        $script:app.HasExited -or ($script:window -ne 0 -and (Get-Area).Width -gt 200)
    } 'No window appeared' 60 | Out-Null
    Need (-not $script:app.HasExited) "The app closed by itself, exit code $($script:app.ExitCode)"
    [Win]::SetWindowPos($script:window, 0, 60, 20, 0, 0, 5) | Out-Null    # move it, keep its size
    Wait-For { Find-Text 'Protect Folder' } 'The window does not show its buttons' 30 | Out-Null
    Show-InFront
}

# GitHub has a window of its own on the screen, sometimes right above ours.
function Show-InFront {
    foreach ($place in -1, -2) { [Win]::SetWindowPos($script:window, $place, 0, 0, 0, 0, 3) | Out-Null }    # above all others, then normal again
    $area = Get-Area
    Press-Mouse ($area.X + 200) ($area.Y - 12)    # the title bar
}

function Press-X { [Win]::PostMessage($script:window, 0x10, 0, 0) | Out-Null }

function Close-Window {
    if ($script:app -and -not $script:app.HasExited) { Stop-Process -Id $script:app.Id -Force; $script:app.WaitForExit() }
}

# The place of the window on the screen, without its frame.
function Get-Area {
    $size = [Win+Rect]::new(); $corner = [Win+Point]::new()
    [Win]::GetClientRect($script:window, [ref]$size) | Out-Null
    [Win]::ClientToScreen($script:window, [ref]$corner) | Out-Null
    [Drawing.Rectangle]::new($corner.X, $corner.Y, $size.Right, $size.Bottom)
}

# Every text and box that is inside the window now. What is on top comes last.
function Get-Shown {
    $area = Get-Area
    $root = [Windows.Automation.AutomationElement]::FromHandle($script:window)
    foreach ($element in $root.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)) {
        $now = $element.Current
        $box = $now.BoundingRectangle
        if ($box.IsEmpty -or $box.Width -lt 1) { continue }
        $x = [int]($box.X + $box.Width / 2); $y = [int]($box.Y + $box.Height / 2)
        if (-not $area.Contains($x, $y)) { continue }
        $isBox = $now.ControlType -eq [Windows.Automation.ControlType]::Edit
        $val = ''
        if ($isBox) {
            $pat = $null
            if ($element.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern, [ref]$pat)) {
                $val = [string]$pat.Current.Value
            }
        }
        [pscustomobject]@{ Name = $now.Name.Trim(); Value = $val; IsBox = $isBox; X = $x; Y = $y; Place = $box }
    }
}

# The topmost text with this name. With -Row: the one in the same line as another text.
function Find-Text([string]$name, [string]$row) {
    $shown = @(Get-Shown)
    $found = @($shown | Where-Object Name -ceq $name)
    if ($row) {
        $line = @($shown | Where-Object Name -ceq $row)[-1]
        if (-not $line) { return }
        $found = @($found | Where-Object { [Math]::Abs($_.Y - $line.Y) -lt 19 -and $_.X -gt $line.X })
    }
    if ($found) { $found[-1] }
}

# ==================== MOUSE AND KEYBOARD ====================

function Press-Mouse([int]$x, [int]$y) {
    [Win]::SetCursorPos($x, $y) | Out-Null
    Start-Sleep -Milliseconds 80
    [Win]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 50
    [Win]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 150
}

function Press([string]$name, [string]$row) {
    $text = Wait-For { Find-Text $name $row } "'$name' $(if ($row) { "in the line '$row' " })is not in the window"
    Press-Mouse $text.X $text.Y
}

function Get-BoxValue {
    $box = @(Get-Shown | Where-Object IsBox)[-1]
    if ($box) { $box.Value } else { $null }
}

# Clicks a folder row to select ($expected = its path) or deselect ($expected = '').
# Verifies source-text took the expected value; if Slint's 500ms config-poll timer
# rebuilt the list model mid-click (destroying the row TouchArea between mouse-down
# and mouse-up), clicks again once the row is back, and fails if selection does not stick.
function Select-Row([string]$name, [string]$expected = '') {
    for ($try = 0; $try -lt 4; $try++) {
        Press $name
        $clock = [Diagnostics.Stopwatch]::StartNew()
        while ($clock.Elapsed.TotalMilliseconds -lt 1500) {
            if ((Get-BoxValue) -eq $expected) { return }
            Start-Sleep -Milliseconds 100
        }
    }
    throw "Row '$name' did not change selection to '$expected' (box holds '$(Get-BoxValue)'). $(Get-Situation)"
}

function Hover([string]$name, [string]$row) {
    $text = Wait-For { Find-Text $name $row } "'$name' $(if ($row) { "in the line '$row' " })is not in the window"
    [Win]::SetCursorPos($text.X, $text.Y) | Out-Null
    Start-Sleep -Milliseconds 350
    $text
}

function Press-Tool([string]$name) { Press 'Tools'; Press $name }

# Turns the wheel down over the list of folders.
function Scroll-ListDown {
    $header = Wait-For { Find-Text 'Folder' } 'The list is not in the window'
    [Win]::SetCursorPos($header.X, $header.Y + 60) | Out-Null
    Start-Sleep -Milliseconds 100
    foreach ($i in 1..10) { [Win]::mouse_event(0x800, 0, 0, -120, [UIntPtr]::Zero); Start-Sleep -Milliseconds 30 }
    Start-Sleep -Milliseconds 300
}

# Replaces the text of the topmost box.
function Write-Box([string]$text) {
    $box = Wait-For { @(Get-Shown | Where-Object IsBox)[-1] } 'There is no box to write in'
    Press-Mouse $box.X $box.Y
    Write-Keys $text
}

# Replaces the text of the box that has the cursor.
function Write-Keys([string]$text) {
    [Windows.Forms.SendKeys]::SendWait('^a{DEL}')
    [Windows.Forms.SendKeys]::SendWait(($text -replace '[+^%~(){}\[\]]', '{$0}'))
    [Windows.Forms.SendKeys]::Flush()
    Start-Sleep -Milliseconds 150
}

# ==================== QUESTIONS AND FILE WINDOWS OF WINDOWS ====================

function Get-DialogText($question) {
    ([Win]::Parts($question.Handle) | Where-Object Kind -eq 'Static').Text -join ' ' -replace '\s+', ' '
}

function Wait-ForDialog([string]$title) {
    Wait-For { [Win]::Questions($script:app.Id) | Where-Object Text -eq $title | Select-Object -First 1 } "The message '$title' did not come"
}

function Press-DialogButton($question, $button) {
    [Win]::PostMessage($question.Handle, 0x111, $button.Id, $button.Handle) | Out-Null
    Wait-For { -not [Win]::IsWindow($question.Handle) } "'$($question.Text)' stays open" | Out-Null
}

# Waits for a question or message with this title, checks its text and presses a button.
function Answer([string]$title, [string]$button, [string]$expected = '*') {
    $question = Wait-ForDialog $title
    $found = Wait-For { [Win]::Parts($question.Handle) | Where-Object { $_.Kind -eq 'Button' -and $_.Text.Replace('&', '') -eq $button } | Select-Object -First 1 } "'$title' has no button '$button'"
    $text = Get-DialogText $question
    Need ($text -like $expected) "'$title' says: $text"
    Press-DialogButton $question $found
}

function Press-Part($part) {
    $place = [Win+Rect]::new()
    [Win]::GetWindowRect($part.Handle, [ref]$place) | Out-Null
    Press-Mouse (($place.Left + $place.Right) / 2) (($place.Top + $place.Bottom) / 2)
}

# Chooses a file or folder in the normal window of Windows.
function Choose-Path([string]$title, [string]$path) {
    $question = Wait-ForDialog $title
    # Wait for the name edit box to exist and settle, then type until the box actually holds $path
    # (Windows sometimes overwrites the edit box once right after opening the dialog).
    $box = Wait-For { [Win]::Parts($question.Handle) | Where-Object { $_.Kind -eq 'Edit' -and $_.Id -in 1001, 1148, 1152 } | Select-Object -First 1 } "'$title' has no box for the name, only: $(([Win]::Parts($question.Handle) | ForEach-Object { "$($_.Kind) $($_.Id)" }) -join ', ')"
    $typed = $false
    for ($try = 0; $try -lt 6 -and -not $typed; $try++) {
        Press-Part $box
        Write-Keys $path
        $cur = [Win]::Parts($question.Handle) | Where-Object { $_.Handle -eq $box.Handle } | Select-Object -First 1
        if ($cur -and $cur.Text -eq $path) { $typed = $true; break }
        Start-Sleep -Milliseconds 300
    }
    Need $typed "Could not enter '$path' into '$title' dialog edit box"
    $button = Wait-For { [Win]::Parts($question.Handle) | Where-Object { $_.Kind -eq 'Button' -and $_.Id -eq 1 } | Select-Object -First 1 } "'$title' has no confirm button"
    if ($box.Id -ne 1152) { Press-DialogButton $question $button; return }
    # In the folder dialog, Enter navigates into the folder and updates/clears box 1152, then the button confirms it.
    [Windows.Forms.SendKeys]::SendWait('{ENTER}')
    [Windows.Forms.SendKeys]::Flush()
    $navClock = [Diagnostics.Stopwatch]::StartNew()
    while ($navClock.Elapsed.TotalSeconds -lt 5 -and [Win]::IsWindow($question.Handle)) {
        $cur = [Win]::Parts($question.Handle) | Where-Object { $_.Handle -eq $box.Handle } | Select-Object -First 1
        if (-not $cur -or $cur.Text -ne $path) { break }
        Start-Sleep -Milliseconds 100
    }
    if ([Win]::IsWindow($question.Handle)) {
        Press-Part $button
        Wait-For { -not [Win]::IsWindow($question.Handle) } "'$title' stays open" | Out-Null
    }
}

# ==================== PICTURES ====================

function Get-Picture {
    $area = Get-Area
    $picture = [Drawing.Bitmap]::new($area.Width, $area.Height)
    $graphics = [Drawing.Graphics]::FromImage($picture)
    $graphics.CopyFromScreen($area.Location, [Drawing.Point]::Empty, $picture.Size)
    $graphics.Dispose()
    $picture
}

function Get-Pixels([Drawing.Bitmap]$picture, [byte[]]$write) {
    $all = [Drawing.Rectangle]::new(0, 0, $picture.Width, $picture.Height)
    $lock = $picture.LockBits($all, $(if ($write) { 'WriteOnly' } else { 'ReadOnly' }), 'Format32bppArgb')
    try {
        if ($write) { [Runtime.InteropServices.Marshal]::Copy($write, 0, $lock.Scan0, $write.Length); return }
        $pixels = [byte[]]::new($lock.Stride * $picture.Height)
        [Runtime.InteropServices.Marshal]::Copy($lock.Scan0, $pixels, 0, $pixels.Length)
        , $pixels
    } finally { $picture.UnlockBits($lock) }
}

# Compares the window with the approved picture. Texts that are different every day are covered.
function Look([string]$name, [string]$changing = '^v\d+\.\d+\.\d+$', [switch]$KeepCursor) {
    $area = Get-Area
    if (-not $KeepCursor) { [Win]::SetCursorPos($area.Right + 100, $area.Top + 100) | Out-Null }    # nothing is lit up by the mouse
    Start-Sleep -Milliseconds 500
    $picture = Get-Picture
    # It is ready when nothing moves any more
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Milliseconds 400
        $next = Get-Picture
        $moved = [Win]::Different((Get-Pixels $picture), (Get-Pixels $next))
        $picture.Dispose(); $picture = $next
        if ($moved -eq 0) { break }
    }
    $graphics = [Drawing.Graphics]::FromImage($picture)
    foreach ($text in Get-Shown | Where-Object Name -match $changing) {
        $graphics.FillRectangle([Drawing.Brushes]::Black, [int]($text.Place.X - $area.X), [int]($text.Place.Y - $area.Y), [int]$text.Place.Width, [int]$text.Place.Height)
    }
    $graphics.Dispose()
    New-Item -ItemType Directory "$Results\pictures" -Force | Out-Null
    $picture.Save("$Results\pictures\$name.png")

    if (-not (Test-Path "$approved\$name.png")) { $script:looks.Add("'$name' has no approved picture yet"); $picture.Dispose(); return }
    $old = [Drawing.Bitmap]::new("$approved\$name.png")
    if ($old.Size -ne $picture.Size) { $script:looks.Add("'$name' was $($old.Width) x $($old.Height), now $($picture.Width) x $($picture.Height)") }
    else {
        $pixels = Get-Pixels $picture
        $different = [Win]::Different((Get-Pixels $old), $pixels)
        if ($different -gt $allowedPixels) {
            Get-Pixels $picture $pixels
            $picture.Save("$Results\pictures\$name - different in red.png")
            $script:looks.Add("'$name' looks different ($different pixels)")
        }
    }
    $old.Dispose(); $picture.Dispose()
}

# At the end of a test, so one run shows every difference.
function Need-Looks([int]$count) {
    $problems = $script:looks -join ', '; $script:looks.Clear()
    Need (-not $problems) "$problems. The pictures are in robot-results. See the top of tests/robot/window.ps1 to approve them"
    "$count pictures are the same as the approved ones"
}
