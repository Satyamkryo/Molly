<#
.SYNOPSIS
  Milestone 0 measurement run against the debug build.

.DESCRIPTION
  Launches src-tauri\target\debug\molly.exe with stdout/stderr redirected,
  samples the working set of the app process tree (app + WebView2 children)
  before the auto-load fires and again after the generated 1M-triangle GLB
  loads, then collects the M0_MEASURE lines the app prints for chat timing,
  offscreen render timing/peak memory and viewer FPS while it auto-orbits.

  The app's spike page auto-runs load -> chat -> offscreen render starting
  6 seconds after launch, which leaves a clean idle window for sampling.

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
    Select-String -Path $logErr -Pattern 'M0_MEASURE' -ErrorAction SilentlyContinue |
        ForEach-Object { $_.Line }
}

$proc = Start-Process -FilePath $exePath -RedirectStandardOutput $logOut `
    -RedirectStandardError $logErr -PassThru
$started = Get-Date
Write-Host "launched pid=$($proc.Id) exe=$exePath"

$idleSamples = @()
$loadedSamples = @()
$fpsValues = @()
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

        foreach ($line in (Get-MeasureLines)) {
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
}

function Median([double[]]$values) {
    if (-not $values -or $values.Count -eq 0) { return $null }
    $s = $values | Sort-Object
    $s[[int](($s.Count - 1) / 2)]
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
