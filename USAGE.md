# Motion CSR — usage, web view, CLI, and HTTP API

The complete technical guide to Motion CSR. A short, plain guide for players is built into the program: the **Documentation** button of the web view.

## Contents

- [Start the application](#start-the-application)
- [Use the web view](#use-the-web-view)
- [Understand results](#understand-results)
- [Request format](#request-format)
- [HTTP API](#http-api)
- [Native command line](#native-command-line)
- [Updates](#updates)
- [Settings and game data](#settings-and-game-data)
- [Troubleshooting](#troubleshooting)
- [Project layout and maintenance](#project-layout-and-maintenance)

## Start the application

### Windows: existing build

Double-click **MotionCSR.exe** with **optimize.exe** in the same folder. These are the only two files needed for distribution. The web interface (including `index.html`) is embedded in the launcher. On first launch, connect to the internet and enter your **CSR2 Player ID** (also called ZID, shown in the game's settings) when the launcher asks for it: the app downloads game assets and generates the complete `data` folder alongside the executables. The game's metadata service needs the Player ID; Motion CSR downloads the game metadata once with it to check it, and keeps it only if that works, in `motion_csr.json` on your computer. The web UI never shows it. Restart to retry if setup is interrupted.

The launcher normally updates game data, starts the server, and opens [http://127.0.0.1:4444](http://127.0.0.1:4444). Its window shows the actual address and update/job progress. The browser is the user interface; the launcher must remain running.

For an offline start after successful setup, run this in PowerShell:

```powershell
& '.\MotionCSR.exe' --no-update
```

### Build or rebuild

The existing Windows binaries do not require Python or Rust to run. Rebuilding requires Cargo/Rust and a working native linker (on Windows, the Visual C++ build tools). Cargo downloads Rust dependencies using the committed lockfile. After the first successful download, `--offline` can be used for subsequent builds.

Run `build_motion_csr.bat`. It builds both binaries and copies them into the project root. Close the launcher before replacing its executable. The script does not stop applications or start the server.

To build without starting or stopping the application:

```powershell
Set-Location -LiteralPath '.\engine'
cargo build --release --locked -p csr2-core --bin csr2-optimize --bin motion-csr
```

This produces `target/release/csr2-optimize.exe` and `target/release/motion-csr.exe`; it does not replace the launcher copy in `# codebase`.

Linux/macOS: from the project root, use `sh build_motion_csr.sh`, then `./MotionCSR`. From Windows, `build_motion_csr_linux.bat` and `build_motion_csr_macos.bat` cross-build with cargo-zigbuild; the macOS one writes universal (Intel + Apple Silicon) `MotionCSR-macos` / `optimize-macos` and `MotionCSR_macos.zip`, which also holds **Motion CSR.app**, the program icon for the Finder and the Dock that opens `MotionCSR-macos` in Terminal (README, *Build*). On macOS the launcher looks for `optimize-macos` before `optimize`. On Linux, `sh build_motion_csr.sh --desktop-entry` also adds Motion CSR to the desktop's application menu (`~/.local/share/applications/motion-csr.desktop`, icon `app_icon.svg`), which Wayland desktops need to show the app icon in the dock/taskbar.

### Launcher controls

On Windows `MotionCSR.exe` opens a window (with the app icon in the taskbar) instead of a console.
The icon (2026-12-17: the motion lines trail on the left, so the M moves left to right like the cars
in the game's races) is `app_icon.svg`; `python tools/app_icon.py` draws `app_icon.ico` (both
Windows executables, and the Linux window) and `app_icon.icns` (macOS) from it. If Microsoft
Defender quarantines a new build as `Trojan:Win32/Bearfoos.B!ml` (a machine-learning guess, not a
known threat; on 2026-12-17 it reacted to the icon stored as BMP entries only, which
`tools/app_icon.py` no longer writes), check the file with `MpCmdRun -Scan -ScanType 3 -File
MotionCSR.exe -DisableRemediation` and report the false positive to Microsoft
(microsoft.com/wdsi/filesubmission). On Linux `./MotionCSR` opens the same window with GTK 3 when a
desktop session is running (X11 or Wayland) and GTK 3 is installed (it is on practically every
desktop distribution; it is loaded at run time, so building needs no GTK development files). Without
a display or GTK it falls back to the console launcher. Started from a terminal, the window's log
also goes there.

| Control | Action |
|---|---|
| Start server / Stop server | Start or stop the web server |
| Open in browser | Open the web view |
| Update game data | Refresh game data |
| Access | This computer only (`127.0.0.1`) or devices on your network (all interfaces, LAN address shown) |
| Port, Threads, Apply | Change the port (1024–65535) and the threads per optimizer job (blank = all). A running server moves at once; the old port answers for a few seconds so open pages can follow. If the new port is taken, the server stays on the old one and the field shows it again |
| Player ID (ZID) | Your CSR2 Player ID, shown in the game's settings (2026-12-18), applied with **Apply**. The game's metadata service needs it to download game data. **Apply** first downloads the game metadata once with it (the log says how that went) and keeps the ID only if that works, as `assets.player_id` in `motion_csr.json`; it stays on this computer, is never written to the log and never appears in the web UI or the API (screen recordings). Without it, game data updates skip the metadata (the installed data keeps working); the first-time setup waits until it is entered |
| Online cache | Switch, on by default, takes effect at once (2026-12-19). On: your build searches and their results are shared anonymously (no Player ID, no account, nothing about you or your computer) and searches others ran are answered at once. Off: nothing is uploaded or downloaded and every search runs on this computer. Saved as `online_cache.enabled` |
| Updates | The release channel, **Stable** (default) or **Nightly**, and what the update check found (2026-12-20). **Download** (enabled when a newer version exists) opens the new version's file for this system in the browser; nothing is installed by itself. See [Updates](#updates). Saved as `updates.channel` |
| Log | Everything the launcher reports |
| Theme | Window colours: As Windows / As system (follows the light/dark app mode), Light or Dark; saved as `launcher_theme` |

The buttons are outlined in the Windows accent colour (the Windows 11 accent shade for light or dark
mode where available, else the Windows 10 accent colour, else Windows blue) and follow accent
changes. On Linux the light/dark mode and the accent colour come from the desktop's appearance
settings (XDG desktop portal `org.freedesktop.appearance`: GNOME 47+, KDE Plasma 6 and others,
checked every 2 s); without them a dark GTK theme means dark mode and the theme's selection colour
is the accent colour. Closing the window quits Motion CSR; if optimizations are still running or
queued it asks first. `MotionCSR.exe --console` (Linux: `./MotionCSR --console`) keeps the console
launcher with these keys (also used on macOS):

| Key | Action |
|---|---|
| S | Start/stop the web server |
| L | Local scope: this computer, `127.0.0.1` |
| N (or legacy P) | Network scope: bind all interfaces and display a LAN address |
| O | Open the browser |
| C | Change port |
| T | Set threads per optimizer job |
| I | Set the CSR2 Player ID (ZID) for game data updates, kept once the game metadata downloads with it (empty removes it) |
| U | Refresh game data |
| W | Switch the online cache on or off |
| V | Switch the update channel between Stable and Nightly |
| Q | Quit launcher and stop its running optimizer job |

On another device on your LAN, use Network scope and open the **LAN URL shown by the launcher**, not `127.0.0.1`. Permit the application on the appropriate Windows firewall network if prompted. The API has no login and allows cross-origin requests; Network scope exposes its optimization, cancellation, and asset-refresh operations to reachable clients. Server-control operations are restricted to clients identified as local by the launcher.

Changing scope/port gives connected pages roughly four seconds to follow the new address. A remote page loses access when the server switches to Local. The web Stop button stops serving pages; use the launcher to start the server again. Closing only a browser tab does not cancel its job. On Windows, optimizer processes belong to the launcher's job object and end when it exits.

## Use the web view

1. **Choose a car.** Search/select the car in the Car section. Short, medium, and long game names are selectable in the header; hover a name for its internal `crdb` identifier. Gold/purple rarity stars and tags are shown: the tier, `EV`, `LND` (Legends car: the `…Classic_` cars and the 1966 GT40 Mk2, not its #1 version), `ET` (Elite Tuner car), `EC` (has E.C. levels), `PS from EC` (purple stars from an E.C. level on; hover for the level) and, for a new car, the game version that brought it. **All cars / New cars** switches the list to the cars the game itself lists as new in the selected game data (2026-12-23, see "New cars"). In the search box, words match names, makers and tiers, and `-` plus a tag keeps only cars with that tag: `-ET supra` and `supra -ET` both work, several tags must all match (`-EC -T5`), tags with spaces work too (`-PS from EC`, `-6.9.0 OTA1`), upper and lower case do not matter, and a `-` word that is no tag is searched like any other word. Names and available cars depend on the installed data snapshot.
2. **Choose a goal and car state.** Select a race goal, grant source (`Crate / Event` or `Shop`), E.C. level, and restoration state where applicable. These choices affect legal upgrades, fusion slots, and tuning access. The E.C. level you set is remembered: each car shows the lower of that level and its own highest E.C. level (0 for cars without E.C.), so switching between cars always lands on the highest level each allows; a level you type is limited to the selected car.
3. **Set upgrades and fusions.** Min/Max choose the allowed stage interval for each part; the **All upgrades** slider above them sets it for all seven at once (it shows "set individually" while they differ). Lowering a minimum frees the fused slots of the stages above it (optimizer decides), since a slot that must be fused forces its stage. A fusion slot cycles **optimizer decides → locked → fused → optimizer decides**, drawn with the game's sprites (2026-11-27, `web/fusion/SOURCE.md`): optimizer decides is the empty slot, locked the padlock slot, fused the filled slot of that upgrade, and optimizer-decides and fused slots play the game's idle particle loop in the grade's colour behind them (paused with the system's reduced-motion setting); the colour is the fusion grade (1 green with a white outline, 2 blue, 3 pink). As in the game, fusions fill an upgrade's slots from the left and come off from the right: locking a slot also locks every later slot of that stage, while the earlier slots stay "optimizer decides"; fusing a slot also fuses the earlier slots of that stage, removes the locks after it and raises the minimum stage as necessary; the next click frees the slot and the slots after it. Reset, in the section's title line, clears these restrictions.
4. **Set optional PP/EVO limits.** Empty fields impose no bound. These refer to displayed garage ratings, not the optimized player-race time.
5. **Narrow tune ranges if desired.** Final drive uses its in-game ratio; nitrous and tyre pressure use **0.00–1.00** in this form. Setting equal lower/upper limits fixes an unlocked slider. Locked sliders retain their game-defined value.
6. **Choose threads and caching.** Blank threads uses the app default (normally all logical CPUs). Fewer threads leave more CPU capacity for other work. “Ignore cached results” requests a fresh computation.
7. **Optimize.** Watch progress and improving candidates. Only one job executes at a time. While a job is queued or running (from this page or any other client), the button reads **Queue**: the request waits for the jobs ahead of it and starts on its own, and the page keeps showing the job it follows. Cancel and Finish now act on the job shown. **Recent runs** lists every job, newest first, with its queue place (`queued #1` runs next) and stays current while jobs are active; the × of a queued or running job removes it from the queue or cancels it, the trash can of a finished job removes it from the list, and **Clear all** (click twice) removes every finished job; the cached results stay. Click a row to follow or reopen that job; the run opened last is shown again when the page is opened. In the one-column layout (a window up to 980 px wide, such as a portrait phone) the page scrolls down to the result when it arrives: for a run that finishes while you watch it, or one you click in Recent runs, not for the run reopened at page load. When the result headline is wide enough, it shows the car's snapshot from the CSR2 Hub CDN (`https://v2cdn.csr2hub.space/SnapshotsFull/<maker>/<car id>.png`, the maker being the car id up to its first `_`), left of **Tweakers Paradise**; a snapshot that does not load is left out.
8. **Read the result.** Apply the reported build and tune, then use the launch, shift, and nitrous cues. Inspect the proof status as well as the displayed time.

EVs display Motor/Battery/Inverter/Overboost labels; API categories remain `ENGINE/TURBO/INTAKE/NITROUS`. The header holds, from left to right: the connection (the reachability dot and the address; click it for **Connection**: Local / Network access and Stop server, host computer only; start the server again in the Motion CSR window), **Donate** (GitHub Sponsors, Buy Me a Coffee, Ko-fi and PayPal; each opens its page in a new tab, in the Android app in the browser), the run controls (**Cancel**, **Optimize**, **Finish now**), **Simulation settings** (frame rate: **FPS: Default** = 30 FPS, the game's race scenes; **FPS: 60** = the legacy model, see *Frame rate*; remembered per browser; simulation threads; the game-data version and its **Update** button), the theme (preset and light/dark/auto) and **Documentation** (2026-12-23): plain-language pages for players (usage guide, reading a result, speed and performance, help) and the HTTP API guide, all built into the program (`/docs`, sources in `engine/csr2-core/web/docs/` and `web/API.md`). The first visit from a browser shows a short welcome with a link to the usage guide, once. On a phone (up to 640 px wide) the top row holds only the logo, **Donate** and a fold button (`^`/`⌄`) that hides or shows the connection row and the settings and theme rows; the run controls (**Cancel**, **Optimize**, **Finish now**) and the run status always stay visible; the choice is remembered like the other UI choices. The car-name format (short, medium, long) sits at the top right of the **Car** box.

The transmission category is displayed as **Transmission**, with API key `TRANSMISSION`. Metadata readers accept both the current `Transmission` spelling and legacy `Gearbox` spelling.

### One-time LAN firewall setup

Local access never creates a firewall rule. The first switch to Network access (or starting the server with saved Network access) requests permission to create **MotionCSR-Webview** for the configured TCP port. MotionCSR itself continues running without administrator privileges.

On Windows, approve the UAC prompt: it runs Windows' own `netsh advfirewall firewall add rule`, with the rule in plain text (2026-12-24; before, PowerShell with encoded commands). The inbound Allow rule covers the TCP port on every network type, but only for addresses of the local subnet (**LocalSubnet**).

On macOS (2026-12-01) the Application Firewall has no port rules; it allows or blocks programs. The launcher adds itself as allowed (`socketfilterfw --add` and `--unblockapp`, as administrator through the system password dialog). Before that it reads the state without administrator rights: with the firewall off nothing is added (and the flag is recorded); with **Block all incoming connections** on, it asks you to turn that off instead. The entry is tied to the launcher's path and code signature, so after replacing the launcher with a new build macOS may ask again (its own "accept incoming network connections?" dialog). Managed Macs (configuration profile) refuse command-line changes; the error says so.

On Linux, automatic setup supports **UFW**. The app selects an active private IPv4 LAN interface with a default route and computes its subnet from the interface prefix. The inbound rule is limited to that interface and subnet, with the comment `MotionCSR-Webview`. It uses `pkexec` when installed, otherwise `sudo` (which requires a terminal for password entry). VPN/point-to-point interfaces and public or overly broad subnets are rejected. UFW must already be installed and managed by the user; the app does not enable a disabled firewall, install packages, or configure firewalld.

Before asking for elevation, the launcher checks whether an enabled inbound allow rule `MotionCSR-Webview` already covers the port (Windows: the stored firewall rules, read from the registry; macOS: `socketfilterfw --getglobalstate` / `--getappblocked`; both without elevation); if so, it only records `firewall_rule_added: true`. After creating a rule it checks again and saves the flag only once the rule is confirmed (UFW's rules cannot be read without root: there the flag follows UFW's success, and `ufw allow` itself skips a rule that exists). Windows rules are named `MotionCSR-Webview`; one of an earlier port does not block a new one. Once set, `firewall_rule_added: true` is kept in `motion_csr.json`. The app never automatically removes, updates, checks for, or recreates that rule afterward—even if you switch to Local, exit, change ports, or manually delete the rule. Keep this setting when upgrading. If you later change the port or LAN subnet, adjust the firewall manually. Deleting the entire settings file resets this one-time history.

If elevation is declined or creation fails, the flag stays false and a later Network selection/start can retry. The server can still enter Network mode, but the launcher and web status show the firewall error because LAN access may remain blocked; the web page shows it for 15 seconds (again when the error changes). `/api/status` reports `firewall_rule_added` and `firewall_error` (null when there is no reported error). Local mode still binds only to loopback, even after a rule has been created.

## Understand results

| Field / section | Meaning |
|---|---|
| `display`, `result_unit` | User-facing result as the game prints it: three decimals, rounded (not truncated) like the game's `{0:0.000}` format, for times (s) and trap speeds (mph). A run of 6.4996 s therefore shows as 6.500 in game |
| `value` | Exact minimised metric: the time in seconds, or the negated speed for speed traps |
| `stages`, `fusion_prefix` | Delivered build; stages count upgrades (0 = Stock … 6 = S6, see below); `fusion_prefix` rows are `[CATEGORY, stage, fused slots]` |
| `tune` | `[final_drive, nitrous_save_ratio, tyre_pressure_save_ratio]`; `report.tune` shows it as the game does |
| `controls`, `launch` | The optimizer's internal controls (replayable): shift frames in gear-slot order then the nitrous frame, all physics frames; launch program `[phase + 1000 × launch frame, release, re-press]` (optionally `, release, re-press` again; a negative phase presses from idle, see *Launch path*). What to press is in `report` |
| `pp`, `evo`, `evo_ok` | Garage ratings and EVO feasibility; always the garage's own figures, without the request's track condition (2026-11-27: computed under the condition before). The report's game-dyno column is likewise without the condition |
| `proof_status` | Scope of search/certification; read this before treating a result as optimal (in the web UI: the tooltip of the "tune proven" / "tune best found" badge) |
| `certified_under_final` | Tune certified under the delivered launch and controls, not all possible builds or controls |
| `sec` | Computation time, not race time |
| `report` | Human-readable replay, enabled by default in the API; CLI requires `--report` |

`report.launch.actions` describes throttle actions before green, using frame numbers relative to green and RPM observations. `report.shifts` and `report.nitrous` give frame, time, gear, RPM, km/h, and mph (the list says what a row is; `report.dyno.events` mix both and keep an `action` key). `frame`/`time` are the physics frame on which the game applies the input; `input_frame`/`input_time` are when to press, `input_lead_frames` (1) earlier: the game reads the buttons once per rendered frame (`RaceController::Update` → `InputManager::PollInputs`, latched until the next physics step) and the next physics step (`LocalCompetitor::UpdateRaceFixedUpdate`) applies them, so at 60 fps a press read on frame k − 1 acts on frame k. Launch actions carry `input_frame` too. The launch button (manual launch) is read twice, as clutch pressed and then let in, so `launch_input_frame` is two frames before the let-in: −1 for a launch on frame 1, −3 for first gear on green (let-in on the last countdown frame). At 30 FPS the next read comes two frames later, so it is three frames before the let-in, and every input lies on the input grid (*Frame rate*); `report.fps` and `report.input_phase` say which model the report uses. RPM and speed are the values when pressing. The web view shows the press frames. `report.dyno.events` (the game's automatic dyno) have no press frames, and `nitrous_input_frame` is the press frame of the scheduled nitrous input (shown when it had no effect). The top-level `controls` and `launch` are the optimizer's internal controls in physics frames, not press frames. `ignored_shift_inputs` lists scheduled shifts that did not produce a shift. For the 0–60 mph and 0–100 mph goals the race ends on the frame the car reaches the goal speed (the optimizer does not simulate past it, since nothing later can change the time): `report.race` then has no `distance_m`, its `frames` is the goal frame, and shifts and nitrous scheduled from that frame on are left out of `shifts`, `nitrous`, `nitrous_input_frame` and `ignored_shift_inputs`. The top-level `controls` still carry them, with no effect. Speed-trap goals already stop at their line. `frame_seconds` provides the frame duration; controls operate at 60 Hz (at 30 FPS on every other frame). `replay_ok` checks the reported solution against the replayed metric.

`report.race` and `report.dyno` distinguish the player-controlled race from the automatic game dyno. They include sprint milestones and quarter/half-mile times and speeds. A milestone the run did not reach (past its finish, such as the half mile of a quarter-mile race) is left out. They are computed the way the game's test-run and dyno screens show them (`TuningScreenTestRunResults` / `TuningScreenRollingRoadResults`): times rounded to three decimals; km/h speeds are the mph speed × 1.60934 (`MPH_TO_KMH`, as the speedometer); and 0–100 km/h and 0–200 km/h are not measured but scaled from the mph times, 0–60 mph × 1.0356191 and 0–100 mph × 1.2427455. The headline `display` is rounded the same way (the in-race timer, the result screen and the stats screen all use `{0:0.000}`). One exception on the result screen: the km/h trap speed is floored to a whole number (`RaceRewardsRacer::SetSpeed`). The web view shows these values and the exact optimizer value beneath the main result.

The tune display includes nitrous horsepower/duration and percentages plus the save ratio, final drive, and tyre acceleration/grip plus the save ratio. **An API tune limit of 96 means save ratio 0.96; an output nitrous ratio of 0.96 is already in save units.**

Current build search is heuristic. Launch and controls use local search with exact evaluation. Even a certified tune does **not** certify global optimality across every build, launch, and control sequence. Every goal gets the tune certificate, with or without EVO limits (see *Tune certificate* below). Cars outside the certificate model's monotonicity conditions, including the documented Battista cases, return a best-found result without a certificate instead of failing.

## Request format

### Goals

| `goal` | Objective | Output unit |
|---|---|---|
| `quarter_mile` | Minimize quarter-mile time | s |
| `half_mile` | Minimize half-mile time | s |
| `zero_to_60` | Minimize 0–60 **mph** time | s |
| `zero_to_100` | Minimize 0–100 **mph** time | s |
| `quarter_speed_trap` | Maximize speed at quarter-mile crossing | mph |
| `half_speed_trap` | Maximize speed at half-mile crossing | mph |

The sprint names do not mean km/h. Additional metric milestones can appear in the report without being optimizer goals.

### Build-search fields

Only `car` and `goal` are required. Use `GET /api/cars` to discover IDs and `POST /api/car-info` for the selected car's legal state.

| Field | Type / default | Meaning |
|---|---|---|
| `car` | string, required | Internal car ID, e.g. `Mini_CooperS_2014` |
| `goal` | string, required | One of the six goals above |
| `acquisition` | `gacha` (default) or `shop` | Acquisition-dependent fusion profile |
| `ec_level` | integer, default 0 | E.C. progression level; validated per car |
| `restoration` | `restored` (default) or `unrestored` | Unrestored only where supported; locks tuning |
| `stage_caps` | object | Maximum fitted stage per category; absent/null = no user cap |
| `stage_mins` | object | Minimum fitted stage; absent/null/0 = no user minimum |
| `fusion_required` | array of triples | `[CATEGORY, stage, slot]` slots that must be fitted |
| `fusion_forbidden` | array of triples | Slots that may not be fitted |
| `pp_min`, `pp_max` | integer or null | Inclusive displayed PP bounds |
| `evo_min`, `evo_max` | integer or null | Inclusive displayed EVO bounds |
| `tune_limits` | object | Inclusive limits on unlocked tune axes |
| `shift_margin` | integer 0..30 | Frames every upshift keeps clear of the redline; absent/0 = off (see Shift margin) |
| `launch_mode` | `"auto"` or `"manual"` | Launch mode; absent = auto (see Launch mode) |
| `fps` | `30` (default) or `60` | Race frame rate; 60 is the legacy model with an input on every frame (see Frame rate) |
| `race_type` | `"casual"` or `"competitive"` | Which input phases a 30 FPS race can get; absent = competitive with a manual launch, casual otherwise (see Race type) |
| `stages` | object, optional | Presence selects fixed-build mode |
| `fusion_prefix` | object, fixed build only | Number of fused slots at each fitted stage |

Categories are case-sensitive: `ENGINE`, `TURBO`, `INTAKE`, `NITROUS`, `BODY`, `TYRES`, `TRANSMISSION`.

Stages count the upgrades fitted, in requests and in results:

| Game display | Request stage |
|---|---|
| Stock | 0 |
| S1 / S2 / S3 | 1 / 2 / 3 |
| S4 / S5 / S6 | 4 / 5 / 6 |

Fusion slots name their stage the same way and count slots from 0: `["ENGINE", 1, 0]` is the
first fusion slot of Engine S1 (Stock has none). Until 2026-11-05 stages were zero-based from
S1 (-1 = Stock … 5 = S6, fusion stage 0 = S1); requests written that way now mean one stage
less, or are rejected (-1).

Do not assume S6 is legal for every car. Tier limits, forced-stage cars, progression, and the EV transmission-first rule constrain the domain. Fusions form a prefix within each stage; arbitrary holes are not legal.

Tune limits use `final_drive: [2.00, 5.00]` in increments of 0.01, and `nitrous` / `tyre_pressure: [0, 100]` in **integer hundredths**. Bounds must be ordered and on-grid. Limits narrow unlocked axes only; they do not unlock or override a locked axis.

Example build search with an ENGINE S5 cap and a final-drive restriction:

```json
{
  "car": "Mini_CooperS_2014",
  "goal": "quarter_mile",
  "acquisition": "gacha",
  "ec_level": 0,
  "restoration": "restored",
  "stage_caps": {"ENGINE": 5},
  "tune_limits": {"final_drive": [3.0, 4.5], "nitrous": [40, 100], "tyre_pressure": [0, 100]}
}
```

### Fixed build

Specify **all seven categories** in `stages`. This fixes upgrades while still searching legal tune/launch/controls. Example stock Mini:

```json
{
  "car": "Mini_CooperS_2014",
  "goal": "quarter_mile",
  "stages": {
    "ENGINE": 0, "TURBO": 0, "INTAKE": 0, "NITROUS": 0,
    "BODY": 0, "TYRES": 0, "TRANSMISSION": 0
  }
}
```

For an upgraded fixed build, `"fusion_prefix": {"ENGINE": [1, 0, 2]}` means fit the first one/zero/two slots at S1/S2/S3 respectively, subject to legal slot counts and fitted stages. Omitted prefix entries use the default full available prefix. Use explicit zero counts to remove fusions. The **output** format is a list of `[category, stage, prefix_count]` overrides, not the request object; omitted output stages are fully fused. Do not feed the result's list straight back as the request object.

In fixed-build mode, `fusion_required` and `fusion_forbidden` are ignored by the current implementation; express the loadout using `fusion_prefix`. Explicit stages still undergo legality/restriction checks. EV upgrades require Transmission S1 first.

### Frame rate (2026-10-30)

CSR2 renders race scenes at **30 FPS** without client modifications
(`FeatureKillswitches` `DefaultTargetFrameRate` = 30) while the physics keeps running at 60 Hz.
The buttons are read once per rendered frame: `RaceController::Update` calls
`InputManager::Reset` (only when a physics step ran since the last read) and
`InputManager::PollInputs`, and the two physics steps that follow both see that one read.
`LocalCompetitor::UpdateRaceFixedUpdate` takes the shift and nitrous presses on the first of the
two steps and clears them; the throttle and the launch button stay set for both. So every input
can act only on **every other physics frame**: the *input grid*.

Which physics frames those are is the *input phase*: phase 1 when green (race frame 0) is the
first physics step of its rendered frame (inputs act on odd race frames), phase 0 when it is the
second (inputs act on even race frames). Which one a race gets depends on the race type
(`race_type`, *Race type* below): a casual race always gets phase 1, and the optimizer solves only
that one; a competitive race can get either, so the optimizer solves the whole request once per
phase and delivers the better race (on a tie phase 1). The result carries `fps`, `input_phase`,
`race_type` and `other_input_phases` (the other phase's `value` and `display`; empty for a casual
race). The two phases of a competitive request run side by side, each on a worker pool
of its own (the threads setting applies to each): one search leaves part of the machine idle in
its dependent stages, the other fills it, so a 30 FPS request takes about 1.3-1.6x the time of
one phase. **Finish now** stops both and delivers the better of their best results so far.
`CSR2_PHASE_POOLS=sequential` runs them one after the other instead (diagnostics; same results).

### Race type (2026-10-31)

`"race_type": "casual"` or `"competitive"`, in the web view the **Casual / Competitive** switch next
to *Launch*. It decides which input phases a 30 FPS race can get (no effect at 60 FPS):

| Race type | Races | Pre-countdown delay | Input phases solved |
|---|---|---|---|
| casual | test runs (automatic launch, or manual launch if enabled before the run) | none | phase 1 only |
| competitive | leaderboard runs, online races, showdowns (some with manual launch, some without) | random (or a network start) | both, the better delivered |

Default: competitive with a manual launch, casual with an automatic one. In the web view choosing
*Manual* switches the race type to *Competitive*; switching back to *Auto* keeps it (set *Casual*
yourself for a test run with manual launch).

Why casual races always get phase 1 (CSR2 6.8.0 code, LAUNCH_INPUTS.md, *Input phase by race
type*): the countdown starts on the first physics step after the input read that sees the throttle,
and from there every race state and the light countdown take a fixed number of physics steps, so
green always falls on the same step of its rendered frame; every casual test run in game came out
as phase 1. Only competitive races add the random delay of `RaceStateDelayCountdown` (or a start
from the network), which moves green by a random number of steps. A casual request is about as
fast as one phase of a competitive one, and its result is the best phase-1 race (a competitive
request may deliver a phase-0 race, which a casual race cannot get).

On the grid:

- shift and nitrous frames lie on the phase's frames (`controls` are physics frames, so all of
  them have the phase's parity; input frames, one earlier, the other parity);
- every throttle change of the launch program lies an odd (phase 1) or even (phase 0) number of
  frames before green, the first press included: all segments but the last are even, the last
  has the phase's parity. A first press held into the limiter cycle may start a whole cycle
  earlier without changing the green state, so with an odd cycle a program of the other parity
  is used one cycle longer;
- the launch button: phase 1 keeps both launches of 60 FPS (let in on frame −1, first gear on
  green; let in on frame 1 with the boost, first gear on 2), but a manual launch on frame 1 needs
  the countdown to end with the throttle pressed (no read on green). Phase 0 has a let-in on
  **−2** (`launch` code `phase − 1000`): first gear on green without boost, the clutch held in for
  frame −1, which lowers the launch RPM by 1/60 of it (the race model's held-clutch launch); and a
  launch on **frame 2** (`phase + 2000`): boost on 2, first gear on 3;
- the launch button press is read three frames before the let-in (`launch_input_frame` =
  let-in − 3: −4 or −2 at phase 1, −5 or −1 at phase 0; `report.launch.clutch_let_in_frame` is the
  let-in);
- the shift margin moves a shift onto the last input frame before its limit.

Results of the two frame rates and the two phases are cached separately; 60 FPS keys are those
of earlier versions. `"fps": 60` keeps the earlier model and its results bit for bit.
`CSR2_GRID_VERIFY=1` checks that every control the search races lies on the grid (diagnostics).

### Launch mode

The game has two launches. **Auto**: the game shifts into first gear on the green frame. **Manual**
(races with the launch/clutch button: test runs with manual launch, tournaments, showdowns and
higher-tier multiplayer; in the code these are the races where `CarPhysicsUnity::IsClutchEnabled`
is true): the player lets the clutch in, and first gear is only accepted after that.

In manual races `CarPhysics::HandleInputs` fires a launch nitrous boost when the clutch is let in
while 0 < race timer < 0.2 s: `Engine::ApplyNitrousBoostOnLaunch(0.1)` gives 0.1 s of nitrous
power that does not use the ordinary nitrous (single player; multiplayer: 0.1 s minus one frame).

The launch button takes two reads (from the game code, 2026-10-09): `InputManager::PollInputs`
turns one press into "clutch pressed" on that read and "clutch let in" on the next. The physics
frame that sees the press marks it (`HasDisengagedClutch`), the next one sees the let-in and
launches (`HasEngagedClutch`), firing the boost if the race timer is inside the window, and first
gear goes in on the frame after that: `LocalCompetitor::UpdateRaceFixedUpdate` only asks for it
once it sees the launch, and `GearBox::GearShiftUp` refuses before. During the countdown the game
passes the clutch to the car as well (`UpdateGridFixedUpdate` → `UpdateCarRevving`), so a launch
made before green waits for green. Two launches matter:

| Press the launch button on | Clutch let in | Boost | First gear |
|---|---|---|---|
| frame −3 | last countdown frame (−1) | no (race timer 0) | frame 0 (green) |
| frame −1 | frame 1 | yes | frame 2 |

The first is the automatic launch. Pressing earlier than −3 also launches on green, but the clutch
is then held in before green, which lowers the launch RPM (by the held time as a fraction of a
second, the existing pre-race model). Pressing on −2 lets the clutch in on the green frame itself:
no boost (the timer has not started) and first gear one frame later than −3, so never better.

With `"launch_mode": "manual"` the launch search tries every green state both ways. The result's
launch program carries a launch on frame 1 as `phase + 1000`, and the report's `launch` has
`mode`, `launch_frame` (the let-in after green, 0 for a launch on green), `first_gear_frame`,
`launch_boost` and `launch_input_frame` (−3 or −1). Whether the boost makes up for the two frames
depends on the car and distance (Huracan LP610-4, nitrous S6, final drive 3.34: 1/4 mile, the
boost is 4.4 ms faster; 1/2 mile, the launch on green is 6.7 ms faster).

Launches on frame 1 get the tune certificate too ("tune proven optimal under the delivered
launch + controls"). Because the boost burns each nitrous row's own nitrous before the nitrous
frame, the certificate races every row's start separately and applies its bounds only from the
end of the boost on; the root bound over tune regions (and, with an EVO limit, its survivor
budget) is not used, every feasible row is certified instead. The search itself keeps all its
pruning: the mid-race bounds wait until the car is in gear and the boost is over, and the
control-free bound of tune regions allows the boost on the first frames of every race.

### Launch path (2026-10-16)

The race depends only on the green state (RPM and rev-limiter timer); the throttle program is
how the player gets there. The search keeps its launch table (hold the throttle into the
limiter cycle, release, press again; then a two-release polish). The delivered program is then
replaced by the most natural one that gives **bit for bit the same race value**, checked by an
exact replay; the value never changes. Candidates are every program from idle with up to five
segments whose green RPM is within 1 RPM of the delivered one (races with the same value were
measured to lie within 0.25 RPM of each other), preferred in this order: fewer throttle
actions (a press on green counts for a launch on frame 1 only); the latest first release
(throttle held as long as possible, the engine left to rev down into the launch RPM); a path
that goes straight up from idle without touching the redline; the shortest last press. A program whose first press is shorter than the limiter cycle start
has a negative phase and starts from idle; `report.launch.from_idle` and `reaches_redline` say
which kind it is. On a sample of 60 fixed-build results every value stayed identical and about
half of the launches became simpler. The enumeration skips branches that provably cannot end in
the RPM window (same candidates as the full enumeration, 5-9x faster; PERFORMANCE.md).

**Throttle after green (2026-10-17).** From the game code: when first gear goes in, the game sets
the throttle to full itself (`Engine::OrderedFixedUpdate` on launch: `HasLaunched`,
`_launchThrottle = 1`, `Throttle = 1`, engine force and wheelspin computed again) and holds it
in gear (`LocalCompetitor::UpdateRaceFixedUpdate`); the button value read on that frame is only
used by `GearBox::GearShiftUp` for a force and wheelspin that are then recomputed. So with first
gear on green (auto launch, or the launch button on −3) the throttle button no longer matters
from green on: a program that releases before green and lets the engine rev down stays
released, no press on green (checked: 29 of 29 races identical with the throttle off on the
green frame). A manual launch on frame 1 revs in neutral on frames 0 and 1, which do read the
button (28 of 29 races changed); the race model takes it as held there, so such a program that
ends released gets a press on green (`after_green`, input frame −1, `press_on_green`).
`green_throttle_matters` says whether the button counts at green. Searching the throttle on
those two frames as well (held, released, or either way round) was measured and not kept:
666 manual-launch requests, 3 better (at most 0.6 ms from the post-green throttle itself), 3
worse (the search taking another path), 14 % more search time.

**Launch button and throttle.** They are separate buttons that `InputManager::PollInputs` reads
together once per rendered frame (throttle: `UIThrottle`/`UIThrottleHeld`; launch: `UIClutch`,
then `UIClutchWaitingForRelease` for the let-in on the next read), and the countdown step copies
both to the car independently (`LocalCompetitor::UpdateCarRevving`). The clutch has no effect on
the revving. So the last throttle action may come before, on or after the launch press; the
input frames already include each button's read delay. The web view lists the launch press in
order with the throttle actions. Full evidence: LAUNCH_INPUTS.md.

**Legality** (`prerace::launch_program_error`, shared by the optimizer and Tweakers Paradise):
three or five segments, launch frame 0 or 1, a first press of at least one frame, other segments
0–1800 frames.

### Tune certificate

`"tune proven optimal under the delivered launch + controls"` means that no other tune of the
allowed range (final drive, nitrous, tyre pressure, inside any EVO limits) does better with the
delivered launch and inputs. Two proofs give it:

- **Finish-time bounds** (1/4 and 1/2 mile time). Valid lower bounds of the finish time rule out
  whole regions of tunes; the rest are raced exactly. Under an EVO limit with many candidates,
  the candidates are certified first and their EVO ratings are then checked in order of their
  result, so only the few tunes that beat the known one are rated.
- **Lattice certificate** (0-60 mph, 0-100 mph, both speed traps, and the 1/4 and 1/2 mile time
  wherever the bounds cannot be built: a car the bounds do not hold for, or no nitrous input).
  Every candidate tune is raced exactly, up to 3 million per check, with only exact shortcuts:
  - a tune is put together from its final-drive, nitrous and tyre parts;
  - all nitrous settings of one final drive and tyre pressure share one race up to the nitrous
    frame, because nitrous settings play no part before nitrous is used (with a clutch launch,
    whose boost uses nitrous from the start, each setting races on its own);
  - speed traps: a tune is not raced when even its top gear's redline speed (plus one frame of
    grip-limited growth) is below the known trap speed;
  - 0-60 / 0-100 mph: a race stops once its clock plus the frames it needs at the most
    grip-limited growth to reach the goal speed are past the known time.

  Under an EVO limit the ratings are checked in order of the result, so only the few tunes that
  beat the known one are rated. `CSR2_CERT_VERIFY=1` repeats every check with scalar reference
  races of every candidate (diagnostics, slow); `CSR2_NO_CERT_CUT=1` switches the speed-trap and
  sprint bounds off.

### Shift margin

`"shift_margin": n` makes the result easier to drive by hand. Without it the best shift is often
on the very last frame before the engine reaches the redline, which is a frame-perfect input.
With a margin of `n` frames (1 frame = 1/60 s) every gear is left at least `n` frames before
that last frame. In the web UI this is the **Shift margin** slider below the tune search range.

How it is applied:

- The redline frame of a gear is the first frame that starts with the engine on the redline
  while the wheels grip (a limiter hit during wheelspin does not count).
- While a shift is still to come, the car changes up no later than `n + 1` frames before that
  frame. A shift input scheduled later than that is made on that frame instead.
- If the finish line is close and holding the gear to the line is at least as fast as the early
  shift, the gear is held and no shift is made.
- Gears that are left well before the redline anyway are not affected, so small margins can give
  the same result as no margin.

The result carries `shift_margin`, and `controls` holds the frames the shifts are really made on.
`certified_under_final` then means: no other tune is faster with exactly these inputs while
keeping them inside the margin.

A margin costs search time (roughly 4-6x for the same request), because the mid-race pruning of
the normal search assumes fixed shift frames and is switched off. `CSR2_GUARD_VERIFY=1` repeats
every lane race with the scalar reference kernel (diagnostics, slow).

Without a margin, shift and NOS frames are computed inside the vector lanes. `CSR2_LANE_VERIFY=1`
checks each of those frames against the scalar reference step (diagnostics, slow);
`CSR2_NO_LANE_INPUTS=1` and `CSR2_SCREEN_BOUNDS=1` restore the older paths for A/B runs
(same results, see PERFORMANCE.md).

### Track condition (6.8.0)

```json
{"car": "Lamborghini_HuracanLP6104_2014", "goal": "half_mile",
 "track_condition": "rain:rain_3",
 "hypermods": [{"id": "hm_tyres_rain", "level": 10}, {"id": "hm_body_rain", "level": 10}],
 "track_variance": "best"}
```

- `track_condition`: the race's `TrackConditionId`, `"<condition>:<intensity>"`. 6.8.0 defines
  `rain:rain_1` .. `rain:rain_5`. Absent, `null`, `""`, `"dry"` or `"none"` is the dry race.
- `hypermods`: the car's fitted hypermods in slot order (`id`, `level` 1-25). Mods that are not
  eligible for the condition are skipped, as the game skips them; the result lists them.
- `track_variance`: the initial-phase random roll the race is optimised for, `"best"` (default),
  `"zero"` or `"worst"`.

The result carries a `track_condition` block (penalties, mitigation, force modifiers, launch rpm
divisor, track power). Works with `--simulate` as well. Under a condition the dry-race pruning is
switched off, so a search takes longer (about 1.5x for a fixed build on a 16-thread PC). Details: TRACK_CONDITIONS.md.

In the web UI, **Track condition** is a drop-down of the conditions in the game data (Dry, the
default for every race, and Rain) and an **Intensity** counter from 1 to the condition's number of
intensities (Rain: 1-5, `rain_1` .. `rain_5`). Dry has a single intensity, so the counter, the
hypermod levels and the variance roll are disabled while Dry is selected. The community world
record is shown only for dry results: every record was driven on a dry track.

## HTTP API

Base address: `http://127.0.0.1:4444` by default. Use the shown LAN address for remote clients. Send UTF-8 JSON with `Content-Type: application/json`. JSON responses use the same field names as the native optimizer. `/api/docs` and `/api` show the bundled concise API guide (API.md) as a page in the web view's theme (the **API docs** button); `/api/docs.md` serves the same guide as Markdown text; `/` serves the web view.

### Endpoints

| Method and path | Body / query | Response / behavior |
|---|---|---|
| `GET /api/status` | None | Server scope, port, URLs, running state, epoch, `local_client`, notice, `refreshing`, `data_epoch`; for local clients `update` (release channel, version, update check, a downloaded update; [Updates](#updates)) and `online` (the online cache switch) |
| `GET /api/cars` | None | `{cars, new_cars_versions, goals, categories}`; IDs, names, tiers, rarity, manufacturer, EV and Elite Tuner flags, PP/BHP, maximum E.C., the versions a car is new in |
| `POST /api/car-info` | `{car, ec_level?, acquisition?, restoration?}` | Legal stages, fusion slots/grades, progression and tuning criteria |
| `POST /api/jobs` | Request or envelope below | `{id}` immediately, HTTP 200 |
| `GET /api/jobs` | None | `{jobs, running}`; recent summaries and running job ID |
| `GET /api/jobs/ID` | Optional `?since=N` | Detail, incremental events, result/error, queue position |
| `POST /api/jobs/ID/cancel` | `{}` | `{ok: true}` or 404 for missing job |
| `POST /api/jobs/ID/finish` | `{}` | `{ok: true}` or 404. A running job skips its remaining search and ends as `done` with the best complete result found so far; the result carries `finished_early: true` and is not written to the result cache |
| `POST /api/jobs/ID/delete` | `{}` | `{ok: true}`; removes a finished job from Recent runs and its saved history record (the trash icon of the web UI). 409 while it is queued or running (cancel it first), 404 for a missing job. Its cached result stays |
| `POST /api/jobs/clear` | `{}` | `{ok: true, removed: N}`; removes every finished job from Recent runs and its history record (**Clear all** in the web UI, a second click confirms); queued and running jobs and the cached results stay |
| `GET /api/ui-settings` | None | `{local: true, settings}` for a client on the server's own device, else `{local: false}` |
| `POST /api/ui-settings` | `{set: {key: value}}` | `{ok: true}`; merges into `motion_csr_ui.json` (null removes a key); 403 for other devices |
| `POST /api/optimize` | Same as `/api/jobs` | Blocks through queue and computation, returns final result with `job_id` |
| `GET /api/theme` | None | Current theme configuration |
| `GET /api/assets` | None | Asset versions, refresh state/progress and last report |
| `POST /api/assets/refresh` | `{force?: false, wait?: false}` | Start refresh; `wait: true` waits for completion and returns asset state |
| `POST /api/server` | `{scope?, port?, threads?, channel?, online?, install?, stop?}` | Local clients only; changes settings (`channel`: `stable` or `nightly`, the update channel; `online`: the online cache on or off), installs the downloaded update and restarts (`install: true`), or stops serving |

Server scope accepts `local`, `network`, and the legacy alias `private`. The server-control API accepts ports 1024–65535. A null/non-positive thread setting resets its default to automatic. After a scope/port change, consult the new URL; an accepted response precedes the listener change.

Job envelope:

```json
{
  "request": {"car": "Mini_CooperS_2014", "goal": "quarter_mile"},
  "threads": 4,
  "no_cache": false,
  "report": true
}
```

`threads`, `no_cache`, and `report` belong beside `request` in an envelope. A bare request may also contain them at its top level. Defaults: app thread setting, cache enabled, report enabled. `no_cache: true` bypasses both cache reads and writes.

### Asynchronous jobs and progress

States: `queued → running → done`, or `error` / `cancelled`. Jobs execute serially, although each optimizer job can use many CPU threads. New work waits during an asset refresh. Completed (`done`) jobs whose result is in the result cache are saved to `history/<id>.json` in the data folder and reloaded at the next start, so the history and job IDs survive restarts. Failed, cancelled, `Finish now` and `no_cache` runs are kept in memory only and are gone after a restart. The newest 50 jobs are kept. A reloaded job has its request and result but no progress events.

A history entry is shown only while its result is still in the cache and up to date. The launcher checks this at start-up, after every game-data refresh and after a change of the data selection: it asks the optimizer to answer each entry's request from the cache only (`--cache-only`, every hit is replayed exactly). Because the cache key contains the engine and the car's performance fingerprint (below), an entry is removed only when a metadata or asset update changed that car's inputs, when the car was removed, when the data selection gives the car different data, when a new version changes the simulation code (see the engine fingerprint below), or when the cache was cleared. Entries of cars an update did not touch stay. A failed check removes nothing.

**Per-car performance fingerprint (2026-10-15, name-free since 2026-11-13).** The result-cache key holds, besides the engine fingerprint, a per-car fingerprint of every input the engine takes for that car, taken from the parsed data exactly as the engine consumes it: the car JSON as the engine reads it, the points of the curves it references, its fusion capability, its CarTuningData weights, the tuning-unlock criteria and PhysicsMetadata PP/EVO tables, all fusion profiles and its matching CarFusionData rows, its progression inputs (pricing rows, resolved milestone scheme, reward substitutions, rarity ladders, `index.json` tier) and its hypermod eligibility in each track condition. File formatting and unrelated rows do not matter, so an update only invalidates the cached results of the cars it changed (6.7.1 → 6.8.0 metadata: 21 of 1276 cars), and a data selection that gives a car the same inputs shares its cache entries. `csr2-optimize --data-fingerprints` lists the older name-bound per-car fingerprints (which cars an update touched).

**Cars with identical performance (2026-11-13).** The fingerprint leaves out the car's own name (in its key, its upgrade IDs and its curve names) and the car fields the engine never reads: sound, livery, number plate, showroom and unlock flags, debug rows, Unity path IDs, and the car-list labels manufacturer, drive type and advertised bhp. A unit test fails if engine code starts reading one of these fields. Cars with the same fingerprint, such as the Revuelto, Revuelto SS1 and SS2, race bit-identically for every build, tune, input, frame rate and track condition and have the same build domain, so a result computed for one is a cache hit for all of them: it is replayed exactly on the requesting car and returned under that car's name: a job for a twin of a car you already ran finishes at once with `cached: true`. The CSR2 6.9.0 data has 73 such groups (160 cars), listed in [CAR_TWINS.md](CAR_TWINS.md); `csr2-optimize --twins` prints the groups of the current data. Copies that share the car file but not the fusion parts, fusion profile or tuning weights (many Reward / Recycled pairs) are not twins: they differ once fusions are fitted or a PP limit applies.

**Engine fingerprint: the simulation only (2026-12-19).** The engine part of the key is a SHA-256 over what can change a result: the simulation's source files, the `Cargo.toml` entries of the crates it uses (libc, libm, rayon, serde_json), their locked versions with their dependencies, and the release profile. The files that cannot change a result are left out: the launcher and its windows, the optimizer's command line, game-data download and Unity asset reading, web UI car information, the firewall rule, folder lookup, CPU topology, the utilization trace, the cache store and the package version (the list is `engine/csr2-core/engine_scope.rs`; a test fails when a simulation file starts using one of them or a crate outside the list). Line endings do not count. So a new version that only changes the launcher, the web UI or the downloader keeps every cached result; any change to the simulation drops them all. `csr2-optimize --cpu-info` shows the fingerprint.

**Cache storage (2026-12-19).** The results of one engine are one file, `cache/results-v2-<first 16 hex digits of the engine fingerprint>.pack`, written append-only: each record is a marker, its length, the SHA-256 of its key, a CRC-32 and the result as compact JSON compressed with raw deflate and a preset dictionary built into the optimizer (`result_cache_dictionary.txt`). The key is identified by its 256-bit hash; a damaged record fails its CRC and is skipped (a write cut off by a crash loses only that record), and every hit is still replayed exactly before it is returned. Removing an entry appends a removal record. The first write of a new engine deletes the files of older engines, which can never hit again. Compared with the first format (one JSON file per entry, with its whole key), the same 379 results take 45 KB instead of 721 KB (about 1.5 MB on disk at 4 KB per file). The first format is not read; `tools/result_cache/convert` converted the existing cache once and is not part of the application.

**Online result cache (2026-12-19).** Full build searches are also shared through an online relay (`relay/`, a Cloudflare Worker with a D1 database; its README has the set-up). On a local miss the optimizer asks the relay once (a few seconds at most) and replays the answer exactly before it uses it: a result that does not reproduce bit for bit is dropped and the search runs here. A hit is kept in the local cache. A search computed here is sent to the relay in the background with its full cache key; a downloaded result whose replay failed is reported. Everyone may submit and look up, and every check is automatic: a result is served as soon as its first sender submitted it (2026-12-21; the replay catches a wrong one), senders who compute the same search add their votes to the same result (the engine is deterministic: the same search gives a byte-identical result on every computer and with any thread count; checked with 16, 3 and 1 threads), the best of several results for one search is served, a result reported by as many senders as computed it is withdrawn, and a daily job deletes results nobody used for 60 days (an old simulation version, car data a game update changed). The developer's administrator token makes a result trusted at once; the optional audit tool (`tools/online_cache/audit`) recomputes untrusted results. Fixed builds, the per-build `cold` entries and the race caches stay local. Without network or when the relay fails, the run continues offline after the first failed lookup. Sent: the cache key (engine fingerprint, the car's performance fingerprint, the request with the car name replaced) and the result; nothing else. Settings: the **Online cache** switch of the launcher window (console: **W**; the web UI's connection menu on the host computer or phone), saved as `online_cache` in `motion_csr.json` (below); the optimizer alone reads `CSR2_ONLINE_CACHE` (relay URL), `CSR2_ONLINE_UPLOAD=0` (look up only) and `CSR2_ONLINE_TOKEN` (administrator token), which the launcher sets from those settings. Measured with a local relay (2026-12-19, when a second sender was still required): a Mini Cooper S build search took 271 s; once a second sender had submitted the same result, a third user with an empty cache got it in 0.20 s, identical apart from `cached` and `sec`; a falsified result confirmed by two fake senders (a better time than the real one) was rejected by the replay, reported, and the search computed locally.

Job detail contains `id`, `state`, `request`, `events`, `next`, `best`, `result`, `error`, `elapsed`, and `queue_position`. Queue position is zero-based or null when not queued. Start polling with `since=0`, consume the events returned, then pass `next` as the next cursor. Retained progress events are bounded; store them in your client if you need a complete log. An improving `best` is provisional until `state` is `done`.

PowerShell example (server already running):

```powershell
$base = 'http://127.0.0.1:4444'
Invoke-RestMethod "$base/api/status"
$cars = Invoke-RestMethod "$base/api/cars"
$body = @{request = @{car = 'Mini_CooperS_2014'; goal = 'quarter_mile'}; threads = 4} | ConvertTo-Json -Depth 10
$submitted = Invoke-RestMethod "$base/api/jobs" -Method Post -ContentType 'application/json' -Body $body
$cursor = 0
do {
    $job = Invoke-RestMethod "$base/api/jobs/$($submitted.id)?since=$cursor"
    $job.events
    $cursor = $job.next
    if ($job.state -in @('done', 'error', 'cancelled')) { break }
    Start-Sleep -Milliseconds 500
} while ($true)
if ($job.state -eq 'done') { $job.result } else { throw "Job ended: $($job.state): $($job.error)" }
```

To cancel: `Invoke-RestMethod "$base/api/jobs/$($submitted.id)/cancel" -Method Post -ContentType 'application/json' -Body '{}'`.

### Blocking calls and errors

`POST /api/optimize` returns HTTP 200 plus the result on success, 400 with `{error, job_id?}` on failure, or 409 on cancellation. Validation can occur after asynchronous submission: HTTP 200 plus a job ID does not guarantee that a request is valid.

Other responses include 400 for malformed JSON/invalid car information, 403 for remote server controls, 404 for missing routes/jobs, 405 for unsupported job actions, 500 for internal/query failures, and 503 for remote requests while switching to local-only access. Check the response body, not only the status. Asset refresh can return HTTP 200 with errors/warnings inside its last report.

A long blocking call may exceed a client's timeout; losing the HTTP connection does not itself cancel queued/running work. Use asynchronous submission/polling for long searches and save the job ID rather than blindly resubmitting.

## Native command line

Run the following from the project root after building. The optimizer uses the data folder (see *Settings and game data*) from any working directory; relative input/cache paths still refer to the caller's working directory. Prefer standard input for JSON in PowerShell to avoid Windows native argument-quoting issues:

```powershell
& '.\optimize.exe' --cpu-info
& '.\optimize.exe' --list-cars
Get-Content -LiteralPath '.\request.json' -Raw | & '.\optimize.exe' --threads 4 --report -
```

Save one of the request examples as `request.json` in the project root before the final command. The optimizer emits result JSON on stdout and progress on stderr. No web server or Python wrapper is required.

| Option | Purpose |
|---|---|
| `-` | Read one request JSON from stdin |
| `--batch FILE` or `--batch -` | JSON-lines requests to JSON-lines responses |
| `--threads N` | Worker count; otherwise request `threads`, `CSR2_THREADS`, or automatic |
| `--report` | Include human-readable replay report |
| `--full` | Retain detailed `history` and `piped` output |
| `--quiet` | Suppress progress |
| `--progress-json` | Emit JSON progress events on stderr |
| `--no-cache` | Disable cache reads and writes |
| `--cache-only` | Return only a replay-verified cached result |
| `--cache-dir DIR` | Cache override; default `CSR2_CACHE_DIR` or `cache/` in the data folder |
| `--out DIR`, `--meta DIR` | Override extracted car and metadata locations |
| `--list-cars`, `--car-info '<JSON>'` | Discover cars / legal car state |
| `--twins` | Groups of cars with identical performance (they share every cached result, see [CAR_TWINS.md](CAR_TWINS.md)) |
| `--data-fingerprints` | Per-car game-data fingerprints (which cars an update touched) |
| `--cpu-info` | Show topology and selected CPU lane kernel |
| `--finalists N`, `--max-rounds N`, `--outer N`, `--margin X` | Advanced build-search policy; defaults 2 / 8 / 3 / 0.060 |
| `--precompute` | Populate cache for selected car/goal/acquisition combinations |
| `--cars all\|A,B`, `--goals G1,G2`, `--acquisitions gacha,shop` | Limit precompute scope |

Exit codes: **0** success, **1** failure/refused request, **2** usage, **3** cache-only miss. The CLI accepts an inline JSON request or stdin; a bare file path is not a single-request input mode. Use stdin redirection/piping or `--batch` as appropriate.

Cache hits are replay-verified before return; mismatches are invalidated. The production engine is CPU-based; historical GPU probes are research, not an acceleration switch for normal use. `CSR2_KERNEL=scalar` selects the scalar reference; `CSR2_LANES` overrides the lane variant for diagnostics (x86-64: `avx512x32`, `avx512x16`, `avx2x16`, `avx2x8`, `sse2x16`; ARM64: `neon16`, `neon32`; each build contains only its own architecture's kernels, the portable `portable16`/`portable32` only with `--features portable-lanes`). Ordinary use should retain automatic selection.

## Updates

Motion CSR checks GitHub for a newer version (2026-12-20): at start, every 6 hours and when the
channel changes, from the releases of [Nitro4CSR/MotionCSR](https://github.com/Nitro4CSR/MotionCSR/releases).
The requests send nothing about you (their User-Agent names the Motion CSR version). A newer
version of your channel is downloaded in the background, checked against the release's
`SHA256SUMS.txt` (a damaged or changed download is not installed) and kept in `update/` of the data
folder until it is installed:

- with the **Update** button: in the launcher window's **Updates** row, or in the web UI right of
  the logo (for the browser on the server's own computer or phone). If an optimization runs, the
  update waits until it ends. Motion CSR replaces its two programs and starts again with the same
  settings; a web page left open reloads by itself;
- or at the next start, before anything else.

What the check found is in the **Updates** row and in the web UI's connection menu (top left),
with the channel switch. If the automatic download fails (no file for this system, a checksum
that does not match, the program folder not writable), the reason is shown and **Update** opens
the download instead. On Android the app installs the update through Android's installer; see
[android/README.md](android/README.md#updates).

| Channel | Offers |
|---|---|
| Stable | Releases (`X.Y.Z`), made by hand when a version is ready |
| Nightly | Releases and the nightly builds: one for every change to the code (`X.Y.Z-nightly.N`, the next version and the number of changes since the last release), built and published automatically, not tested by hand |

A nightly sorts after the release it builds on and before the release it leads to: `1.2.3` <
`1.2.4-nightly.5` < `1.2.4`. Switching from Nightly back to Stable therefore offers nothing until a
release newer than the installed nightly exists. The version of the running program is in the first
log line, `GET /api/status` (`update.current`) and, on Android, the system's app info. A program
built from the source is a development build (`dev`): it never updates itself, and the check only
names the newest release of the channel. An update replaces only `MotionCSR.exe` and `optimize.exe`
(Linux: `MotionCSR`, `optimize`; macOS: `MotionCSR-macos`, `optimize-macos`) where they are; on
Windows the old ones are kept as `*.old` until the next start. Settings, the result cache, the
history and the game data stay in the data folder. To update by hand, close Motion CSR, replace
those files with the ones from the download and start it again.
Making releases: [RELEASING.md](RELEASING.md).

## Settings and game data

Launcher options: `--port N`, `--scope local|network`, `--threads N`, `--player-id ZID` (the CSR2 Player ID: checked by downloading the game metadata once, then saved; a failed check stops the start; a first-time setup without one in a terminal asks for it, a `--headless` one stops with a hint), `--no-browser`, `--stopped`, `--console`, `--headless`, `--no-update`, `--update-assets`, `--force`, `--workdir DIR`, `--optimizer PATH`, `--out DIR`, `--meta DIR`, `--cache-dir DIR`, `--state-dir DIR`. `--state-dir` keeps the user's state apart from the game data: `motion_csr.json`, `motion_csr_theme.json`, `motion_csr_ui.json`, `history/` and, unless `--cache-dir` is given, the result cache (`cache/`); the Android app uses it for `Android/media`. `--console` (Windows, Linux) uses the console launcher instead of the window, `--headless` runs without window or key controls; it does not by itself disable browser opening or updates. Example local unattended run with existing data:

```powershell
& '.\MotionCSR.exe' --headless --no-browser --no-update --scope local --port 4444
```

Configuration is `motion_csr.json` in the data folder. Fields are `port`, `scope`, `threads` (null = automatic), `open_browser`, `autostart`, `assets` (with `assets.player_id`, the CSR2 Player ID for the metadata service, set through the launcher; empty = not set, game data updates then skip the metadata) `updates` (`channel`: `stable`, the default, or `nightly`; see [Updates](#updates)) and `online_cache` (`enabled`, default true; `url`, empty = the built-in relay; `upload`, default true: send the build searches computed here; `admin_token`: the relay's administrator token, the developer's computer only). Launcher controls save changes here. Back it up before experiments. Theme configuration is `motion_csr_theme.json`: active preset, mode (`auto`, `light`, `dark`), palettes, fonts, and corner radius. Included presets (2026-11-24): Nitro Pink (default, #FF00FF), Ambitious Blue (#12273F), Bonk Red (#D0021F), Race Gold (#FFF100), Monochrome (#141418 / #f8f8fa: a grey scale, dark accent on light and light accent on dark), Feeps Turquoise (#D7F4EF), Crow Black (#535255), Caramel Orange (#FF4E0B), Hazard Green (#46F400), Slow Brown (#3F2D02), Chrome Violet and Toxic Violet, all on the same graphite neutrals except Monochrome. A colour that is too light (light mode) or too dark (dark mode) to read on the panels is used at the same hue with at least 3:1 contrast in that mode: Ambitious Blue dark #2f67a6, Race Gold light #9e9500, Feeps Turquoise light #2da48f, Crow Black dark #67666a, Hazard Green light #30a700, Slow Brown dark #845e04. The key `bg2` is the top bar, `accent2` the speed line of the Tweakers Paradise chart, `accent` the Optimize button, the logo and tab icon, the final time and the nitrous row, and `shadow` is used only by menus and notices. The theme file is written on first start and then left as it is: presets added by a later version appear in a new theme file (delete it to get the current default). The web UI's own choices (theme preset and mode, car-name format, FPS, the form, the run opened last) are kept in the browser and, for the browser on the server's own computer or phone, also in `motion_csr_ui.json` (`GET`/`POST /api/ui-settings`), so they survive a browser reset or an app update. Reload the web page after editing; per-browser theme choices can override defaults.

Both files are generated automatically on first launch and are intentionally absent from the cleaned project until then. A fresh start uses the executable's bundled defaults, including the fallback asset branch `6_9_2_Release` (used only when the Google Play version cannot be read at a first setup). Game data is downloaded and generated on first launch; previous optimization caches are not distributed.

**Data folder (2026-12-19).** Everything the application downloads or generates lives in one folder: `%APPDATA%\.motion_csr` on Windows, `~/.motion_csr` on Linux and macOS. It holds `data/` (`data/out`, `data/metadata`, `data/assets`), `cache/`, `history/`, `motion_csr.json`, `motion_csr_theme.json` and `motion_csr_ui.json`, whatever the working directory and wherever the executables are; the executables themselves only need each other. Development binaries under `engine/target` use the checkout root instead (its `data/` serves the tests and tools). `--workdir` selects another data folder; explicit `--out` and `--meta` paths override data locations for both setup and optimization. First-time setup runs even if `assets.auto_update` is disabled; `--no-update` requires existing data and reports a setup message if it is missing.

### Asset refresh

With game data installed, the start-up check runs beside the server (2026-12-24): the page opens at once, optimizations started meanwhile wait in the queue until the check is done, and open pages load the car list again if something changed. Only a first setup, `--force` or data that does not load make the start wait for the update. Refresh on startup is controlled by `assets.auto_update`; use `--no-update` to skip it once. The header button, U key, API, or `MotionCSR.exe --update-assets` runs an update on demand. `--force` redownloads during update-only mode. The updater uses the system `curl` and internet access (the Android app, which has no curl, its own HTTPS client: the `builtin-http` build feature).

Which game versions are installed is decided by three sources (2026-12-21, see [Three-stage game data](#three-stage-game-data)): the **Google Play version** of CSR2 (`assets.versions_url`, default `game_versions.json` on the repository's `game-versions` branch, which the repository's hourly *Game versions* workflow keeps up to date; it samples 20 Google Play sessions so a staged rollout is seen as soon as it starts), the **active OTA** of that version (`FeatureKillswitches.ExplicitDataBranchName` in its game metadata; empty when none is active), and the **release pointer** (`assets.branch_url`), which names the version Zynga is preparing. `assets.branch` is the branch used when nothing else answers, and `assets.release` an optional manual override of the Google Play version. Versions `X.Y.8N` are the over-the-air database updates of the X.Y release (`X.Y.81` = `…_OTA_1`, `X.Y.82` = OTA_2); the metadata service never serves them, so an OTA's metadata is requested as the Google Play version (OTA_1 of 6.9.0 is release 6.9.81, its metadata 6.9.0). Releases are ordered by branch (X.Y.Z, then the OTA number), not by asset database number: 6.9.0's OTA_1 has database 36255, the later 6.9.2 release 36254. Cars whose game metadata is not there yet (no CarPricing row in any selected metadata stage: a new car whose metadata release is not out or did not download, the rc9 bug's "cars without stars") are still installed, but marked **data incomplete**: in red in the car picker, with a note under the selected car and a badge on its results, and as `incomplete: true` in the car list and car info. Their stars, E.C. levels, fusion profiles and pricing-dependent values are missing and their tuning may use defaults, so their results can change once the data arrives. The update report lists them (`cars_incomplete`, and a log line). An explicit `release` override is always honored. Read the actual update report for which versions were installed.

Cars that a new car bundle no longer carries (unreleased or pulled cars) but the installed game metadata still lists stay selectable: their previous car file, index row and torque curves are kept, and the update report counts them as kept instead of removed. Cars without localised names show their database name split into words.

Each update also downloads the community world-record list (`assets.records_url`, default: `JessWR.json` of [CSR2WorldRecordsDB](https://github.com/Nitro4CSR/CSR2WorldRecordsDB)) into `data/assets/world_records.json`; a failed download keeps the previous list. Records are 1/4 mile times for T1-T3 cars and 1/2 mile times for T4/T5 cars, so the web UI shows the record only for that goal, next to the result, for the result's car state (**Driver**, **Record ET** linking to `SHIFT Links` when there is one, and the record's build note; the card credits the community's [CSR2 World Records Spreadsheet](https://docs.google.com/spreadsheets/d/1aImd3eqiovM4rzTF3mCHeq6i6OWipcIEuyx39MW7wx0/edit?gid=1843590365#gid=1843590365)): `<car>` rows are E.C. level 0, `<car>_EC` rows the E.C. level they name, `<car>_UR` rows unrestored. The record is shown only when the saved run allows the full Stock–Stage 6 range for every upgrade and leaves every fusion slot to the optimizer (none required or locked). A record with a time and a shift-pattern link but no driver shows the driver as *offline*; records with neither are not shown. The car list API carries them as `wr: {base, ec, ur}`.

**Super rarity from E.C. milestones (2026-10-27).** Some cars (the TNR tuner cars and the LP
Classic cars, 35 in 6.8.0) become super rare at an E.C. milestone: their milestone scheme has a
SuperRarityStarUpgrade reward (type 36; in the game `CarGarageInstance::UpgradeToSuperRarityStar`
sets `IsSuperRarityAchieved`, which `get_IsSuperRare` reports whatever the base rarity). The car
picker shows "PS from EC" for them (the level is in the tooltip), the selected car and the result header show the super-rare
stars from that E.C. level on, and the API carries `super_rare_ec` (car list and car info) and
`super_rare` for the requested E.C. level (car info). Physics and results are unaffected.

**New cars (2026-12-23).** The metadata block `NewCarsInThisAppVersionList` names the cars that are
new in a game version. The "New cars" list joins the blocks of the selected game-data stages
(Upcoming / Current / Fallback), and every car in it is tagged with its version. OTA versions are
written as players know them: 6.9.81 is "6.9.0 OTA1", 6.9.82 "6.9.0 OTA2" (also in the game-data
selection). A car that several stages list gets the oldest one's version, the one that brought it:
the service answers 6.9.0 and 6.9.2 with the same 19 cars, which came with 6.9.0 OTA1. A fallback
stage from before the block was used gets it at the next game-data update (`src/new_cars.rs`).

**Event milestone schemes (2026-12-08).** Since 6.9.0 the game ships the milestone scheme of an
event car with the event's metadata, not in the CarMilestoneData block: the Legends Forever cars
(Chevrolet_CorvetteC2StingrayLPClassic_1965, Nissan_SKYLINE2000GTRLPClassic_1972,
Dodge_ChargerRTLP_1969) name schemes `LegendsForever_<car>` in CarPricing that the block lacks, so
Motion found no milestone data for them ("KeyError: milestone scheme …"). Motion merges the
schemes the game release defines in its event metadata into the block wherever the block has no
scheme of that id (the block stays authoritative; `src/event_milestones.rs`, built-in
`data/milestone_schemes/6.9.0/event_schemes.json`, extracted from the APK with
`tools/re/event_milestone_schemes.py`). This drives E.C. levels, fusion slots, rarity and super
rarity of those cars; `car_fusion_capability.json` gets their scheme's profile grants at the next
data update.

Downloaded sources are CarMetadata and Localisation_EN bundles plus seven metadata blocks: CarFusionProfileData, CarFusionData, CarTuningData, PhysicsMetadata, CarMilestoneData, CarPricing, AftermarketConfig. Optional blocks, requested separately (a missing one keeps the built-in 6.8.0 copy, identical in 6.9.0 and 6.9.1): TrackConditions, TrackConditionDebuffStatsConfig, HypermodConfig, and (2026-11-28) CareerRaceEvents and ECBConfig, which name the high-stakes prize cars, and (2026-12-23) NewCarsInThisAppVersionList (no built-in copy; without it the "New cars" list is empty). Prize cars: each tier's crew-boss prize (`WinACarEvent`) and the Elite Crew Battle `HSCECBCars`. The game gives these with a High Stakes car source and shows them as super rare (purple) although their pricing entry is not; Motion's car list and car info do the same (`src/prize_cars.rs`; built-in list `data/prize_cars/6.8.0/prize_cars.json`). The updater rebuilds car records, sampled source information/index, fusion capability, and localized names. It stages data, keeps rollback data for what it changes (copies of the derived files and the fallback and upcoming car data, the originals of the car files it replaces or deletes, and the previous metadata tree, moved aside), and load-checks every car in parallel; if installation makes a car fail to load, it rolls back. The update log ends with `install steps: …`, the time of each install step. `GET /api/assets` exposes progress, versions and errors; `/api/status` exposes `data_epoch` after refreshes.

Load checks validate compatibility with the builder; they do not re-certify changed game physics against a new game binary. For reproducible research, keep the game binary, data snapshot, and result together and disable automatic updates for that run.

### Three-stage game data

Motion CSR keeps the game data of up to three game versions (2026-12-21; two before), each with
its metadata and its car data:

| Stage | Which version | Example (2026-12-21) |
|---|---|---|
| **Upcoming** | the version the release pointer names, when it is a later release than current and its asset database is newer; none when the pointer and Google Play agree | none (2026-12-22) |
| **Current** | the Google Play version, or its active OTA update | 6.9.2 (`6_9_2_Release`, database 36254) |
| **Fallback** | the version that was current before; on a fresh installation, the release before current when the release pointer still names it (else, under an OTA, the OTA's base data) | 6.9.81 (6.9.0 OTA_1, database 36255; metadata 6.9.0) |

How the stages move:

| What happens | Result |
|---|---|
| Nothing changed | Current and upcoming are refreshed in place (only changed blocks and bundles are downloaded); the fallback is kept |
| Zynga prepares another version instead (the pointer names 6.10.0 in place of 6.9.3) | 6.10.0 replaces 6.9.3 in the upcoming slot; current and fallback stay, since 6.9.3 never went public |
| A version goes public on Google Play (6.9.3, or 6.10.0) | It becomes current, the old current becomes the fallback (its metadata and car data move, nothing is downloaded for it), the old fallback is deleted |
| A new OTA of the current version (OTA_2: 6.9.82) | A new current release: the same rotation |
| The upcoming version's metadata cannot be downloaded | Upcoming is left out (logged); the update goes on |
| Fallback folder or a required block is missing | Downloaded again for its version |
| Force refresh | Re-fetches every installed stage |
| A lookup is down (Google Play list, release pointer, OTA setting) | The installed version of that stage stays |
| Download is incomplete, invalid, or fails | Keep the installed stages and their tracker; report the failure |
| Installation fails the car load checks | Restore every stage, the tracker and the derived data from the rollback backup |

An installation from before 2026-12-21 (two stages) has its stages worked out again at its first
update, never rotated: the version it had installed as current does not become the fallback.

```text
data/metadata/
  upcoming/      the upcoming version's blocks (when there is one)
  current/       the current version's blocks
  fallback/      the fallback version's blocks
  versions.json
```

`versions.json` records, per stage, the metadata version it downloads (`current`, `fallback`,
`upcoming`: versions the metadata service serves, never an OTA's `X.Y.8N`), and under `stages`
what each stands for: `release` (6.9.81), `metadata`, `branch` and `database`. It also contains
`hashes.<stage>`, keyed by metadata block name, for incremental downloads, and the data
selection. Keep this tracker with the folders; it is runtime data, not disposable launcher
settings. `--meta` should point to `data/metadata`, not one stage. A legacy flat directory is
still readable and is migrated on its first successful refresh.

**Data selection.** The checkboxes under *Game data* in the top bar's *Simulation settings*
choose which stages are in use, for both the metadata and the car data: any of **Upcoming**,
**Current** and **Fallback**, each shown with its version (a stage that is not installed is
greyed out; Upcoming is hidden while there is none). The newest ticked stage that has a car or a
record wins; older ticked stages fill in what it lacks. The default is **Current + Fallback**.
At least one stays ticked. It works without any information from the game client.

The selection is stored in `versions.json` as `data_mode` (`current+fallback`;
`both`, stored by earlier versions, reads as current+fallback), survives updates, and is shown in
the API status (`data_stages`, with the installed stages and their releases in `data_available`).
It can also be set with `POST /api/data_mode {"stages": ["upcoming", "current"]}`. A car's cached
results are shared between selections that give it the same inputs and kept apart where they
differ (performance fingerprint).

**Car data on disk.** `data/out/cars`, `index.json` and `curves.json` always hold the complete
current CarMetadata bundle. `data/out/fallback/` and `data/out/upcoming/` hold the other stages as
deltas against it:

- the stage's full `index.json`;
- `cars/` with only the cars whose content differs from the current ones, or that current does
  not have;
- the curves those files use, under `fb:` (fallback) or `up:` (upcoming) ids. Cars are compared
  by curve content, because bundles number their curves differently. A field only the newer bundle
  has (such as 6.8.0's `HypermodEnabledCar`) does not count as a difference.

(Measured for 6.7.1 against 6.8.0: 4 cars, under 1 MB.)

The deltas are maintained automatically:

- **A new current version** makes the old current car data the fallback and drops the old
  fallback.
- **A same-version bundle update** first saves the fallback data of every car it changes or
  removes, so the fallback view stays exact.
- **The upcoming delta** is computed again whenever the current or the upcoming bundle changes
  (the upcoming bundle is kept in `data/assets/upcoming/`), and removed when nothing is upcoming.
- **A car that no stage has** is deleted from the data cache.

Car names come from the newest stage's Localisation_EN bundle, so upcoming cars have theirs.

For each metadata table, the newest selected stage's car records win. If that car has no entry
there, the next selected stage supplies its records. If no selected stage has the car, existing
generic/tier/native defaults still apply. Records are kept whole: old fields are not blended into
a newer record. Fusion substring matching preserves the stage order, then generic defaults.
Missing referenced fusion profiles and progression schemes can also be supplied by older stages;
global physics settings and positional arrays come from the newest selected stage.

The same resolution applies to simulation, tuning weights, fusion effects, progression, generated
fusion capability (computed for every car of every stage), and web car information. Effective
metadata participates in the car-scoped optimizer cache fingerprint, so changed stage values
cannot reuse incompatible cached results.

`GET /api/assets` returns the stages under `state.metadata_versions`:

```json
{
  "current": "6.9.2",
  "fallback": "6.9.0",
  "upcoming": "6.9.3",
  "data_mode": "current+fallback",
  "stages": {
    "upcoming": {"release": "6.9.3", "metadata": "6.9.3", "branch": "6_9_3_Release", "available": true},
    "current": {"release": "6.9.2", "metadata": "6.9.2", "branch": "6_9_2_Release", "available": true},
    "fallback": {"release": "6.9.81", "metadata": "6.9.0", "branch": "6_9_0_Release_OTA_1", "available": true}
  },
  "current_available": true,
  "fallback_available": true,
  "upcoming_available": true
}
```

Refresh reports identify changed blocks as `current/CarTuningData.meta`,
`upcoming/CarTuningData.meta` or `fallback/CarTuningData.meta`; `versions.json` is included when
tracking changes. Download hashes stay in the local tracker and are omitted from API status. The
implementation is in [metadata lookup](engine/csr2-core/src/metadata.rs),
[stage car data](engine/csr2-core/src/car_fallback.rs) and
[asset refresh](engine/csr2-core/src/game_assets.rs); the Google Play check in
[tools/game_versions/check.py](tools/game_versions/check.py).

## Troubleshooting

| Symptom | Action |
|---|---|
| Page does not open | Read launcher's URL/status; ensure server is started; check startup asset progress; try `--no-update` with existing data |
| Address already in use | Choose another port (Port + Apply in the window, C in the console, or `--port`); a running server stays on its current port. Don't run two launchers on the same address |
| Phone cannot connect | Select Network; use LAN URL; check same-network reachability and firewall |
| `optimizer not found` | Keep the tree intact or rebuild; expected `engine/target/release/csr2-optimize.exe` |
| Cannot find game data | Keep `data` with the executable, or supply `--workdir` / `--out` / `--meta` |
| Offline Cargo build fails | Confirm the toolchain/linker; first build online so Cargo can download the locked dependencies |
| Unknown car | Retrieve current `/api/cars`; use internal ID, not a localized display name |
| Illegal stages/fusions/E.C. | Inspect `/api/car-info` for the same acquisition/E.C./restoration state; check the stage numbers (0 = Stock … 6 = S6) and prefix rules |
| No feasible result | Relax rating/build/tune constraints; a legal build need not meet every requested rating limit |
| Tune limit unexpectedly has no effect | Check that the slider is unlocked and that API units are integer hundredths for nitrous/tyres |
| Slow or apparently queued request | Check job state, queue, and asset refresh; certification/build search can be expensive; use async API |
| API timeout | Save/poll existing job ID; timeout is not cancellation |
| Result shows the badge "tune best found" instead of "tune proven" | The search stopped before its final tune check settled (for example "finish now"); the result is still exact, only not proven |
| Update warnings/rollback | Inspect `/api/assets` last report; continue with retained data or correct release/network settings |

## Project layout and maintenance

### Optimizer performance

The optimizer keeps the full search coverage and race arithmetic when reducing memory use:

- Common shift/NOS control keys are stored inline in the race memo tables. Long control sequences and unusual frame values use a lossless fallback.
- Parallel search branches share immutable snapshots of existing memo entries, with private writes. Starting another branch no longer copies every cached control vector.
- Simulation batch preparation uses fixed-size temporary control arrays instead of allocating arrays for every candidate. Shift sorting and duplicate removal retain their original behavior.

These are general changes for all cars, not special cases for a benchmark car. Wide tuning/build searches can still be expensive; the search budget and accuracy settings have not been reduced. Existing thread and result-cache settings work as before. A rebuilt engine has a new cache fingerprint, so old result-cache entries are not reused on its first run.

Use `optimize.exe --no-cache --report` for fresh performance comparisons, with identical game data, requests and thread counts. Compare the complete result apart from its `sec` timing field, including controls, launch, tune, build and replay report. See [performance measurements](PERFORMANCE.md) for the measured changes and limitations.

### Source and release layout

The project contains the Rust workspace (`engine`), embedded web assets, build scripts, and current usage documentation. Cargo resolves dependencies using the committed lockfile; no vendored dependency tree or Python installation is needed.

Keep both executables and `data` together for a release. Git ignores `engine/target`, local executables, generated settings, optimizer cache, downloaded ASTC bundles, updater state and rollback backups. Historical research and Python clients are maintained separately outside this project.

For native development checks, from `engine` run `cargo test --release --locked -p csr2-core --lib`. The GitHub workflow builds the executables and runs native unit tests. Historical ARM64/differential suites are not part of this application checkout.

### Implementation references

See [server/launcher](engine/csr2-core/src/bin/motion_csr.rs), [web view](engine/csr2-core/web/index.html), [CLI](engine/csr2-core/src/bin/csr2_optimize.rs), [request processing](engine/csr2-core/src/optimizer_request.rs), [build restrictions](engine/csr2-core/src/build_domain.rs), [reports](engine/csr2-core/src/report.rs), and [asset updater](engine/csr2-core/src/game_assets.rs).


## Tweakers Paradise

Choose a car and click **Tweakers Paradise**, or open it from the top-right of an
optimizer result to import that exact setup. The separate page reruns your selections
as you change them; it never optimizes your build, tune, launch or shift pattern.

Choose each upgrade and check individual fusion slots. Adjust final drive, NOS and tyres
at their legal increments. Type a launch RPM to snap to a reachable launch, or select an
exact reachable state (for each RPM the most natural program of the launch table, *Launch path*).
The page uses the frame rate of the **FPS** selector in the header (an imported result keeps its
own). At 30 FPS it also has an **Input phase** selector; shift and nitrous frames then move onto
that phase's input frames (sliders step onto the grid, an off-grid frame goes to the next one),
and changing the phase or the frame rate picks the launch again.
An imported launch is checked with the optimizer's launch legality. Use one shift slider per gear, with −1 for unused gears. Green is frame
0 and 60 frames are one second. Sliders enforce the first and subsequent clutch delays;
disabling a gear disables later gears, and moving a shift later moves following shifts
when necessary to maintain the clutch gap. Leave the nitrous frame blank to disable it.

The live result lists the inputs that actually took effect, any ignored shifts, and launch
throttle instructions. A run that cannot reach the goal within 30 simulated seconds is
shown as “Did not finish.” **Start from dyno** resets to maximum legal upgrades, all fusions,
the car’s default tune and dyno control frames, with launch RPM snapped to a reachable state.
**Use optimizer result** imports the last displayed optimizer result, including its car state
and manual launch when applicable. Selecting another launch switches it to auto launch.

The race graph plots RPM (left axis) and speed (right axis) against frames. Select km/h or mph;
hover over the graph or use its frame inspection slider to read exact values. Dashed markers
show shift and nitrous input frames. Expand “Actual shift pattern” (shifts and nitrous) for the event table.
