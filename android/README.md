# Motion CSR for Android

An Android app (ARM64 and x86_64, Android 10 or newer) with the PC version's web launcher and optimizer
inside: the same Rust code, built for Android. It downloads the game data itself, as the PC
version does. A foreground
service runs the launcher on its port (the launcher setting, default 4444 as on Windows and Linux:
`http://127.0.0.1:4444/`); the app shows its web UI full screen, and other apps on the phone call
the same HTTP API as on the PC (see `engine/csr2-core/web/API.md`), e.g.
`POST http://127.0.0.1:4444/api/optimize` with a request, answered with the result JSON.

Package `com.nitro4csr.motioncsr`. The version is the Motion CSR version the APK is built as
(2026-12-20): `build_apk.ps1 -Version X.Y.Z` (or `X.Y.Z-nightly.N`, or `MOTION_CSR_VERSION`), as the
GitHub releases do ([RELEASING.md](../RELEASING.md)); without one it is a development build named
`dev`. The version code always increases: `100000000 + X*10^7 + Y*10^5 + Z*10^3 + N` for a nightly
(N up to 998) and `+ 999` for a release, so a release installs over the nightlies before it; a
development build uses the build time (`yyMMddHH`), which is below every versioned build: a
versioned APK installs over a development build, but not the other way round (build that one
with `-Version`). Builds before 2026-11-24 were `com.motioncsr.app`: Android treats that as another
app, so uninstall it once (its settings and history are not carried over).

An APK installs over the installed app only if both are signed with the same key: the releases
are signed with the key of `android\debug.keystore` (the GitHub secret `ANDROID_KEYSTORE_BASE64`,
RELEASING.md). Keep that file; with a new key the app has to be uninstalled first, which deletes
its data.

## Build: `build_motion_csr_android.bat`

Builds `android\MotionCSR-arm64.apk` (phones, ARM tablets) and `android\MotionCSR-x86_64.apk` (emulators, x86 Chromebooks): the same app and version, one APK per ABI (2026-12-21). The first run lists the Android tools that are missing and installs
them after asking (into `tools\android`, or into an existing Android SDK such as Android Studio's):
a JDK 17, the SDK command-line tools, platform-tools (adb), platform 34, build-tools 34.0.0 and NDK
r27c (about 1 GB to download). Then:

1. the optimizer and the launcher for Android ARM64 (phones) and x86_64 (2026-12-21: emulators,
   x86 Chromebooks) (`engine\target-android`), each into its own APK. An
   emulator's ARM translation covers only libraries loaded into an app, not the programs Motion
   CSR starts: with ARM64 programs alone, an x86_64 emulator image failed with
   `libmotioncsr.so[1]: syntax error: unexpected '('`,
2. the benchmark reference: the 19 requests of `bench_requests.jsonl` with this PC's `optimize.exe`
   and the same game data (`bench_reference_pc.jsonl`),
3. the app (`app\`: plain Java, no libraries) and the benchmark files, packed (once per ABI) and signed with
   `android\debug.keystore` (created once; keep it, a new key needs the app uninstalled first).

The launcher is built with the `builtin-http` feature: its own HTTPS client (rustls) instead of
curl, which Android does not have, for the game data, the online result cache and the update
check. `build_apk.sh` does the same on Linux (the GitHub release builds; Android SDK and NDK
installed, nothing is downloaded, the benchmark files only when `bench_reference_pc.jsonl` exists).

## Automated test: `android_test.bat`

With the phone on USB, unlocked, with USB debugging on and this PC allowed (Xiaomi: also
"Install via USB" in Developer options):

1. installs the APK,
2. starts the app with its benchmark: the 19 fixed builds (0-60, 1/4 mile, 1/2 mile, 1/4 mile speed
   trap) without the cache, compared with the PC's results bit for bit (value, tune, launch,
   controls, stages) and timed per request,
3. fetches `bench_results_phone.jsonl` and `bench_compare_phone.txt` (printed),
4. calls the phone's web API from the PC through `adb forward`: `GET /api/status` and one
   `POST /api/optimize`, compared with the PC's result for the same request.

`android_test.bat -Lanes neon16,neon32` also runs the 19 requests once per listed lane kernel (the
optimizer started over adb with `CSR2_LANES`, the app stopped meanwhile), each timed and compared
with the PC bit for bit (`bench_lanes_<kernel>.txt`).  A kernel the APK does not contain is
reported and skipped.  `-Threads 8,6` does the same per worker-thread count (`CSR2_THREADS`;
together with `-Lanes` every pair, `bench_lanes_<kernel>_t<threads>.txt`).  The app's optimizer uses NEON (`neon16`, 16 lanes as 4 x float32x4) on all
cores; ARM64 builds contain only the NEON kernels (see PERFORMANCE.md).

## On the phone

The first start asks for your CSR2 Player ID (ZID, shown in the game's settings: the game's
metadata service needs it) in a dialog that cannot be skipped and closes only once the game
metadata has been downloaded with that ID (`PlayerId.java`: the same request as the PC launcher's;
the ID is then kept in the app's settings, `motion_csr.json` in the state folder, and never shown in
the web UI). Then it starts the server (its notification has a Stop button), which downloads and
generates the game data (2026-12-20: the APK carries none; this takes a few minutes, the screen
shows the launcher's progress, keep the app open and online), and shows the web UI, full screen:
everything is controlled from it. On later starts the launcher checks for new game data first, as
on the PC (`assets.auto_update`), and works with the installed data when it is offline. Links to other sites (the **Donate** links, for example) open in the browser.
The screen stays on while the app is open; with the app in the background the server keeps running.
The light/dark mode follows the phone (the web UI's *Auto* theme). The `^` button at the top right
folds away the connection and settings rows for more screen space (**Cancel**, **Optimize** and
**Finish now** stay); `⌄` brings them back. Back (button or gesture) leaves the app like Home: it
goes to the background and opens again where it was.

**Where things are kept:** the game data in the app's own storage (an app update keeps it; the
data of an older APK that carried it is kept and updated); the user's state in `Android/media/com.nitro4csr.motioncsr/` (the launcher's `--state-dir`,
with a `.nomedia` file): launcher settings, theme file, web UI settings (`motion_csr_ui.json`, with
the run opened last), Recent runs (`history/`) and the result cache (`cache/`). An app update keeps
all of it; an update that changes the simulation code drops the cached results and with them their
history entries (they are recomputed on request), the settings stay.

**Online result cache:** as on the PC (2026-12-20), through the built-in HTTPS client, on by
default; switched on or off in the web UI's connection menu (**Online cache**).

## Updates

The app checks GitHub's releases like the PC launcher ([USAGE.md](../USAGE.md#updates)) and
downloads a newer APK of your channel in the background, checked against the release's
`SHA256SUMS.txt` (`update/` in the state folder). The channel, **Stable** or **Nightly**, is
switched in the web UI's connection menu (the chip at the top left), under **Updates**.

The downloaded update is installed when you tap **Update** (right of the logo, shown when one is
ready) or at the next start of the app (`Updater.java`): Android asks once whether Motion CSR may
install apps (Settings, then go back) and shows its update confirmation; from Android 12 on, once
Motion CSR has installed itself, later updates may install without it. Android closes the app for
the update; open it again. Settings, game data, Recent runs and the result cache stay. If the
automatic download failed, **Update** opens the APK in the browser instead.

**Launcher icon:** it follows the web UI theme. Android cannot recolour an icon, so the app has
one launcher entry per colour pair of the built-in themes (`gen_icons.py`, run by the build: every
preset of `engine/csr2-core/web/theme.default.json` in light and dark); the web UI reports its
colours to the app, which switches to the nearest entry when it goes to the background (some
launchers take a moment to show the new icon). A fresh install starts with the neutral icon (white logo on a dark
tile), which is also the app's own icon: HyperOS shows it in the server notification, whichever
entry is active.
