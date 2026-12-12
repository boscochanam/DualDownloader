# Real-Steam end-to-end test for Steam boost. Needs Windows + admin (GitHub's windows runners are).
#  1. proxy up -> guard adds hosts entry -> lancache.steamcontent.com resolves to 127.0.0.1
#  2. steamcmd downloads app 1007 (Steamworks redist, anonymous) THROUGH the proxy
#  3. proxy killed (crash) -> guard removes the entry -> hosts file byte-identical to before
param([string]$Bin = "target\release\examples\steam_e2e.exe", [string]$Work = "$env:RUNNER_TEMP\steam-e2e")
$ErrorActionPreference = "Stop"
$hosts = Join-Path $env:SystemRoot "System32\drivers\etc\hosts"
$port = 80
$token = [guid]::NewGuid().ToString("N")
New-Item -ItemType Directory -Force $Work | Out-Null
$summary = @()
function Step($ok, $msg) { $script:summary += "| $(if ($ok) {'✅'} else {'❌'}) | $msg |"; Write-Host "$(if ($ok) {'PASS'} else {'FAIL'}) $msg"; if (-not $ok) { throw $msg } }
function Health { try { (Invoke-WebRequest "http://127.0.0.1:$port/__dualdl/health" -UseBasicParsing -TimeoutSec 2).Content -eq $token } catch { $false } }
function Lancache { try { ([System.Net.Dns]::GetHostAddresses("lancache.steamcontent.com") | ForEach-Object { $_.ToString() }) } catch { @() } }
function HasEntry { Select-String -Path $hosts -Pattern "dualdl-steam-boost" -SimpleMatch -Quiet }

$beforeHash = (Get-FileHash $hosts).Hash
$proxy = $null; $guard = $null
try {
  # steamcmd, self-updated before anything is redirected
  $sc = Join-Path $Work "steamcmd\steamcmd.exe"
  if (-not (Test-Path $sc)) {
    Invoke-WebRequest https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip -OutFile "$Work\steamcmd.zip" -UseBasicParsing
    Expand-Archive "$Work\steamcmd.zip" -DestinationPath "$Work\steamcmd" -Force
  }
  & $sc +quit | Out-Null

  # Port 80 must be free: Steam only talks to a lancache on :80. Runner images can hold it via http.sys/IIS.
  Get-NetTCPConnection -LocalPort 80 -State Listen -ErrorAction SilentlyContinue | ForEach-Object {
    Write-Host "port 80 held by pid $($_.OwningProcess) ($((Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue).Name)) on $($_.LocalAddress)" }
  netsh http show servicestate view=requestq | Select-String -Pattern "Registered URLs|HTTP://|Process IDs|^\s+\d+$" | ForEach-Object { Write-Host "  $_" }
  foreach ($svc in 'W3SVC', 'WAS', 'IISADMIN', 'WMSVC', 'ReportServer', 'PeerDistSvc') {
    $s = Get-Service $svc -ErrorAction SilentlyContinue
    if ($s -and $s.Status -eq 'Running') { Stop-Service $svc -Force -ErrorAction SilentlyContinue; Write-Host "stopped $svc to free port 80" } }

  $proxy = Start-Process $Bin -ArgumentList "proxy $port $token" -PassThru -NoNewWindow -RedirectStandardError "$Work\proxy.log"
  for ($i = 0; $i -lt 50 -and -not (Health); $i++) { Start-Sleep -Milliseconds 200 }
  if (-not (Health)) { Get-Content "$Work\proxy.log" -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "proxy: $_" } }
  Step (Health) "proxy answers its health check on 127.0.0.1:$port"

  $guard = Start-Process $Bin -ArgumentList "guard $port $token" -PassThru -NoNewWindow -RedirectStandardError "$Work\guard.log"
  for ($i = 0; $i -lt 50 -and -not (HasEntry); $i++) { Start-Sleep -Milliseconds 200 }
  Step (HasEntry) "guard added exactly the marked hosts entry"
  Step ((Lancache) -contains "127.0.0.1") "lancache.steamcontent.com resolves to the proxy"

  $out = & $sc +force_install_dir "$Work\app" +login anonymous +app_update 1007 validate +quit 2>&1 | Out-String
  $out | Set-Content "$Work\steamcmd.log"
  Step ($out -match "Success! App '1007' fully installed") "steamcmd installed app 1007 through the proxy"

  $stats = (Invoke-WebRequest "http://127.0.0.1:$port/__dualdl/stats" -UseBasicParsing).Content | ConvertFrom-Json
  Step ($stats.requests -ge 5 -and $stats.bytes -ge 100000) "proxy relayed Steam traffic ($($stats.requests) requests, $([math]::Round($stats.bytes/1MB,1)) MB, $($stats.errors) errors)"

  Stop-Process -Id $proxy.Id -Force   # simulate DualDL crashing mid-session
  $t = [Diagnostics.Stopwatch]::StartNew()
  while (-not $guard.HasExited -and $t.Elapsed.TotalSeconds -lt 15) { Start-Sleep -Milliseconds 200 }
  Step ($guard.HasExited) "guard noticed the dead proxy and exited ($([int]$t.Elapsed.TotalSeconds) s)"
  Step (-not (HasEntry)) "hosts entry removed after crash"
  Step ((Get-FileHash $hosts).Hash -eq $beforeHash) "hosts file byte-identical to before the test"
  Step (-not ((Lancache) -contains "127.0.0.1")) "Steam no longer pointed at the dead proxy"
}
finally {
  if ($proxy -and -not $proxy.HasExited) { Stop-Process -Id $proxy.Id -Force -ErrorAction SilentlyContinue }
  if ($guard -and -not $guard.HasExited) { Stop-Process -Id $guard.Id -Force -ErrorAction SilentlyContinue }
  if (HasEntry) { & $Bin clean }
  if ($env:GITHUB_STEP_SUMMARY) { (@("### Steam boost end-to-end", "", "| | Check |", "|---|---|") + $summary) -join "`n" | Add-Content $env:GITHUB_STEP_SUMMARY }
}
