# Windows desktop checks for the Scroll to PDF preview: launch messages, numbered-row
# scenarios (mid-start, nested pane, sticky header, delayed loading, blinking elements,
# already-at-bottom, non-scrollable, left monitor, long chat), Esc, covered/moving panes,
# and uncertain seams.
# Run in the signed-in user's interactive session; it moves the real mouse and scrolls Edge.
#   powershell -File tests\scroll_pdf_e2e.ps1 -Exe target\debug\ledge-grab.exe -Out C:\tmp\lg-pdf
param([string]$Exe, [string]$Out, [string[]]$Only = @())
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $Out | Out-Null
$global:LogFile = Join-Path $Out "pdf-e2e.log"
Remove-Item $global:LogFile -ErrorAction SilentlyContinue
. (Join-Path $PSScriptRoot "win_driver.ps1")
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$Exe = (Resolve-Path $Exe).Path
$Verifier = (Resolve-Path (Join-Path $PSScriptRoot "verify_scroll_pdf.py")).Path
$results = New-Object Collections.ArrayList
$Title = "Ledge Grab Scroll to PDF Preview"
$RUN = 0x8000 + 2
$SCROLL_PDF = 12

function Result($name, $ok, $detail) {
    $line = "{0} {1}: {2}" -f ($(if ($ok) { "PASS" } else { "FAIL" })), $name, $detail
    Log $line; [void]$results.Add($line)
}

function Start-Exe([string]$data, [hashtable]$envs) {
    New-Item -ItemType Directory -Force $data | Out-Null
    $psi = New-Object Diagnostics.ProcessStartInfo $Exe
    $psi.UseShellExecute = $false
    $psi.EnvironmentVariables["LEDGE_GRAB_DIR"] = $data
    $psi.EnvironmentVariables["LEDGE_GRAB_LOG"] = (Join-Path $data "preview-launch.log")
    foreach ($k in $envs.Keys) { $psi.EnvironmentVariables[$k] = $envs[$k] }
    return [Diagnostics.Process]::Start($psi)
}

function Dialog($p) { ([Drv]::Find([uint32]$p.Id, "#32770", $Title))[0] }
function Ok-Dialog($h) {
    [void][Drv]::PostMessage($h, 0x111, [IntPtr]1, [IntPtr]0)
    Start-Sleep -Milliseconds 600
    if ([Drv]::IsWindow($h)) { Log "dialog still open after OK; closing it"; [void][Drv]::PostMessage($h, 0x10, [IntPtr]0, [IntPtr]0) }
}

function Start-Preview([string]$data) {
    Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
    $p = Start-Exe $data @{ LEDGE_GRAB_SCROLL_PDF_PREVIEW = "1" }
    $d = Wait-Until { Dialog $p } 10000 "preview dialog"
    $text = [Drv]::DialogText($d)
    return @{ P = $p; Dialog = $d; Text = $text; Data = $data }
}

function Sensor($p) { ([Drv]::Find([uint32]$p.Id, "LedgeGrabNotch", "Ledge Grab sensor"))[0] }
function Preview-Log($data) { $f = Join-Path $data "preview-launch.log"; if (Test-Path $f) { Get-Content $f -Raw } else { "" } }

function Scenario-StartupClean {
    $pv = Start-Preview (Join-Path $Out "data-startup")
    [Drv]::Capture(0, 0, 1400, 900, (Join-Path $Out "10-preview-ready.png"))
    Ok-Dialog $pv.Dialog
    Start-Sleep -Milliseconds 800
    $alive = -not $pv.P.HasExited
    Result "preview starts with no other Ledge Grab: says ready, ledge stays up" ($pv.Text -match "Preview is ready" -and $alive -and (Sensor $pv.P)) ("dialog '" + $pv.Text.Trim() + "', running=$alive")
    $pv.P.Kill()
}

function Scenario-StartupWhileRunning {
    $regular = Start-Exe (Join-Path $Out "data-regular") @{}
    Wait-Until { Sensor $regular } 8000 "regular instance" | Out-Null
    Start-Sleep -Milliseconds 500
    $pv = Start-Preview (Join-Path $Out "data-startup2")
    [Drv]::Capture(0, 0, 1400, 900, (Join-Path $Out "11-preview-already-running.png"))
    Ok-Dialog $pv.Dialog
    $exited = $pv.P.WaitForExit(4000)
    $code = if ($exited) { $pv.P.ExitCode } else { "running" }
    Result "preview while the app is running: explains what to do and exits" ($pv.Text -match "already running" -and $pv.Text -match "Quit" -and $exited -and $code -eq 2) ("dialog '" + $pv.Text.Trim() + "', exit=$code")
    $log = Preview-Log $pv.Data
    Result "launch log records the stop" ($log -match "Launch stopped at Ledge Grab is already running") ($log.Trim() -replace "`r?`n", " / ")
    $regular.Kill()
}

function Start-Fixture([string]$file, [string]$titlePrefix, [int]$x = 160, [int]$y = 10, [string]$query = "") {
    $profile = Join-Path $env:TEMP ("lg-edge-" + [guid]::NewGuid().ToString("N"))
    $url = "file:///" + ((Join-Path $PSScriptRoot $file) -replace "\\", "/") + $query
    $edge = "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
    Start-Process $edge -ArgumentList "--user-data-dir=$profile", "--inprivate", "--disable-sync", "--no-first-run", "--no-default-browser-check", "--new-window", "--force-renderer-accessibility", "--window-position=$x,$y", "--window-size=1080,960", $url | Out-Null
    $h = Wait-Until { ([Drv]::Find(0, $null, $titlePrefix))[0] } 15000 "fixture window"
    Start-Sleep -Milliseconds 1400
    return $h
}

function UIA-Find($h, [string]$name) {
    $root = [Windows.Automation.AutomationElement]::FromHandle($h)
    $cond = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::NameProperty), $name
    try { Wait-Until { $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $cond) } 15000 "UIA '$name'" }
    catch {
        $names = $root.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition) |
            ForEach-Object { $_.Current.Name } | Where-Object { $_ } | Select-Object -First 25
        Log ("UIA names under the window: " + ($names -join " | "))
        throw
    }
}

# Select the pane (inside its border, left of the scrollbar), and leave the mouse there.
function Select-Pane($sensor, $pane) {
    $r = $pane.Current.BoundingRectangle
    [void][Drv]::PostMessage($sensor, $RUN, [IntPtr]$SCROLL_PDF, [IntPtr]0)
    Wait-Until { ([Drv]::Find(0, "LedgeGrabOverlay", $null))[0] } 5000 "picker overlay" | Out-Null
    Start-Sleep -Milliseconds 500
    $l = [int]$r.Left + 4; $t = [int]$r.Top + 4; $rr = [int]$r.Right - 24; $b = [int]$r.Bottom - 4
    [Drv]::Drag($l, $t, $rr, $b, 20)
    return @($l, $t, $rr, $b)
}

function Wait-Pdf($data, [int]$ms = 95000) {
    try {
        Wait-Until { $log = Preview-Log $data; if ($log -match "Scroll PDF saved|Scroll PDF: |Scroll PDF did not start") { $log } } $ms "Scroll PDF result"
    } catch { Preview-Log $data }
}

function Pdfs($data) { @(Get-ChildItem -Recurse (Join-Path $data "shots") -Filter *.pdf -ErrorAction SilentlyContinue) }

function Verify-Pdf(
    [string]$pdfPath,
    [string]$logPath,
    [string]$prefix,
    [int]$start,
    [int]$end,
    [string]$endMarker,
    [string]$stickyMarker = "",
    [string[]]$forbid = @(),
    [int]$expectedWidth = 0
) {
    $argsList = @($Verifier, $pdfPath, "--prefix", $prefix, "--start", "$start", "--end", "$end", "--end-marker", $endMarker, "--log", $logPath)
    if ($stickyMarker) { $argsList += @("--sticky-marker", $stickyMarker) }
    foreach ($f in $forbid) { $argsList += @("--forbid", $f) }
    if ($expectedWidth -gt 0) { $argsList += @("--expected-width", "$expectedWidth") }
    $out = & python @argsList 2>&1
    return @{ Ok = ($LASTEXITCODE -eq 0); Detail = ($out -join " ") }
}

function Run-Capture(
    [string]$name,
    [string]$file,
    [scriptblock]$during = $null,
    [string]$start = "Start at message 06",
    [string]$query = "",
    [string]$titlePrefix = "Ledge Grab Scroll to PDF",
    [string]$paneName = "Test conversation",
    [int]$winX = 160,
    [int]$winY = 10,
    [bool]$defocusBeforeSelect = $false
) {
    $data = Join-Path $Out "data-$name"
    $pv = Start-Preview $data
    Ok-Dialog $pv.Dialog
    $sensor = Wait-Until { Sensor $pv.P } 5000 "preview ledge"
    $h = Start-Fixture $file $titlePrefix $winX $winY $query
    $r = [Drv]::Rect($h)
    [Drv]::Click($r.L + 160, $r.T + 140)
    Start-Sleep -Milliseconds 300
    if ($start) {
        $btn = UIA-Find $h $start
        $btn.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        Start-Sleep -Milliseconds 400
    }
    $pane = UIA-Find $h $paneName
    if ($defocusBeforeSelect) {
        [Drv]::Click(250, 1410)
        Start-Sleep -Milliseconds 250
    }
    $sel = Select-Pane $sensor $pane
    Log ("$name selection " + ($sel -join ","))
    if ($during) { & $during $h $pane }
    $log = Wait-Pdf $data
    Start-Sleep -Milliseconds 800
    $notch = [Drv]::Rect($sensor)
    [Drv]::Capture($notch.L - 40, 0, $notch.R + 40, $notch.B + 40, (Join-Path $Out "$name-ledge.png"))
    $files = Pdfs $data
    foreach ($f in $files) { Copy-Item $f.FullName (Join-Path $Out ("$name - " + $f.Name)) }
    $logCopy = Join-Path $Out "$name-launch.log"
    Copy-Item (Join-Path $data "preview-launch.log") $logCopy -ErrorAction SilentlyContinue
    [void][Drv]::PostMessage($h, $WM.CLOSE, [IntPtr]0, [IntPtr]0)
    $pv.P.Kill()
    $ended = ([regex]::Match($log, "Scroll PDF ended: [^\r\n]*")).Value
    $selWidth = $sel[2] - $sel[0]
    return @{ Log = $log; LogPath = $logCopy; Files = $files; Ended = $ended; SelWidth = $selWidth }
}

function Scenario-Fixture06 {
    $r = Run-Capture "fixture06" "scroll_pdf_fixture.html"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "MESSAGE" 6 26 "END OF TEST THREAD" "" @() $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "fixture from message 06 saves complete verified PDF" ($full.Count -eq 1 -and $r.Ended -match "NoMoreMovement" -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-NumberedMidStart {
    $r = Run-Capture "midstart" "scroll_pdf_scenarios.html" $null "Jump to row 12" "?mode=standard" "Ledge Grab Scenario - standard" "Scenario pane"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 12 36 "END OF THREAD" "" @() $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "numbered mid-start captures rows 12..36 once each in order" ($full.Count -eq 1 -and $r.Ended -match "NoMoreMovement" -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-NestedPane {
    $r = Run-Capture "nested" "scroll_pdf_scenarios.html" $null "Jump to row 10" "?mode=nested" "Ledge Grab Scenario - nested" "Scenario pane"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 10 30 "END OF INNER PANE" "" @("OUTER PAGE") $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "nested scroll pane captures only inner rows 10..30" ($full.Count -eq 1 -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-StickyHeader {
    $r = Run-Capture "sticky" "scroll_pdf_scenarios.html" $null "Jump to row 10" "?mode=sticky" "Ledge Grab Scenario - sticky" "Scenario pane"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 10 30 "END OF THREAD" "STICKY HEADER CHANNEL" @() $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "sticky header appears once with rows 10..30" ($full.Count -eq 1 -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-DelayedLoading {
    $r = Run-Capture "delayed" "scroll_pdf_scenarios.html" $null "Jump to row 08" "?mode=delayed" "Ledge Grab Scenario - delayed" "Scenario pane"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 8 28 "END OF THREAD" "" @("Loading more") $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "delayed loading retries and captures rows 08..28" ($full.Count -eq 1 -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-BlinkingElement {
    $r = Run-Capture "blinking" "scroll_pdf_scenarios.html" $null "Jump to row 10" "?mode=blinking" "Ledge Grab Scenario - blinking" "Scenario pane"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 10 30 "END OF THREAD" "" @() $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "blinking caret and dot do not cause UnstableFrame" ($full.Count -eq 1 -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-AlreadyAtBottom {
    $r = Run-Capture "bottom" "scroll_pdf_scenarios.html" $null "Jump to bottom" "?mode=bottom" "Ledge Grab Scenario - bottom" "Scenario pane"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 23 26 "END OF THREAD" "" @() $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "already-at-bottom start saves complete PDF (AlreadyAtBottom)" ($full.Count -eq 1 -and $r.Ended -match "AlreadyAtBottom" -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-NonScrollable {
    $r = Run-Capture "nonscrollable" "scroll_pdf_scenarios.html" $null $null "?mode=nonscrollable" "Ledge Grab Scenario - nonscrollable" "Scenario pane"
    Result "non-scrollable pane reports error and saves no PDF" ($r.Files.Count -eq 0 -and $r.Log -match "Pane did not scroll" -and $r.Ended -match "NoMovementFromStart") ("$($r.Ended); files=$($r.Files.Count)")
}

function Scenario-LeftMonitor {
    $left = [Windows.Forms.Screen]::AllScreens | Where-Object { $_.Bounds.X -lt 0 } | Select-Object -First 1
    if (-not $left) {
        Result "left-monitor unfocused window" $true "SKIPPED (no negative-X secondary monitor attached)"
        return
    }
    $x = $left.Bounds.X + 80
    $y = $left.Bounds.Y + 40
    $r = Run-Capture "leftmon" "scroll_pdf_scenarios.html" $null "Jump to row 12" "?mode=standard" "Ledge Grab Scenario - standard" "Scenario pane" $x $y $true
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 12 36 "END OF THREAD" "" @() $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "left-monitor unfocused pane focuses target and captures rows 12..36 at exact scale" ($full.Count -eq 1 -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-LongChat {
    $r = Run-Capture "longchat" "scroll_pdf_scenarios.html" $null "Jump to row 20" "?mode=longchat" "Ledge Grab Scenario - longchat" "Scenario pane"
    $full = @($r.Files | Where-Object { $_.Name -notmatch "partial" })
    $v = if ($full.Count -eq 1) { Verify-Pdf $full[0].FullName $r.LogPath "ROW" 20 45 "END OF THREAD" "STICKY HEADER LONG CHAT" @("Loading older") $r.SelWidth } else { @{ Ok = $false; Detail = "no full pdf" } }
    Result "long chat with sticky header, blink, and delayed load saves rows 20..45" ($full.Count -eq 1 -and $v.Ok) ("$($r.Ended); $($v.Detail)")
}

function Scenario-Esc {
    $r = Run-Capture "esc" "scroll_pdf_fixture.html" { param($h, $pane) Start-Sleep -Milliseconds 2600; [Drv]::Tap($VK.ESC, $false); Start-Sleep -Milliseconds 30; [Drv]::Tap($VK.ESC, $true) } "Reset to top"
    $partial = @($r.Files | Where-Object { $_.Name -match "partial" })
    Result "Esc mid-run saves a PDF labelled partial" ($partial.Count -eq 1 -and $r.Ended -match "UserStopped") ("$($r.Ended); files: " + (($r.Files | ForEach-Object Name) -join ", "))
}

function Scenario-Covered {
    $r = Run-Capture "covered" "scroll_pdf_fixture.html" {
        param($h, $pane)
        Start-Sleep -Milliseconds 2200
        $b = $pane.Current.BoundingRectangle
        $c = New-Object Cover ([int]$b.Left + 60), ([int]$b.Top + 60), 220, 120
        $c.Show()
        $end = (Get-Date).AddSeconds(4)
        while ((Get-Date) -lt $end) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 30 }
        $c.Close()
    } "Reset to top"
    Result "covering the pane stops with a partial PDF, not a guess" (@($r.Files | Where-Object { $_.Name -match "partial" }).Count -eq 1 -and $r.Ended -match "PaneCovered") ("$($r.Ended); files: " + (($r.Files | ForEach-Object Name) -join ", "))
}

function Scenario-Moving {
    $r = Run-Capture "moving" "scroll_pdf_fixture.html" { param($h, $pane) Start-Sleep -Milliseconds 2200; [Drv]::MoveBy($h, 0, 70) } "Reset to top"
    $partial = @($r.Files | Where-Object { $_.Name -match "partial" })
    Result "moving the window stops with a partial PDF" ($partial.Count -eq 1 -and $r.Ended -match "TargetChanged") ("$($r.Ended); files: " + (($r.Files | ForEach-Object Name) -join ", "))
}

function Scenario-Seam {
    $r = Run-Capture "seam" "scroll_pdf_repeat.html" $null $null $null "Ledge Grab Scroll to PDF uncertain seam test" "Repeating conversation"
    Result "identical rows: uncertain seam stops and labels partial" (@($r.Files | Where-Object { $_.Name -match "partial" }).Count -eq 1 -and $r.Ended -match "NoSafeOverlap") ("$($r.Ended); files: " + (($r.Files | ForEach-Object Name) -join ", "))
}

$all = "StartupClean", "StartupWhileRunning", "Fixture06", "NumberedMidStart", "NestedPane", "StickyHeader", "DelayedLoading", "BlinkingElement", "AlreadyAtBottom", "NonScrollable", "LeftMonitor", "LongChat", "Esc", "Covered", "Moving", "Seam"
foreach ($s in $all) {
    if ($Only.Count -and $Only -notcontains $s) { continue }
    Log "== $s"
    try { & "Scenario-$s" } catch { Result $s $false ("error: " + $_.Exception.Message + " @ " + $_.InvocationInfo.ScriptLineNumber) }
    Get-Process ledge-grab -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 800
}
Stop-TestEdge
Log "== SUMMARY"
$results | ForEach-Object { Log $_ }
Set-Content -Path (Join-Path $Out "done.flag") -Value ($results -join "`n")
