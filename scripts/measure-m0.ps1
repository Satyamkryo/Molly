<#
.SYNOPSIS
  Milestone 0 measurement run against the debug build.

.DESCRIPTION
  Launches src-tauri\target\debug\molly.exe with stdout/stderr redirected,
  samples the working set of the app process tree (app + WebView2 children)
  before the auto-load fires and again after the generated 1M-triangle GLB
  loads, then collects the M0_MEASURE lines the app prints for chat timing,
  offscreen render timing/peak memory and viewer FPS while it auto-orbits.

  The app runs an explicit measurement mode when MOLLY_MEASURE=1 is in
  its environment (this script sets it for the launched process; the
  ?measure URL flag enables the same mode in dev). Starting 6 seconds
  after launch it drives inspect -> chat -> offscreen render -> the
  seeded 1M-triangle model in the viewer, leaving a clean idle window
  for sampling first. If any required measurement never arrives the
  script exits with an error instead of printing empty results.

.EXAMPLE
  pwsh -File scripts/measure-m0.ps1
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\src-tauri\target\debug\molly.exe'),
    [int]$TimeoutSeconds = 180
)

$ErrorActionPreference = 'Stop'
$exePath = (Resolve-Path $Exe).Path
$logOut = Join-Path $env:TEMP 'molly-m0-stdout.log'
$logErr = Join-Path $env:TEMP 'molly-m0-stderr.log'
Remove-Item $logOut, $logErr -ErrorAction SilentlyContinue

function Get-TreeMemory {
    param([int]$RootPid)
    $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId
    $byParent = @{}
    foreach ($p in $all) {
        if (-not $byParent.ContainsKey([int]$p.ParentProcessId)) {
            $byParent[[int]$p.ParentProcessId] = @()
        }
        $byParent[[int]$p.ParentProcessId] += [int]$p.ProcessId
    }
    $ids = [System.Collections.Generic.List[int]]::new()
    $queue = [System.Collections.Generic.Queue[int]]::new()
    $queue.Enqueue($RootPid)
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        $ids.Add($id)
        if ($byParent.ContainsKey($id)) {
            foreach ($child in $byParent[$id]) { $queue.Enqueue($child) }
        }
    }
    $ws = 0L; $priv = 0L; $count = 0
    foreach ($id in $ids) {
        $proc = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($proc) {
            $ws += $proc.WorkingSet64
            $priv += $proc.PrivateMemorySize64
            $count++
        }
    }
    [pscustomobject]@{
        Processes = $count
        WorkingSetMB = [math]::Round($ws / 1MB, 1)
        PrivateMB = [math]::Round($priv / 1MB, 1)
    }
}

function Get-MeasureLines {
    if (-not (Test-Path $logErr)) { return @() }
    $raw = Get-Content -Path $logErr -Raw -ErrorAction SilentlyContinue
    if ($null -eq $raw -or $raw -eq "") { return @() }
    $complete = $raw -match "(\r\n|\n)$"
    $lines = @(Select-String -Path $logErr -Pattern 'M0_MEASURE' -ErrorAction SilentlyContinue |
        ForEach-Object { $_.Line })
    if ($lines.Count -eq 0) { return @() }
    if (-not $complete) {
        # The trailing record has no newline yet: it may be a torn
        # write still being appended, so hold it back for the next
        # poll instead of consuming (and possibly skipping) a
        # partial record. Only the file's own last line can be
        # incomplete.
        $lastLine = @(Get-Content -Path $logErr -Tail 1 -ErrorAction SilentlyContinue)
        if ($lastLine.Count -gt 0 -and $lines[-1] -eq $lastLine[-1]) {
            if ($lines.Count -eq 1) { return @() }
            return @($lines | Select-Object -SkipLast 1)
        }
    }
    return $lines
}

$previousMeasureEnv = $env:MOLLY_MEASURE
$env:MOLLY_MEASURE = '1'
$proc = Start-Process -FilePath $exePath -RedirectStandardOutput $logOut `
    -RedirectStandardError $logErr -PassThru
$started = Get-Date
Write-Host "launched pid=$($proc.Id) exe=$exePath"

$idleSamples = @()
$loadedSamples = @()
$fpsValues = @()
# Lines already consumed from the measure log, so each poll only
# processes newly appended entries (counting every FPS line once,
# even when consecutive values are identical).
$consumedMeasureLines = 0
$chatFirst = $null; $chatTotal = $null
$renderMs = $null; $renderPeakMB = $null; $renderTris = $null
$loadedAt = $null
$deadline = $started.AddSeconds($TimeoutSeconds)

try {
    while ((Get-Date) -lt $deadline) {
        if ($proc.HasExited) { throw "app exited early with code $($proc.ExitCode)" }
        $elapsed = ((Get-Date) - $started).TotalSeconds

        if ($elapsed -ge 3 -and $elapsed -lt 5.5) {
            $idleSamples += Get-TreeMemory $proc.Id
        }

        $allMeasureLines = @(Get-MeasureLines)
        $newMeasureLines = @($allMeasureLines | Select-Object -Skip $consumedMeasureLines)
        $consumedMeasureLines = $allMeasureLines.Count
        foreach ($line in $newMeasureLines) {
            if ($line -match 'glb_loaded_triangles_rust=([0-9]+)') { $loadedTris = $Matches[1] }
            if ($line -match 'chat_first_token_ms=([0-9.]+)') { $chatFirst = [double]$Matches[1] }
            if ($line -match 'chat_total_ms=([0-9.]+)') { $chatTotal = [double]$Matches[1] }
            if ($line -match 'offscreen_render_ms=([0-9.]+)') { $renderMs = [double]$Matches[1] }
            if ($line -match 'offscreen_triangles=([0-9]+)') { $renderTris = [int]$Matches[1] }
            if ($line -match 'offscreen_peak_working_set_mb=([0-9.]+)') { $renderPeakMB = [double]$Matches[1] }
            if ($line -match 'viewer_fps=([0-9.]+)') { $fpsValues += [double]$Matches[1] }
        }

        # The loaded point is when the viewer itself reports the triangle
        # count (three.js finished parsing and uploading), not merely when
        # the Rust inspector has read the file.
        $viewerLoaded = (Get-MeasureLines) -match 'viewer_fps=[0-9.]+ triangles=1048576'
        if ($viewerLoaded -and -not $loadedAt) {
            $loadedAt = Get-Date
            Write-Host "viewer reports 1M triangles at t=$(($loadedAt - $started).TotalSeconds.ToString('0.0'))s"
            Start-Sleep -Seconds 3
            1..5 | ForEach-Object {
                $loadedSamples += Get-TreeMemory $proc.Id
                Start-Sleep -Seconds 2
            }
            Write-Host "offscreen done=$($null -ne $renderMs) chatFirst=$chatFirst fpsSamples=$($fpsValues.Count)"
        }

        # Finish once render + at least 4 FPS samples arrived; then sample FPS
        # for a few more seconds while the viewer keeps auto-orbiting.
        if ($renderMs -and $fpsValues.Count -ge 4 -and $loadedAt -and
            ((Get-Date) - $loadedAt).TotalSeconds -gt 12) {
            break
        }
        Start-Sleep -Milliseconds 500
    }
}
finally {
    if (-not $proc.HasExited) {
        & taskkill.exe /PID $proc.Id /T /F *> $null
        Write-Host "killed app tree pid=$($proc.Id)"
    }
    if ($null -eq $previousMeasureEnv) {
        Remove-Item Env:MOLLY_MEASURE -ErrorAction SilentlyContinue
    } else {
        $env:MOLLY_MEASURE = $previousMeasureEnv
    }
}

function Median([double[]]$values) {
    if (-not $values -or $values.Count -eq 0) { return $null }
    $s = $values | Sort-Object
    $s[[int](($s.Count - 1) / 2)]
}

# Required measurements must have arrived; empty results are an
# error, not a report (the app may have been built without the
# measurement mode, or a flow failed silently).
$missing = @()
if (-not $loadedTris) { $missing += 'glb_loaded_triangles_rust' }
if ($null -eq $chatFirst) { $missing += 'chat_first_token_ms' }
if ($null -eq $chatTotal) { $missing += 'chat_total_ms' }
if ($null -eq $renderMs) { $missing += 'offscreen_render_ms' }
if ($null -eq $renderPeakMB) { $missing += 'offscreen_peak_working_set_mb' }
if ($fpsValues.Count -lt 4) { $missing += "viewer_fps (only $($fpsValues.Count) sample(s))" }
if ($idleSamples.Count -eq 0) { $missing += 'idle working-set samples' }
if ($loadedSamples.Count -eq 0) { $missing += 'loaded working-set samples' }
if ($missing.Count -gt 0) {
    Write-Host ""
    Write-Host "=== Milestone 0 measurements INCOMPLETE ($exePath) ==="
    Write-Host "missing required measurements: $($missing -join ', ')"
    Write-Host "stderr log: $logErr"
    Get-MeasureLines | Select-Object -First 40 | ForEach-Object { Write-Host "  $_" }
    throw "required measurements did not arrive: $($missing -join ', ')"
}

Write-Host ""
Write-Host "=== Milestone 0 measurements ($exePath) ==="
"idle samples (before GLB load):"
$idleSamples | Format-Table -AutoSize | Out-String | Write-Host
"loaded samples (1M-triangle GLB in viewer):"
$loadedSamples | Format-Table -AutoSize | Out-String | Write-Host
Write-Host ("idle working set median MB:   {0}" -f (Median ($idleSamples | ForEach-Object WorkingSetMB)))
Write-Host ("loaded working set median MB: {0}" -f (Median ($loadedSamples | ForEach-Object WorkingSetMB)))
Write-Host ("loaded triangles (core):      {0}" -f $loadedTris)
Write-Host ("render triangles (core):      {0}" -f $renderTris)
Write-Host ("viewer FPS samples:           {0}" -f ($fpsValues -join ', '))
Write-Host ("viewer FPS median:            {0}" -f (Median $fpsValues))
Write-Host ("chat first token ms:          {0}" -f $chatFirst)
Write-Host ("chat total ms:                {0}" -f $chatTotal)
Write-Host ("offscreen render ms:          {0}" -f $renderMs)
Write-Host ("offscreen peak working set MB:{0}" -f $renderPeakMB)
Write-Host ""
Write-Host "stderr log: $logErr"
Get-MeasureLines | Select-Object -First 40 | ForEach-Object { Write-Host "  $_" }
