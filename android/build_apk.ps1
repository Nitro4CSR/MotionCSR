# Builds android\MotionCSR-arm64.apk and android\MotionCSR-x86_64.apk (2026-11-19; one APK per ABI
# since 2026-12-21): the web launcher and the optimizer for Android ARM64 and x86_64
# (Rust, Android NDK), the small Java app (app\) and the benchmark, signed with a local key
# (android\debug.keystore).  No Gradle: javac, d8, aapt2, zipalign and apksigner.  The APK carries no
# game data (2026-12-20): the app downloads it on its first start.
#   -Version X.Y.Z or X.Y.Z-nightly.N (or MOTION_CSR_VERSION): the version the app reports and
#   checks for updates with; without one it is a development build ("dev").
# The GitHub release builds use build_apk.sh, which does the same on Linux.
param([string]$Version = $env:MOTION_CSR_VERSION)
# Missing tools are installed once into tools\android (after asking): a JDK 17, the Android SDK
# command-line tools, platform-tools (adb), platform android-34, build-tools 34.0.0, NDK r27c.
# An existing Android SDK (ANDROID_HOME, Android Studio's %LOCALAPPDATA%\Android\Sdk) is used.
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
$here = $PSScriptRoot
$root = Split-Path -Parent $here
$tools = Join-Path $root 'tools\android'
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
# a .bat with arguments that must reach it unchanged (sdkmanager's "platforms;android-34")
function BatRun($bat, $argLine, $stdin) {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $bat
  $psi.Arguments = $argLine
  $psi.UseShellExecute = $false
  $psi.RedirectStandardInput = [bool]$stdin
  $p = [System.Diagnostics.Process]::Start($psi)
  if ($stdin) { $p.StandardInput.Write($stdin); $p.StandardInput.Close() }
  $p.WaitForExit()
  return $p.ExitCode
}
function Fail($m) { Write-Host "ERROR: $m" -ForegroundColor Red; exit 1 }
function Step($m) { Write-Host "== $m" -ForegroundColor Cyan }

# ---------- version ----------
# version code (always increasing, so a newer APK installs over an older one):
# X.Y.Z-nightly.N -> 10^8 + X*10^7 + Y*10^5 + Z*10^3 + N (N up to 998), X.Y.Z -> ... + 999, so a
# release installs over the nightlies that led to it; a development build: the build time
# (yyMMddHH, below every versioned build: a versioned APK installs over it, not the other way round)
if ($Version) {
  if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)(-nightly\.(\d+))?$') { Fail "version '$Version': use X.Y.Z or X.Y.Z-nightly.N" }
  $vx = [int]$Matches[1]; $vy = [int]$Matches[2]; $vz = [int]$Matches[3]
  if ($vx -gt 199 -or $vy -gt 99 -or $vz -gt 99) { Fail "version '$Version': at most 199.99.99" }
  $vn = if ($Matches[5]) { [math]::Min([int]$Matches[5], 998) } else { 999 }
  $versionName = $Version
  $vc = 100000000 + $vx * 10000000 + $vy * 100000 + $vz * 1000 + $vn
  $env:MOTION_CSR_VERSION = $Version
} else {
  $versionName = 'dev'
  $vc = [int](Get-Date -Format 'yyMMddHH')
  Remove-Item Env:MOTION_CSR_VERSION -ErrorAction SilentlyContinue
}

# ---------- tools ----------
function Find-Jdk {
  $c = @()
  if ($env:JAVA_HOME) { $c += $env:JAVA_HOME }
  $c += 'C:\Program Files\Android\Android Studio\jbr'
  if (Test-Path (Join-Path $tools 'jdk')) { $c += (Get-ChildItem (Join-Path $tools 'jdk') -Directory | ForEach-Object FullName) }
  foreach ($d in $c) {
    # the JDK's "release" file: JAVA_VERSION="17.0.13"
    $release = Join-Path $d 'release'
    if ((Test-Path (Join-Path $d 'bin\javac.exe')) -and (Test-Path $release)) {
      $v = Get-Content $release | Where-Object { $_ -match '^JAVA_VERSION="(\d+)' } | Select-Object -First 1
      if ($v -and ($v -match '^JAVA_VERSION="(\d+)') -and ([int]$Matches[1] -ge 17)) { return $d }
    }
  }
  return $null
}
function Find-Sdk {
  foreach ($d in @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT, (Join-Path $env:LOCALAPPDATA 'Android\Sdk'))) {
    if ($d -and (Test-Path $d)) { return $d }
  }
  return (Join-Path $tools 'sdk')
}
function Newest($dir, $test) {
  if (-not (Test-Path $dir)) { return $null }
  $hits = Get-ChildItem $dir -Directory | Where-Object { Test-Path (Join-Path $_.FullName $test) } |
    Sort-Object {
      $n = $_.Name -replace '^android-', '' -replace '[^0-9.].*$', ''
      if ($n -notmatch '\.') { $n += '.0' }
      try { [version]$n } catch { [version]'0.0' }
    } -Descending
  if ($hits) { return $hits[0].FullName }
  return $null
}
function Download($url, $file) {
  Write-Host "downloading $url"
  & curl.exe -fL --retry 3 -o $file $url
  if ($LASTEXITCODE -ne 0) { Fail "download failed: $url" }
}

$jdk = Find-Jdk
$sdk = Find-Sdk
$sdkmanager = $null
if (Test-Path (Join-Path $sdk 'cmdline-tools')) {
  $ct = Newest (Join-Path $sdk 'cmdline-tools') 'bin\sdkmanager.bat'
  if ($ct) { $sdkmanager = Join-Path $ct 'bin\sdkmanager.bat' }
}
$ndkClang = 'toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android29-clang.cmd'
$ndk = Newest (Join-Path $sdk 'ndk') $ndkClang
if (-not $ndk -and $env:ANDROID_NDK_HOME -and (Test-Path (Join-Path $env:ANDROID_NDK_HOME $ndkClang))) { $ndk = $env:ANDROID_NDK_HOME }
$bt = Newest (Join-Path $sdk 'build-tools') 'apksigner.bat'
$platform = $null
$pdir = Newest (Join-Path $sdk 'platforms') 'android.jar'
if ($pdir -and ([int]((Split-Path $pdir -Leaf) -replace '\D', '') -ge 34)) { $platform = $pdir }
$adb = Join-Path $sdk 'platform-tools\adb.exe'

$missing = @()
if (-not $jdk) { $missing += 'JDK 17 (Eclipse Temurin, ~190 MB)' }
if (-not $sdkmanager) { $missing += 'Android SDK command-line tools (~150 MB)' }
$pkgs = @()
if (-not (Test-Path $adb)) { $pkgs += 'platform-tools'; $missing += 'platform-tools / adb (~10 MB)' }
if (-not $platform) { $pkgs += 'platforms;android-34'; $missing += 'Android platform 34 (~60 MB)' }
if (-not $bt) { $pkgs += 'build-tools;34.0.0'; $missing += 'build-tools 34.0.0 (~60 MB)' }
if (-not $ndk) { $pkgs += 'ndk;27.2.12479018'; $missing += 'Android NDK r27c (~650 MB download, ~2.5 GB on disk)' }
if ($missing.Count) {
  Write-Host "The Android build needs (installed once, SDK folder: $sdk):"
  $missing | ForEach-Object { Write-Host "  - $_" }
  $a = Read-Host 'Download and install them now? (y/n)'
  if ($a -ne 'y') { Fail 'cancelled' }
  New-Item -ItemType Directory -Force $tools, $sdk | Out-Null
  if (-not $jdk) {
    Step 'JDK 17'
    $zip = Join-Path $tools 'jdk17.zip'
    Download 'https://api.adoptium.net/v3/binary/latest/17/ga/windows/x64/jdk/hotspot/normal/eclipse' $zip
    New-Item -ItemType Directory -Force (Join-Path $tools 'jdk') | Out-Null
    & tar.exe -xf $zip -C (Join-Path $tools 'jdk')
    if ($LASTEXITCODE -ne 0) { Fail 'JDK unpack failed' }
    Remove-Item -Force $zip   # unpacked: the download is not kept
    $jdk = Find-Jdk
    if (-not $jdk) { Fail 'JDK not usable after install' }
  }
  $env:JAVA_HOME = $jdk
  $env:Path = "$jdk\bin;$env:Path"
  if (-not $sdkmanager) {
    Step 'Android SDK command-line tools'
    $zip = Join-Path $tools 'cmdline-tools.zip'
    Download 'https://dl.google.com/android/repository/commandlinetools-win-11076708_latest.zip' $zip
    $tmp = Join-Path $tools 'cmdline-tmp'
    New-Item -ItemType Directory -Force $tmp | Out-Null
    & tar.exe -xf $zip -C $tmp
    if ($LASTEXITCODE -ne 0) { Fail 'command-line tools unpack failed' }
    New-Item -ItemType Directory -Force (Join-Path $sdk 'cmdline-tools') | Out-Null
    Move-Item (Join-Path $tmp 'cmdline-tools') (Join-Path $sdk 'cmdline-tools\latest')
    Remove-Item -Force $zip; Remove-Item -Recurse -Force $tmp
    $sdkmanager = Join-Path $sdk 'cmdline-tools\latest\bin\sdkmanager.bat'
  }
  if ($pkgs.Count) {
    Step ('sdkmanager: ' + ($pkgs -join ', '))
    [void](BatRun $sdkmanager "--sdk_root=`"$sdk`" --licenses" ("y`n" * 40))
    $list = ($pkgs | ForEach-Object { "`"$_`"" }) -join ' '
    if ((BatRun $sdkmanager "--sdk_root=`"$sdk`" $list" $null) -ne 0) { Fail 'sdkmanager failed' }
  }
  $ndk = Newest (Join-Path $sdk 'ndk') $ndkClang
  $bt = Newest (Join-Path $sdk 'build-tools') 'apksigner.bat'
  $platform = Newest (Join-Path $sdk 'platforms') 'android.jar'
  if (-not ($ndk -and $bt -and $platform -and (Test-Path $adb))) { Fail 'the Android tools are still incomplete' }
}
$env:JAVA_HOME = $jdk
$env:Path = "$jdk\bin;$env:Path"
$androidJar = Join-Path $platform 'android.jar'
Write-Host "JDK $jdk"
Write-Host "SDK $sdk (build-tools $(Split-Path $bt -Leaf), $(Split-Path $platform -Leaf), NDK $(Split-Path $ndk -Leaf))"

# ---------- native programs ----------
# ARM64 (phones) and x86_64 (2026-12-21: emulators and x86 Chromebooks; an emulator's ARM translation
# covers libraries loaded into an app, not the programs the app starts): Android installs the
# programs of the device's own ABI (lib/<abi>/)
$abis = @(@{ abi = 'arm64-v8a'; target = 'aarch64-linux-android' }, @{ abi = 'x86_64'; target = 'x86_64-linux-android' })
$ndkbin = Join-Path $ndk 'toolchains\llvm\prebuilt\windows-x86_64\bin'
$env:CARGO_TARGET_DIR = Join-Path $root 'engine\target-android'
foreach ($a in $abis) {
  $t = $a.target
  Step "Rust: optimizer and web launcher for Android $($a.abi)"
  & rustup target add $t | Out-Null
  if ($LASTEXITCODE -ne 0) { Fail "rustup target add $t failed" }
  $clang = Join-Path $ndkbin "${t}29-clang.cmd"
  $u = $t.ToUpper() -replace '-', '_'
  $l = $t -replace '-', '_'
  Set-Item "Env:CARGO_TARGET_${u}_LINKER" $clang
  Set-Item "Env:CC_$l" $clang
  Set-Item "Env:CXX_$l" ($clang -replace 'clang\.cmd$', 'clang++.cmd')
  Set-Item "Env:AR_$l" (Join-Path $ndkbin 'llvm-ar.exe')
  Push-Location (Join-Path $root 'engine')
  # builtin-http: HTTPS in the launcher itself (Android has no curl) for the game data, the online
  # cache and the update check
  & cargo build --release --locked -p csr2-core --features builtin-http --bin csr2-optimize --bin motion-csr --target $t
  $code = $LASTEXITCODE
  Pop-Location
  if ($code -ne 0) { Fail "Rust build failed ($t)" }
  $a.rel = Join-Path $env:CARGO_TARGET_DIR "$t\release"
}
# the ARM64 programs (android_test.bat, test_apk.ps1)
$rel = $abis[0].rel

# ---------- benchmark reference (the PC's results with the same data) ----------
Step 'benchmark reference on this PC'
$pcopt = Join-Path $root 'optimize.exe'
if (Test-Path $pcopt) {
  [void](RunToFile $pcopt "--no-cache --quiet --batch `"$here\bench_requests.jsonl`"" (Join-Path $here 'bench_reference_pc.jsonl'))
} else { Write-Host 'optimize.exe not found: the previous bench_reference_pc.jsonl is used' }

# ---------- APK ----------
$build = Join-Path $here 'build'
if (Test-Path $build) { Remove-Item -Recurse -Force $build }
$assets = Join-Path $build 'assets'
$classes = Join-Path $build 'classes'
$dex = Join-Path $build 'dex'
New-Item -ItemType Directory -Force $assets, $classes, $dex | Out-Null

Step 'benchmark files'
Copy-Item (Join-Path $here 'bench_requests.jsonl'), (Join-Path $here 'bench_reference_pc.jsonl') $assets

Step 'launcher icons (one per theme colour pair, gen_icons.py)'
$py = $null
foreach ($c in 'python', 'py', 'python3') { if (Get-Command $c -ErrorAction SilentlyContinue) { $py = $c; break } }
if ($py) {
  & $py (Join-Path $here 'gen_icons.py')
  if ($LASTEXITCODE -ne 0) { Write-Host 'gen_icons.py did not run: the icons of its last run are used' -ForegroundColor Yellow }
} else { Write-Host 'Python not found: the icons of the last gen_icons.py run are used' }
Copy-Item (Join-Path $here 'app\icons.json') $assets

Step 'Java'
$src = Get-ChildItem (Join-Path $here 'app\src') -Recurse -Filter *.java | ForEach-Object FullName
& (Join-Path $jdk 'bin\javac.exe') -encoding UTF-8 -source 11 -target 11 -Xlint:-options -classpath $androidJar -d $classes $src
if ($LASTEXITCODE -ne 0) { Fail 'javac failed' }
$cls = Get-ChildItem $classes -Recurse -Filter *.class | ForEach-Object FullName
& (Join-Path $bt 'd8.bat') --release --min-api 29 --lib $androidJar --output $dex $cls
if ($LASTEXITCODE -ne 0) { Fail 'd8 failed' }

Step 'package and sign'
$base = Join-Path $build 'base.apk'
$res = Join-Path $build 'res.zip'
& (Join-Path $bt 'aapt2.exe') compile --dir (Join-Path $here 'app\res') -o $res
if ($LASTEXITCODE -ne 0) { Fail 'aapt2 compile failed (app\res)' }
$ks = Join-Path $here 'debug.keystore'
if (-not (Test-Path $ks)) {
  & (Join-Path $jdk 'bin\keytool.exe') -genkeypair -keystore $ks -storepass android -keypass android -alias motioncsr -keyalg RSA -keysize 2048 -validity 10000 -dname 'CN=Motion CSR'
  if ($LASTEXITCODE -ne 0) { Fail 'keytool failed' }
}
$appId = ([xml](Get-Content -Raw (Join-Path $here 'app\AndroidManifest.xml'))).manifest.package
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
# one APK per ABI (2026-12-21): the same app and version, each with its own programs
foreach ($a in $abis) {
  $name = if ($a.abi -eq 'arm64-v8a') { 'arm64' } else { $a.abi }
  & (Join-Path $bt 'aapt2.exe') link -o $base -I $androidJar --manifest (Join-Path $here 'app\AndroidManifest.xml') -A $assets --min-sdk-version 29 --target-sdk-version 34 --version-code $vc --version-name $versionName --debug-mode $res
  if ($LASTEXITCODE -ne 0) { Fail 'aapt2 link failed' }
  $z = [System.IO.Compression.ZipFile]::Open($base, 'Update')
  [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z, (Join-Path $dex 'classes.dex'), 'classes.dex')
  [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z, (Join-Path $a.rel 'motion-csr'), "lib/$($a.abi)/libmotioncsr.so")
  [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z, (Join-Path $a.rel 'csr2-optimize'), "lib/$($a.abi)/liboptimize.so")
  $z.Dispose()
  $aligned = Join-Path $build 'aligned.apk'
  & (Join-Path $bt 'zipalign.exe') -p -f 4 $base $aligned
  if ($LASTEXITCODE -ne 0) { Fail 'zipalign failed' }
  $apk = Join-Path $here "MotionCSR-$name.apk"
  & (Join-Path $bt 'apksigner.bat') sign --ks $ks --ks-pass pass:android --key-pass pass:android --out $apk $aligned
  if ($LASTEXITCODE -ne 0) { Fail 'apksigner failed' }
  & (Join-Path $bt 'apksigner.bat') verify $apk
  if ($LASTEXITCODE -ne 0) { Fail 'the signed APK does not verify' }
  $mb = [math]::Round((Get-Item $apk).Length / 1MB, 1)
  Write-Host "Done: $apk ($mb MB, $appId $versionName, $($a.abi))" -ForegroundColor Green
}
# the single APK of builds before 2026-12-21
Remove-Item (Join-Path $here 'MotionCSR.apk'), (Join-Path $here 'MotionCSR.apk.idsig') -ErrorAction SilentlyContinue
Write-Host 'MotionCSR-arm64.apk is for phones and ARM tablets, MotionCSR-x86_64.apk for emulators and x86 Chromebooks.'
Write-Host 'Install and test it with android_test.bat (USB debugging on), or copy it to the device and open it.'
