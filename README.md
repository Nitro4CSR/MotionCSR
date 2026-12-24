<div align="center">

<img src="docs/app-icon.svg" alt="Motion CSR app icon" width="180" height="180">

# Motion CSR

**A fast, exact CSR2 drag race optimizer with a browser interface.**

Pick a car and a goal, and Motion CSR finds the build, the tune, the launch and the full shift pattern for the best time the game's own physics allow.

<p>
  <a href="https://github.com/Nitro4CSR/MotionCSR/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/Nitro4CSR/MotionCSR?sort=semver&label=release"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/releases"><img alt="Latest build including nightly" src="https://img.shields.io/github/v/release/Nitro4CSR/MotionCSR?include_prereleases&sort=date&label=latest%20build"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/Nitro4CSR/MotionCSR/total?label=downloads"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/releases/latest"><img alt="Release date" src="https://img.shields.io/github/release-date/Nitro4CSR/MotionCSR?label=released"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/commits/main"><img alt="Commits since the latest release" src="https://img.shields.io/github/commits-since/Nitro4CSR/MotionCSR/latest?label=commits%20since%20release"></a>
  <br>
  <a href="https://github.com/Nitro4CSR/MotionCSR/actions/workflows/build.yml"><img alt="Build" src="https://img.shields.io/github/actions/workflow/status/Nitro4CSR/MotionCSR/build.yml?branch=main&label=build"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/actions/workflows/nightly.yml"><img alt="Nightly build" src="https://img.shields.io/github/actions/workflow/status/Nitro4CSR/MotionCSR/nightly.yml?branch=main&label=nightly"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/actions/workflows/game-versions.yml"><img alt="Game version check" src="https://img.shields.io/github/actions/workflow/status/Nitro4CSR/MotionCSR/game-versions.yml?branch=main&label=game%20version%20check"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/commits/main"><img alt="Last commit" src="https://img.shields.io/github/last-commit/Nitro4CSR/MotionCSR"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/issues"><img alt="Open issues" src="https://img.shields.io/github/issues/Nitro4CSR/MotionCSR"></a>
  <br>
  <a href="https://github.com/Nitro4CSR/MotionCSR/blob/game-versions/game_versions.json"><img alt="CSR2 version on Google Play" src="https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fraw.githubusercontent.com%2FNitro4CSR%2FMotionCSR%2Fgame-versions%2Fgame_versions.json&query=%24.play.version&label=CSR2%20on%20Google%20Play&color=3fb950&logo=googleplay&logoColor=white"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/blob/game-versions/game_versions.json"><img alt="Cars in the current game data" src="https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fraw.githubusercontent.com%2FNitro4CSR%2FMotionCSR%2Fgame-versions%2Fgame_versions.json&query=%24.cars.count&label=cars&color=3fb950"></a>
  <img alt="Searches in the online result cache" src="https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fmotion-csr-cache.nitro4csr.workers.dev%2Fv1%2Fstats&query=%24.searches&label=online%20cache&suffix=%20results&color=8250df">
  <br>
  <img alt="Platforms: Windows, Linux, macOS, Android" src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS%20%7C%20Android-0078d4">
  <img alt="CPU: x64 and arm64" src="https://img.shields.io/badge/CPU-x64%20%7C%20arm64-555">
  <img alt="Built with Rust" src="https://img.shields.io/badge/built%20with-Rust-dea584?logo=rust&logoColor=white">
  <a href="LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/badge/license-GPL--3.0-blue"></a>
  <a href="https://github.com/Nitro4CSR/MotionCSR/stargazers"><img alt="GitHub stars" src="https://img.shields.io/github/stars/Nitro4CSR/MotionCSR?style=flat&logo=github"></a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/nitro-pink-dark-2026-12-23d.webp">
  <img alt="Motion CSR showing an optimized half mile for the Koenigsegg CC850" src="docs/screenshots/nitro-pink-light-2026-12-23d.webp">
</picture>

<sub>The screenshots follow your GitHub theme: switch GitHub between light and dark to see both.</sub>

</div>

## What it does

- **Exact race simulation.** A native Rust reimplementation of the game's race physics, bit-identical to the game, at the game's real 30 FPS input timing (60 FPS legacy model too).
- **Full optimization.** Upgrade stages and fusion parts, final drive, nitrous and tyre tune, launch RPM and timing, every gear change and the nitrous moment, searched together instead of one at a time.
- **Proven results.** Each result says how it was found; where the search is exhaustive, the tune is marked proven optimal.
- **Your car as it is.** Crate or shop cars, Elite Custom (E.C.) levels, rarity and super rarity, fusion slots you have already filled or locked, auto or manual launch, casual or competitive races, and track conditions.
- **Always current.** Game data (cars, names, pricing, tuning and fusion data) updates itself from the game's own sources, with the previous release kept as a fallback. Cars whose data is still incomplete are marked as such.
- **Instant repeats.** Results are cached, and cars that race identically share them.
- **Use it anywhere.** Windows, Linux, macOS (Intel and Apple Silicon) and Android, all from the same Rust engine. Open the interface on your phone over your home network, or script it through the built-in HTTP API.

> [!IMPORTANT]
> **Optimization time depends on your CPU.** The search runs entirely on the processor (all the cores it may use, no graphics card), so the same run takes longer on fewer or slower cores. On an 8-core desktop (16 threads) a full build search takes from about 15 seconds to a few minutes, depending on the car and the goal; with 4 threads the same searches take about two to two and a half times as long, and phones and older laptops take longer still. The hardware never changes the result: every computer, at any thread count, finds the same result to the last bit. Results that are already cached, yours or those shared through the online cache, come back at once.

## Download

Get the file for your system from the [latest release](https://github.com/Nitro4CSR/MotionCSR/releases/latest):

| System | File | Start |
|---|---|---|
| Windows 10 / 11 | [`MotionCSR-windows-x64.zip`](https://github.com/Nitro4CSR/MotionCSR/releases/latest/download/MotionCSR-windows-x64.zip) | unpack both programs into one folder, open `MotionCSR.exe` |
| Windows on ARM | [`MotionCSR-windows-arm64.zip`](https://github.com/Nitro4CSR/MotionCSR/releases/latest/download/MotionCSR-windows-arm64.zip) | the same |
| Android 10 or newer | [`MotionCSR-android-arm64.apk`](https://github.com/Nitro4CSR/MotionCSR/releases/latest/download/MotionCSR-android-arm64.apk) | allow your browser to install apps, open the file |
| macOS (Intel, Apple Silicon) | [`MotionCSR-macos.zip`](https://github.com/Nitro4CSR/MotionCSR/releases/latest/download/MotionCSR-macos.zip) | unpack, open **Motion CSR**; the first time allow it in System Settings → Privacy & Security |
| Linux x64 | [`MotionCSR-linux-x64.tar.gz`](https://github.com/Nitro4CSR/MotionCSR/releases/latest/download/MotionCSR-linux-x64.tar.gz) | unpack, run `./MotionCSR` |
| Linux ARM64 | [`MotionCSR-linux-arm64.tar.gz`](https://github.com/Nitro4CSR/MotionCSR/releases/latest/download/MotionCSR-linux-arm64.tar.gz) | the same |

The first start downloads the game data and asks for your CSR2 Player ID, which the game's data service requires. It stays on your device and is sent only to that service. After that, the **Documentation** button explains everything.

> [!NOTE]
> The Windows programs are not signed yet, so SmartScreen or Microsoft Defender may warn about them. Download them only from this page; `SHA256SUMS.txt` in the release lets you check a file, and the full source is here.

## Themes

Twelve built-in themes, each with a light and a dark version (Auto follows your system). Try them in the web demo: the real interface with eight sample cars, where the theme and the light/dark mode sit at the top right. The demo is only a visual showcase; it does not run the optimizer, and its results are made up.

<p align="center">
  <a href="https://nitro4csr.github.io/MotionCSR-demo/"><img src="docs/web-demo.svg" alt="Try the web demo" height="52"></a>
</p>

## Source code

The optimizer, the launcher, the interface and the Android app are all in this repository. [DEVELOPMENT.md](DEVELOPMENT.md) explains how to build them, [USAGE.md](USAGE.md) is the complete technical guide with the command line and HTTP API, and [PERFORMANCE.md](PERFORMANCE.md) records how the search got fast. Game data is not included; the programs download it.

Motion CSR is free software under the [GNU General Public License, version 3](LICENSE): you may use, study, share and change it, and versions you share must stay under the same licence with their source.

## Donate

Motion CSR is free. If it saves you time on the strip, you can support its development here or with the **Donate** button in the app.

<p align="center">
  <a href="https://github.com/sponsors/Nitro4CSR"><img src="docs/donate/github-sponsors.svg" alt="Donate with GitHub Sponsors" height="52"></a>&nbsp;
  <a href="https://buymeacoffee.com/nitro4csr"><img src="docs/donate/buy-me-a-coffee.svg" alt="Donate with Buy Me a Coffee" height="52"></a>&nbsp;
  <a href="https://ko-fi.com/nitro4csr"><img src="docs/donate/ko-fi.svg" alt="Donate with Ko-fi" height="52"></a>&nbsp;
  <a href="https://www.paypal.com/donate/?hosted_button_id=DBV6888FKQQJ8"><img src="docs/donate/paypal.svg" alt="Donate with PayPal" height="52"></a>
</p>

## Disclaimer

Motion CSR is an independent fan project. It is not affiliated with, endorsed by or connected to NaturalMotion, Zynga or CSR Racing 2. All game names, graphics and data belong to their respective owners and are not covered by the licence.
