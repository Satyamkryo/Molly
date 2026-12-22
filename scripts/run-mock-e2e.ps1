# Dev-only end-to-end run of the real Molly window against a local
# mock stack (NOT shipped). It never touches your real Molly data:
# everything lives in a fresh temp MOLLY_HOME and export folder.
#
#   py scripts/mock_openai_server.py        chat + pictures (OpenAI-compatible mock)
#   py deploy/reference_server.py           third-party-free demo cube 3D service
#                                           (MOLLY_DEMO_CUBE=1, plumbing only)
#
# The script seeds the three connection cards into the temp store,
# launches `npm run tauri:dev` with the WebView2 DevTools port open,
# and drives one complete workflow (scripts/e2e-mock.mjs):
#   send -> brief -> reference picture (cancelled once) -> approve -> Make it ->
#   job card -> podium -> Export GLB
# then prints the measured timings.
#
# Close any running Molly window first: the app is single-instance
# and the dev server needs port 1420.
#
# Usage: pwsh -File scripts/run-mock-e2e.ps1

param(
  [int]$OpenAiPort = 18080,
  [int]$ServicePort = 18000,
  [int]$CdpPort = 9222,
  [switch]$KeepArtifacts
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

function Fail($message) {
  Write-Host "E2E setup failed: $message" -ForegroundColor Red
  exit 2
}

# Preconditions: no other Molly instance (single-instance plugin) and
# a free dev-server port.
if (Get-Process -Name molly -ErrorAction SilentlyContinue) {
  Fail "a Molly window is already open. Close it (or stop 'npm run tauri:dev') and run again."
}
$portBusy = Get-NetTCPConnection -LocalPort 1420 -State Listen -ErrorAction SilentlyContinue
if ($portBusy) { Fail "port 1420 is already in use (is another dev server running?)." }

$work = Join-Path $env:TEMP ("molly-e2e-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
$mollyHome = Join-Path $work "home"
$exportDir = Join-Path $work "exports"
New-Item -ItemType Directory -Path $mollyHome, $exportDir -Force | Out-Null
$reportPath = Join-Path $work "report.json"
$appLog = Join-Path $work "app.log"

$mockOpenAi = $null
$mock3d = $null
$appProcess = $null
$exitCode = 1

try {
  Write-Host "Work folder: $work"

  # 1. Mock OpenAI-compatible chat + pictures.
  $mockOpenAi = Start-Process -FilePath "py" `
    -ArgumentList @("scripts/mock_openai_server.py", "--port", "$OpenAiPort") `
    -PassThru -WindowStyle Hidden `
    -RedirectStandardError (Join-Path $work "mock-openai.log") `
    -RedirectStandardOutput (Join-Path $work "mock-openai.out")
  $ready = $false
  for ($i = 0; $i -lt 100; $i++) {
    try {
      $health = Invoke-RestMethod "http://127.0.0.1:$OpenAiPort/health" -TimeoutSec 2
      if ($health.ok) { $ready = $true; break }
    } catch { Start-Sleep -Milliseconds 150 }
  }
  if (-not $ready) { Fail "mock OpenAI server did not start on port $OpenAiPort" }

  # 2. Demo-cube 3D service (reference protocol server, plumbing only).
  $env:MOLLY_DEMO_CUBE = "1"
  $env:MOLLY_SERVICE_PORT = "$ServicePort"
  $mock3d = Start-Process -FilePath "py" `
    -ArgumentList @("deploy/reference_server.py") `
    -PassThru -WindowStyle Hidden `
    -RedirectStandardError (Join-Path $work "mock-3d.log") `
    -RedirectStandardOutput (Join-Path $work "mock-3d.out")
  $ready = $false
  for ($i = 0; $i -lt 100; $i++) {
    try {
      $caps = Invoke-RestMethod "http://127.0.0.1:$ServicePort/molly/v1/capabilities" -TimeoutSec 2
      if ($caps.protocol) { $ready = $true; break }
    } catch { Start-Sleep -Milliseconds 150 }
  }
  if (-not $ready) { Fail "demo 3D service did not start on port $ServicePort" }

  # 3. Seed the temp store with the three connection cards.
  $env:MOLLY_HOME = $mollyHome
  $env:MOLLY_MOCK_OPENAI_URL = "http://127.0.0.1:$OpenAiPort/v1"
  $env:MOLLY_MOCK_3D_URL = "http://127.0.0.1:$ServicePort"
  Write-Host "Seeding mock-stack profiles..."
  & cargo test --manifest-path src-tauri/Cargo.toml seed_mock_stack_profiles -- --ignored --nocapture
  if ($LASTEXITCODE -ne 0) { Fail "seeding the temp store failed" }

  # 4. Launch the real app (dev build) with the WebView2 DevTools port.
  $env:MOLLY_EXPORT_DIR = $exportDir
  $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$CdpPort"
  Write-Host "Launching the app (npm run tauri:dev)..."
  $appProcess = Start-Process -FilePath "cmd.exe" `
    -ArgumentList @("/c", "npm run tauri:dev > `"$appLog`" 2>&1") `
    -PassThru -WindowStyle Hidden

  $cdpReady = $false
  for ($i = 0; $i -lt 900; $i++) {
    try {
      $targets = Invoke-RestMethod "http://127.0.0.1:$CdpPort/json/list" -TimeoutSec 2
      if ($targets | Where-Object { $_.url -like "http://localhost:1420*" }) { $cdpReady = $true; break }
    } catch { Start-Sleep -Milliseconds 300 }
  }
  if (-not $cdpReady) {
    if (Test-Path $appLog) { Get-Content $appLog -Tail 25 }
    Fail "the app did not expose its DevTools port (see $appLog)"
  }

  # 5. Drive the workflow and measure it.
  Write-Host "Driving the workflow..."
  & node scripts/e2e-mock.mjs --cdp $CdpPort --exports $exportDir --report $reportPath
  $exitCode = $LASTEXITCODE
  if (Test-Path $reportPath) {
    Write-Host "`nTimings:"
    Get-Content $reportPath
  } else {
    Write-Host "No report written. App log tail:"
    if (Test-Path $appLog) { Get-Content $appLog -Tail 25 }
  }
} finally {
  # Stop the app (whole process tree), then the mock services.
  if ($appProcess) { & taskkill /T /F /PID $appProcess.Id 2>$null | Out-Null }
  Get-Process -Name molly -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  foreach ($p in @($mockOpenAi, $mock3d)) {
    if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  }
  Remove-Item Env:MOLLY_HOME, Env:MOLLY_EXPORT_DIR, Env:MOLLY_MOCK_OPENAI_URL, Env:MOLLY_MOCK_3D_URL, Env:MOLLY_DEMO_CUBE, Env:MOLLY_SERVICE_PORT, Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
  if ($KeepArtifacts) {
    Write-Host "Artifacts kept in $work"
  } else {
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
  }
}

exit $exitCode
