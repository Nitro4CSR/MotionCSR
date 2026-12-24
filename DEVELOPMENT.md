# Motion CSR

> CSR2 6.8.0 track conditions ("weather") and hypermods: research and implementation in TRACK_CONDITIONS.md. CSR2 6.9.0/6.9.1 changed no physics (the research notes). A race without a condition is the dry race.

A native Rust CSR2 optimizer with a browser interface and HTTP API. See [USAGE.md](USAGE.md) for the complete web, API and command-line guide. Why the launch button never blocks the throttle, and what the throttle does after green: LAUNCH_INPUTS.md. Cars that race identically and share every cached result: [CAR_TWINS.md](CAR_TWINS.md). Android app (web launcher and API on the phone): [android/README.md](android/README.md). Motion CSR is free; the web UI's **Donate** button (next to the connection, top left) links to GitHub Sponsors, Buy Me a Coffee, Ko-fi and PayPal. A visual-only web demo of the interface (sample data, no simulation) runs at https://nitro4csr.github.io/MotionCSR-demo/; [tools/web_demo](tools/web_demo/README.md) builds it.

## Build

Install a current stable Rust toolchain (edition 2024 support) and the platform's native linker. On Windows, use the Visual Studio C++ build tools. Cargo downloads the locked Rust dependencies on the first build; Python and the historical reverse-engineering toolchain are not required.

Windows, from this folder:

```powershell
.\build_motion_csr.bat
```

Linux/macOS:

```sh
sh build_motion_csr.sh
```

The scripts build **both** executables and copy them into this folder. Close a running app before rebuilding. The build does not start the server or update game data.

Linux executables from Windows (no WSL): install [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) once with `pip install ziglang cargo-zigbuild`, then run `.\build_motion_csr_linux.bat`. It writes `MotionCSR` and `optimize` into this folder; they run on any x86-64 Linux with glibc 2.17 or newer. Mark them executable (`chmod +x MotionCSR optimize`) after copying them over.

macOS executables from Windows (2026-12-01): with the same `pip install ziglang cargo-zigbuild` (plus, optionally, `cargo install --locked apple-codesign --bin rcodesign`), run `.\build_motion_csr_macos.bat`. It writes `MotionCSR-macos`, `optimize-macos` and `MotionCSR_macos.zip`. Each file is one universal binary for Intel Macs (macOS 10.12 or newer) and Apple Silicon Macs (macOS 11 or newer), ad-hoc signed by `rcodesign` (without it, only the Apple Silicon half carries the signature zig's linker gives it). The zip keeps the execute bit and also holds **Motion CSR.app** (2026-12-17), a small app with the program icon for the Finder and the Dock: opening it opens `MotionCSR-macos` from the same folder in Terminal, so keep the three together. On the Mac, open **Motion CSR** or double-click `MotionCSR-macos` (it opens in Terminal; there is no launcher window on macOS), or run `./MotionCSR-macos`. A download from the internet is quarantined: allow it once in System Settings → Privacy & Security (**Open Anyway**), or run `xattr -dr com.apple.quarantine <folder>`.

## Run

Windows: double-click **MotionCSR.exe**. Linux: run `./MotionCSR`. macOS: open **Motion CSR** (the app in the zip) or run `./MotionCSR-macos` (or `./MotionCSR` when built on the Mac with `build_motion_csr.sh`). The app normally opens [http://127.0.0.1:4444](http://127.0.0.1:4444).

For an offline start after the first successful setup:

```powershell
& '.\MotionCSR.exe' --no-update
```

Distribute only **MotionCSR.exe** and **optimize.exe** together (or the two corresponding binaries on Linux/macOS). The browser interface, favicon, API guide and default theme are embedded in the launcher; no separate `index.html` is needed. First launch needs an internet connection and sets up the game data in the application's data folder, `%APPDATA%\.motion_csr` on Windows and `~/.motion_csr` on Linux and macOS; it asks for your **CSR2 Player ID** (ZID, shown in the game's settings) first, because the game's metadata service needs it. The launcher checks it by downloading the game metadata once and only then saves it, in `motion_csr.json` in that folder and nowhere else; the web UI never shows it. The Android app asks for it in a dialog at its first start. Settings and theme files are also generated automatically. If setup is interrupted, restart the launcher to retry.

The app finds its data folder on its own, so it can be started from a shortcut, any working directory or any folder. Keep the generated data for later offline use. Development binaries directly under `engine/target/release` use the checkout's `data/` instead.

**Online cache** (switch in the launcher window, on by default): full build searches are shared, so a search someone else already ran is answered at once. It is anonymous: only the search and its result are sent, no Player ID, account or anything about you or your computer. Every downloaded result is replayed exactly before it is used, and a result is only served once two different people computed exactly it. Switched off, nothing is uploaded or downloaded and every search runs on your computer. The relay is in `relay/`.

**Updates** (2026-12-20): Motion CSR checks the [GitHub releases](https://github.com/Nitro4CSR/MotionCSR/releases) for a newer version, downloads and checks it in the background, and installs it with the **Update** button (launcher window, or right of the logo in the web UI) or at the next start; the Android app hands it to Android's installer. Choose the channel in the launcher window or the web UI's connection menu: **Stable** (releases) or **Nightly** (also an automatic build of every change). Releases are built for Windows and Linux (x64 and ARM64), macOS (Intel and Apple Silicon) and Android (ARM64 and x86_64). Details: [USAGE.md](USAGE.md#updates); making releases: [RELEASING.md](RELEASING.md).

In the data folder, `motion_csr.json` and `motion_csr_theme.json` are created on first start, `motion_csr_ui.json` (the web UI's settings on this computer) on the first change in the web UI; `cache/` holds the result cache (one compressed file per engine), `history/` the Recent runs and `data/` the game data, with update bookkeeping and downloaded bundles in `data/assets`. In a development checkout the same files are created at its root and are ignored by Git.

## Source layout

```text
engine/
  Cargo.toml, Cargo.lock       Rust-only workspace and dependency lock
  csr2-core/
    Cargo.toml, build.rs
    src/                      engine, optimizer, launcher and asset updater
    web/                      embedded browser UI, API guide, default theme
data/
  out/cars/                   per-car runtime records
  out/index.json              car index
  out/curves.json             source curves
  out/car_fusion_capability.json
  metadata/
    upcoming/                 blocks of the version in preparation (when there is one)
    current/                  blocks of the current game version
    fallback/                 blocks of the previous game version
    versions.json             the stages' versions and per-stage download hashes
  assets/car_names.json       localized game names
.github/workflows/
  build.yml                   CI: build and unit tests on Windows, Linux and macOS
  release.yml, nightly.yml    releases and nightly builds (RELEASING.md), built by package.yml
  game-versions.yml           hourly: CSR2's Google Play version, published to the game-versions branch
tools/
  release/version.sh          release and nightly version numbers from the git tags
  game_versions/check.py      the Google Play check (mobile-store-scraper, 20 rollout samples)
  app_icon.py                 the program icons app_icon.ico and app_icon.icns, drawn from app_icon.svg
  macos_universal.py          universal macOS binaries and the macOS zip with Motion CSR.app
  web_demo/                   builds the visual-only web demo for GitHub Pages (see its README)
```

The public repository holds the source code only: no game data (a program downloads its own on first launch), no APKs or game files and no reverse-engineering material. A development checkout may keep a data snapshot in `data/` for the tests that race the game's cars; `sh tools/release/test.sh` leaves those tests out where it is missing. The small game tables the program needs built in (`engine/csr2-core/data`) and the interface graphics (`web/stars`, `web/fusion`) come from CSR2 and belong to their owners; the licence does not cover them.

Motion CSR is licensed under the GNU General Public License, version 3 ([LICENSE](LICENSE)).

## Development

Motion CSR keeps the game data of up to three game versions (2026-12-21): **current** (the Google Play version, or its active OTA update), **fallback** (the version current replaced) and **upcoming** (a version Zynga is preparing, while there is one). When a version goes public it becomes current and the old current becomes the fallback; an upcoming version that is replaced by another one never moves. The checkboxes under *Game data* in *Simulation settings* choose the stages in use (default: Current + Fallback), for metadata and car data alike: the newest ticked stage that has a car or record wins, older ones fill in. The fallback and upcoming car data are stored as small deltas in `data/out/fallback` and `data/out/upcoming`. See [the game data guide](USAGE.md#three-stage-game-data) for the rules, failure handling and API status.

From `engine`:

```sh
cargo build --release --locked -p csr2-core --bin csr2-optimize --bin motion-csr
cargo test --release --locked -p csr2-core --lib
```

`cargo fmt --check` and `cargo clippy --release -p csr2-core --all-targets -- -D warnings`
pass (CI runs both on Linux). Lints switched off on purpose say why where they are switched off:
the negated float comparisons and hand-written clamps carry the NaN / -0.0 behaviour of the
exact kernels (`lib.rs`), the lane loops index parallel arrays (`simd.rs`), and the batch
runners share fixed signatures (`sweep.rs`).

Once Cargo has downloaded the locked dependencies, `--offline` can be added. GitHub Actions builds the native executables and runs the unit tests on Windows, Linux and macOS; no Python or local archive paths are used. It also builds the releases: a release with the version you enter, and a nightly pre-release for every push to `main` ([RELEASING.md](RELEASING.md)).

Optimization returns best-found results. The tune certificate (every goal) is conditional on the delivered launch and controls and is not a proof over all builds. Consult each result's `proof_status`.
