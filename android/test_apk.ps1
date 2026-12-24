# Automated phone test of the APK over USB debugging (2026-11-19; android\MotionCSR-arm64.apk, or
# MotionCSR-x86_64.apk for an x86_64 device or emulator, 2026-12-21):
#  1. installs the APK (keeps the app's data when it is already installed),
#  2. starts the app with its benchmark (19 fixed builds, no cache) and waits for it,
#  3. fetches the phone's results and its bit-for-bit comparison with the PC
#     (bench_results_phone.jsonl, bench_compare_phone.txt),
#  4. calls the phone's web API from this PC (adb forward tcp:18765 -> the launcher's port on the
#     phone, default 4444): /api/status and one /api/optimize,
#     whose answer is compared with the PC's result for the same request.
#  5. optional (-Lanes neon16,neon32,...): the same requests once per lane kernel, the optimizer
#     started over adb with CSR2_LANES, timed and compared with the PC bit for bit
#     (bench_lanes_<kernel>.jsonl / .txt); a kernel the APK does not contain is reported, not run.
#     -Threads 8,6,5 does the same per worker-thread count (CSR2_THREADS; with -Lanes: every
#     pair), files bench_lanes_<kernel>_t<threads>.*.
# The phone must be unlocked, with USB debugging on and this PC allowed.
param([string]$Lanes = '', [string]$Threads = '')
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
$here = $PSScriptRoot
$root = Split-Path -Parent $here
$pkg = 'com.nitro4csr.motioncsr'
function Fail($m) { Write-Host "ERROR: $m" -ForegroundColor Red; exit 1 }
function Step($m) { Write-Host "== $m" -ForegroundColor Cyan }
# a program whose standard output goes to a file, byte for byte (no cmd.exe: Windows PowerShell
# breaks quoted paths such as "# codebase" on the way to cmd)
function RunToFile($exe, $argLine, $outFile) {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $exe
  $psi.Arguments = $argLine
  $psi.UseShellExecute = $false
  $psi.RedirectStandardOutput = $true
  $p = [System.Diagnostics.Process]::Start($psi)
  $fs = [System.IO.File]::Create($outFile)
  $p.StandardOutput.BaseStream.CopyTo($fs)
  $fs.Close()
  $p.WaitForExit()
  return $p.ExitCode
}

$adb = $null
foreach ($d in @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT, (Join-Path $env:LOCALAPPDATA 'Android\Sdk'), (Join-Path $root 'tools\android\sdk'))) {
  if ($d -and (Test-Path (Join-Path $d 'platform-tools\adb.exe'))) { $adb = Join-Path $d 'platform-tools\adb.exe'; break }
}
if (-not $adb) { $w = Get-Command adb.exe -ErrorAction SilentlyContinue; if ($w) { $adb = $w.Source } }
if (-not $adb) { Fail 'adb not found: run build_motion_csr_android.bat first (it installs platform-tools)' }
$devs = & $adb devices | Select-String "`tdevice$"
if (-not $devs) {
  & $adb devices
  Fail 'no phone: enable USB debugging (Settings > Additional settings > Developer options), connect it and allow this PC'
}
# the APK of the device's ABI
$abi = ((& $adb shell getprop ro.product.cpu.abi) -join '').Trim()
$apkName = if ($abi -eq 'x86_64') { 'MotionCSR-x86_64.apk' } else { 'MotionCSR-arm64.apk' }
$apk = Join-Path $here $apkName
if (-not (Test-Path $apk)) { Fail "android\$apkName not found: run build_motion_csr_android.bat first" }
Write-Host "phone: $((& $adb shell getprop ro.product.model) -join '') (Android $((& $adb shell getprop ro.build.version.release) -join ''))"

Step 'install'
if (((& $adb shell pm list packages com.motioncsr.app) -join '') -match 'package:com\.motioncsr\.app$') {
  Write-Host 'note: the old app com.motioncsr.app (builds before 2026-11-24) is still installed; uninstall it on the phone' -ForegroundColor Yellow
}
& $adb install -r -g $apk
if ($LASTEXITCODE -ne 0) { Fail 'adb install failed (on Xiaomi also enable "Install via USB" in Developer options)' }

Step 'benchmark on the phone'
& $adb shell am force-stop $pkg | Out-Null
& $adb shell run-as $pkg rm -f files/work/bench_done.txt files/work/bench_results.jsonl 2>$null | Out-Null
& $adb shell am start -n "$pkg/.MainActivity" --ez bench true | Out-Null
$t0 = Get-Date
$n = (Get-Content (Join-Path $here 'bench_requests.jsonl') | Where-Object { $_.Trim() }).Count
$last = -1
while ($true) {
  Start-Sleep -Seconds 5
  $done = (& $adb shell run-as $pkg cat files/work/bench_done.txt 2>$null) -join ''
  if ($done -match 'done') { break }
  $k = [int](((& $adb shell run-as $pkg sh -c "'cat files/work/bench_results.jsonl 2>/dev/null | wc -l'") -join '').Trim() -replace '\D', '0')
  if ($k -ne $last) { Write-Host ("  {0}/{1} done after {2:N0} s" -f $k, $n, ((Get-Date) - $t0).TotalSeconds); $last = $k }
  if (((Get-Date) - $t0).TotalMinutes -gt 90) { Fail 'the benchmark did not finish within 90 minutes' }
}
[void](RunToFile $adb "exec-out run-as $pkg cat files/work/bench_results.jsonl" (Join-Path $here 'bench_results_phone.jsonl'))
[void](RunToFile $adb "exec-out run-as $pkg cat files/work/bench_compare.txt" (Join-Path $here 'bench_compare_phone.txt'))
Get-Content (Join-Path $here 'bench_compare_phone.txt')

$port = 4444
for ($i = 0; $i -lt 60; $i++) {
  $log = (& $adb exec-out run-as $pkg cat files/work/launcher.log 2>$null) -join "`n"
  $m = [regex]::Matches($log, 'http://127\.0\.0\.1:(\d+)/')
  if ($m.Count) { $port = [int]$m[$m.Count - 1].Groups[1].Value; break }
  Start-Sleep -Seconds 1
}
Step "web API from this PC (adb forward tcp:18765 -> phone port $port)"
& $adb forward tcp:18765 "tcp:$port" | Out-Null
$ok = $false
for ($i = 0; $i -lt 60; $i++) {
  try { $s = Invoke-WebRequest -UseBasicParsing -TimeoutSec 3 'http://127.0.0.1:18765/api/status'; if ($s.StatusCode -eq 200) { $ok = $true; break } } catch {}
  Start-Sleep -Seconds 1
}
if (-not $ok) {
  & $adb exec-out run-as $pkg cat files/work/launcher.log
  Fail 'the phone server does not answer'
}
Write-Host 'GET /api/status: OK'
$req = (Get-Content (Join-Path $here 'bench_requests.jsonl') | Where-Object { $_.Trim() } | Select-Object -First 1)
$body = '{"request":' + $req + ',"no_cache":true,"report":false}'
$r = Invoke-WebRequest -UseBasicParsing -TimeoutSec 1800 -Method Post -ContentType 'application/json' -Body ([System.Text.Encoding]::UTF8.GetBytes($body)) 'http://127.0.0.1:18765/api/optimize'
[System.IO.File]::WriteAllText((Join-Path $here 'api_result_phone.json'), $r.Content)
$ref = Get-Content (Join-Path $here 'bench_reference_pc.jsonl') | Where-Object { $_.Trim() } | Select-Object -First 1
[System.IO.File]::WriteAllText((Join-Path $here 'api_reference_pc.json'), $ref)
$py = $null
foreach ($c in 'python', 'py', 'python3') { if (Get-Command $c -ErrorAction SilentlyContinue) { $py = $c; break } }
if ($py) {
  & $py (Join-Path $here 'compare.py') (Join-Path $here 'api_reference_pc.json') (Join-Path $here 'api_result_phone.json')
} else {
  Write-Host "POST /api/optimize answered (saved to android\api_result_phone.json); Python not found for the comparison"
}
& $adb forward --remove tcp:18765 | Out-Null

if ($Lanes -or $Threads) {
  $apkPath = ((& $adb shell pm path $pkg) -join '').Trim() -replace '^package:', ''
  $opt = (Split-Path -Parent $apkPath).Replace('\', '/') + '/lib/arm64/liboptimize.so'
  $laneList = @($Lanes -split '[,; ]+' | Where-Object { $_ }); if (-not $laneList) { $laneList = @('') }
  $thrList = @($Threads -split '[,; ]+' | Where-Object { $_ }); if (-not $thrList) { $thrList = @('') }
  foreach ($l in $laneList) {
    $env1 = if ($l) { "CSR2_LANES=$l " } else { '' }
    $info = (& $adb shell run-as $pkg sh -c "'$env1$opt --cpu-info'") -join "`n"
    $isa = [regex]::Match($info, '"isa":\s*"([^"]+)"').Groups[1].Value
    if ($l -and $isa -ne $l) {
      Write-Host "lane kernel $l is not in this APK (it runs: $isa), skipped" -ForegroundColor Yellow
      continue
    }
    foreach ($t in $thrList) {
      $env2 = if ($t) { "CSR2_THREADS=$t " } else { '' }
      $tag = $isa + $(if ($t) { "_t$t" } else { '' })
      Step "lane kernel $isa, threads $(if ($t) { $t } else { 'all' }) (the $n requests without the cache, optimizer started over adb)"
      & $adb shell am force-stop $pkg | Out-Null
      $tm = Get-Date
      & $adb shell run-as $pkg sh -c "'cd files/work && $env1$env2$opt --out data/out --meta data/metadata --no-cache --quiet --batch bench_requests.jsonl > bench_lanes.jsonl 2> bench_lanes.err'"
      $secs = ((Get-Date) - $tm).TotalSeconds
      $res = Join-Path $here "bench_lanes_$tag.jsonl"
      [void](RunToFile $adb "exec-out run-as $pkg cat files/work/bench_lanes.jsonl" $res)
      $txt = Join-Path $here "bench_lanes_$tag.txt"
      if ($py) {
        $cmp = & $py (Join-Path $here 'compare.py') (Join-Path $here 'bench_reference_pc.jsonl') $res
        $cmp = @("lane kernel $isa, threads $(if ($t) { $t } else { 'all' }), wall time {0:N1} s" -f $secs) + $cmp
        $cmp | Set-Content -Encoding UTF8 $txt
        $cmp | Select-Object -Last 3 | ForEach-Object { Write-Host "  $_" }
      } else {
        Write-Host ("  {0:N1} s (saved to android\bench_lanes_$tag.jsonl; Python not found for the comparison)" -f $secs)
      }
    }
  }
}
Write-Host 'Done. The app keeps running on the phone; stop it from its notification or the Stop server button.' -ForegroundColor Green
