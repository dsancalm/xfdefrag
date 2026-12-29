# SPDX-License-Identifier: MIT
# The app on Windows, driven the way a screen reader does (UI Automation): from
# the list of drives to a defragmented one, on a disk of its own.
#
#     python tests/windows.py window DIR     makes it, mounted at V:
#     pwsh gui/tests/window.ps1 -App APP.exe -Out DIR
#
# As an administrator, so that Windows does not ask for permission.
param([Parameter(Mandatory)] [string] $App, [Parameter(Mandatory)] [string] $Out)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
$UI = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
New-Item -ItemType Directory -Force $Out | Out-Null

function Wait-For([string] $what, [scriptblock] $cond, [int] $seconds = 30) {
    $end = (Get-Date).AddSeconds($seconds)
    do {
        if ($proc.HasExited) { throw "the app ended by itself: $($proc.ExitCode)" }
        $v = & $cond
        if ($v) { return $v }
        Start-Sleep -Milliseconds 50
    } while ((Get-Date) -lt $end)
    if (-not $win) { throw "waited for: $what" }
    Save-Window 'failed'
    $all = $win.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    $all | ForEach-Object { try { "$($_.Current.ControlType.ProgrammaticName) '$($_.Current.Name)'" } catch {} } | Out-Host
    throw "waited for: $what"
}

# The first enabled element with $name in its name; of a type, if it is given.
function Find([string] $name, $type) {
    $all = $win.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($e in $all) {
        try {
            $c = $e.Current
            if ("$($c.Name)".Contains($name) -and $c.IsEnabled -and (-not $type -or $c.ControlType -eq $type)) { return $e }
        } catch [System.Windows.Automation.ElementNotAvailableException] {}
    }
}

function Press([string] $name) {
    $button = [System.Windows.Automation.ControlType]::Button
    # its final position: while a screen changes, the old elements are there too
    Wait-For $name { Find $name $button } | Out-Null
    Start-Sleep -Milliseconds 600
    $e = Wait-For $name { Find $name $button }
    $e.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
}

function Get-Picture($rect) {
    $b = [System.Drawing.Bitmap]::new([int] $rect.Width, [int] $rect.Height)
    $g = [System.Drawing.Graphics]::FromImage($b)
    $g.CopyFromScreen([int] $rect.X, [int] $rect.Y, 0, 0, $b.Size)
    $g.Dispose()
    $b
}

function Save-Window([string] $name) {
    (Get-Picture $win.Current.BoundingRectangle).Save((Join-Path $Out "$name.png"))
}

function Get-Map {
    $e = Wait-For 'the map' { Find 'Cluster map of the drive' }
    $m = [System.IO.MemoryStream]::new()
    (Get-Picture $e.Current.BoundingRectangle).Save($m, [System.Drawing.Imaging.ImageFormat]::Png)
    [System.Convert]::ToBase64String([System.Security.Cryptography.SHA256]::HashData($m.ToArray()))
}

# Whether others can use the drive. Test-Path fails on one that is locked.
function Free { [System.IO.Directory]::Exists('V:\') }

trap { $_.ScriptStackTrace | Out-Host; if ($win -and -not $proc.HasExited) { Save-Window 'failed' }; break }

Get-ChildItem V:\ -Recurse -File | Get-FileHash | ForEach-Object { "$($_.Hash) $($_.Path)" } | Set-Variable before

function Start-App {
    # in the folder where choosing a file of the drive leaves it: a drive with a
    # program there cannot be locked
    $script:proc = Start-Process (Resolve-Path $App) -WorkingDirectory 'V:\' -PassThru
    $script:win = $null
    # by its title too: the event loop has a window of its own
    $same = [System.Windows.Automation.AndCondition]::new(
        [System.Windows.Automation.PropertyCondition]::new($UI::ProcessIdProperty, $proc.Id),
        [System.Windows.Automation.PropertyCondition]::new($UI::NameProperty, 'XFDefrag'))
    $script:win = Wait-For 'the window' { $UI::RootElement.FindFirst($Scope::Children, $same) }
    # a virtual disk is not a removable one
    $can = [System.Windows.Automation.PropertyCondition]::new($UI::IsTogglePatternAvailableProperty, $true)
    $box = Wait-For 'the switch' { $win.FindAll($Scope::Descendants, $can) | Where-Object { "$($_.Current.Name)".Contains('Also show non-removable disks') } | Select-Object -First 1 }
    $box.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle()
    Wait-For 'the drive' { Find 'LAB' } | Out-Null
    Start-Sleep 1
}

# The user signs out in the middle of a job: it stops in order, with nothing to
# repair afterwards.
Add-Type -Namespace Win -Name Msg -MemberDefinition '[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);'
Start-App
Press 'LAB'
Press 'Defragment…'
Press 'Defragment now'
Wait-For 'the job' { Find 'Stop' } | Out-Null
$end = 0x16    # WM_ENDSESSION
[Win.Msg]::PostMessageW([IntPtr] $win.Current.NativeWindowHandle, $end, 1, 0) | Out-Null
if (-not $proc.WaitForExit(20000)) { throw 'the app did not end with the session' }
if ($proc.ExitCode) { throw "at the end of the session: $($proc.ExitCode)" }
chkdsk V:
if ($LASTEXITCODE) { throw "chkdsk after the end of the session: $LASTEXITCODE" }

Start-App
Save-Window '1-drives'
if (Find '(C:)') { throw 'the drive of Windows is in the list' }
Press 'LAB'
# not by its title, because the list says "files in pieces" too
Wait-For 'the analysis' { Find 'Defragment…' } | Out-Null
Start-Sleep 1
Save-Window '2-analysis'
if (Free) { throw 'the drive is open and others can use it' }
Press 'Defragment…'
Press 'Defragment now'
Wait-For 'the job' { Find 'Stop' } | Out-Null

# the map is drawn while the job runs
$maps = @{}
for ($i = 0; -not (Find 'No files in pieces') -and $i -lt 600; $i++) {
    # the screen may change in between
    try { if (Find 'Cluster map of the drive') { $maps[(Get-Map)] = 1 } } catch [System.Windows.Automation.ElementNotAvailableException] {}
    if ($i -eq 2) { Save-Window '3-working' }
    Start-Sleep -Milliseconds 100
}
"the map changed $($maps.Count) times" | Out-Host
if ($maps.Count -lt 4) { throw 'the map does not move while the job runs' }
Wait-For 'the result' { Find 'No files in pieces' } 120 | Out-Null
Start-Sleep 1
Save-Window '4-result'
Press 'Drives'
Wait-For 'the drive, back in Windows' { Free } | Out-Null
Wait-For 'the list' { Find 'LAB' } | Out-Null

Get-ChildItem V:\ -Recurse -File | Get-FileHash | ForEach-Object { "$($_.Hash) $($_.Path)" } | Set-Variable after
if (Compare-Object $before $after) { throw 'the files are not the same' }

# closed from its title bar, with a drive open
Press 'LAB'
Wait-For 'the analysis' { Find 'Defragment…' } | Out-Null
$sysCommand, $close = 0x112, 0xF060    # what its button sends
[Win.Msg]::PostMessageW([IntPtr] $win.Current.NativeWindowHandle, $sysCommand, $close, 0) | Out-Null
if (-not $proc.WaitForExit(20000)) { throw 'the app did not close' }
if ($proc.ExitCode) { throw "the app ended with $($proc.ExitCode)" }
if (-not (Free)) { throw 'the drive did not go back to Windows' }
chkdsk V: /f /x
if ($LASTEXITCODE) { throw "chkdsk: $LASTEXITCODE" }
