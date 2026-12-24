# Motion CSR HTTP API

Base URL: the address shown in the Motion CSR window, by default `http://127.0.0.1:4444`. In
network scope, other devices use `http://<pc-ip>:4444`.

All bodies are JSON. CORS is open, so browser pages served from elsewhere can call the API too.
Jobs run one at a time; later jobs wait in a queue. Use any HTTP client; the application has no Python dependency.

## Optimizer request

```json
{
  "car": "Mini_CooperS_2014",
  "goal": "quarter_mile",
  "acquisition": "gacha",
  "ec_level": 0,
  "restoration": "restored",
  "stage_caps": {"ENGINE": 5},
  "stage_mins": {"TRANSMISSION": 4},
  "fusion_required":  [["TRANSMISSION", 3, 0]],
  "fusion_forbidden": [["NITROUS", 5, 1]],
  "pp_min": 400, "pp_max": 520, "evo_min": null, "evo_max": null,
  "tune_limits": {"final_drive": [3.0, 4.5], "nitrous": [40, 100], "tyre_pressure": [0, 100]}
}
```

Only `car` and `goal` are required.

* **Goals:** `quarter_mile`, `half_mile`, `zero_to_60`, `zero_to_100`, `quarter_speed_trap`,
  `half_speed_trap`.
* **Stages:** the number of upgrades fitted: 0 = Stock, 1 = S1 … 6 = S6, in requests and results
  (`stages`, `stage_caps`, `stage_mins`, and `/api/car-info`'s legal `stages`).
* **Fusion slots:** written `[CATEGORY, stage, slot]` with the same stage numbers (1 = S1 … 6 = S6;
  Stock has no fusion slots) and slots counted from 0: `["ENGINE", 1, 0]` is the first slot of
  Engine S1. Categories: `ENGINE`, `TURBO`,
  `INTAKE`, `NITROUS`, `BODY`, `TYRES`, `TRANSMISSION`.
* **Fixed build:** add `"stages": {every category: stage}`, and optionally
  `"fusion_prefix": {"CAT": [slots fused at S1, S2, …]}`.
* **Tune limits:** final drive is the in-game ratio (0.01 steps). Nitrous and tyre pressure are given
  in hundredths of the save-game value, 0–100: 96 means 0.96. The web page shows them as
  0.00–1.00.
* **Frame rate:** `"fps": 30` (default; the game renders races at 30 FPS and reads the buttons once
  per rendered frame, so inputs act on every other physics frame) or `60` (legacy, an input on
  every frame). The result carries `fps`, `input_phase` (1: green is the first physics step of its
  rendered frame, inputs on odd race frames; 0: the second, even frames) and
  `other_input_phases`. See *Frame rate* in USAGE.md.
* **Race type:** `"race_type": "casual"` (test runs) or `"competitive"` (leaderboard runs, online
  races, showdowns). Absent: `competitive` with `"launch_mode": "manual"`, `casual` otherwise.
  At 30 FPS a casual race always starts in input phase 1, so only phase 1 is solved
  (`other_input_phases` empty); a competitive race can get either phase (random pre-countdown
  delay, network start), so both are solved and the better is delivered. The result echoes
  `race_type`. See *Race type* in USAGE.md.
* **Track condition (6.8.0):** `"track_condition": "rain:rain_1"` … `"rain:rain_5"`,
  `"hypermods": [{"id": "hm_tyres_rain", "level": 1-25}, {"id": "hm_body_rain", "level": …}]`
  (slot order), `"track_variance": "best" | "zero" | "worst"`. The result gains a
  `track_condition` block. `/api/cars` lists the conditions of the game data as
  `track_conditions: [{id, name, intensities}]` (intensity ids in game order; dry, the race
  without a condition, is not listed). See `TRACK_CONDITIONS.md`.

## Endpoints

| method | path | body / query | answer |
|---|---|---|---|
| GET | `/api/docs` | | this guide as a page (`/api` too); `/api/docs.md`: the Markdown text |
| GET | `/docs` | | the documentation: `/docs/guide`, `results`, `performance`, `help`, `api`; `/docs/<page>.md`: the Markdown text |
| GET | `/api/status` | | `{running, scope, port, url, lan_url, local_url, epoch, local_client, notice, data_stages, data_available, data_labels}`; `data_available`: the release of each installed data stage (6.9.81 for an OTA), `data_labels`: its name ("6.9.0 OTA1"); for the host computer also `update: {channel, current, text, download}` (see below) and `online: {enabled, note}` (the online result cache) |
| GET | `/api/cars` | | `{cars: [{id, name, names, stars, super_rare, super_rare_ec, tier, pp, bhp, manufacturer, ev, tuner, max_ec, new_in, incomplete, wr}], new_cars_versions, goals, categories}`; `tuner`: an Elite Tuner car; `new_in`: the game versions, newest first, whose new-cars list names the car (the last one brought it; empty: not new), among the selected data stages; `new_cars_versions`: the versions whose list is installed; `incomplete`: the car has no game metadata yet (no CarPricing row; its stars, E.C. levels and pricing-dependent values are missing); `super_rare_ec`: the E.C. level whose milestone makes a car that is not super rare at base super rare (null: none); `wr`: community world records `{base?, ec?, ur?}` of `{driver (null: offline), time, link, note, ec}` or null |
| POST | `/api/simulate` | exact simulation setup (see below) | `{setup, value, display, unit, finished, pp, evo, axes, reachable_launches, report}`; no optimization or cache |
| POST | `/api/car-info` | `{car, ec_level?, acquisition?, restoration?}` | legal stages, fusion slots and grades, E.C. range, tuning unlocks |
| POST | `/api/optimize` | request, or `{request, threads?, no_cache?, report?}` | **blocks** until done: the result (200), `{error}` (400), or cancelled (409) |
| POST | `/api/data_mode` | `{"stages": ["upcoming", "current", "fallback"]}` (any non-empty subset; or `{"mode": "current+fallback"}`) | `{data_mode, data_stages}`; the game-data stages in use (409 while a game data refresh runs) |
| POST | `/api/jobs` | same as `/api/optimize` | `{id}` right away |
| GET | `/api/jobs` | | `{jobs, running}`: recent jobs, newest first, each `{id, state, car, goal, queue_position, created, source, elapsed, display, error}` (`queue_position`: 0 = runs next, null when not waiting; completed jobs are saved and survive a restart) |
| GET | `/api/jobs/ID?since=N` | | `{state, events[N..], next, best, result, error, elapsed, queue_position}` |
| POST | `/api/jobs/ID/cancel` | | `{ok}` |
| POST | `/api/jobs/ID/finish` | | `{ok}`; a running job stops searching and ends as `done` with its best complete result so far (`finished_early: true`, not cached) |
| POST | `/api/jobs/ID/delete` | | `{ok}`; removes a finished job from the recent jobs and its saved history record (409 while it is queued or running: cancel it first); its cached result stays |
| POST | `/api/jobs/clear` | | `{ok, removed}`; removes every finished job from the recent jobs and its saved history record; queued and running jobs and the cached results stay |
| GET | `/api/ui-settings` | | `{local, settings}`: the web UI's settings kept for the server's own device (`local: false` and no settings for other devices) |
| POST | `/api/ui-settings` | `{set: {key: value}}` | `{ok}`; merges the keys (null removes one); server's own device only (403 otherwise) |
| GET | `/api/theme` | | the theme file |
| GET | `/api/assets` | | game-data state: versions, last update report, `running`, `progress` |
| POST | `/api/assets/refresh` | `{force?: false, wait?: false}` | download the newest game data (CarMetadata, Localisation_EN, metadata) |
| POST | `/api/server` | `{scope?: "local"\|"network", port?, threads?, channel?: "stable"\|"nightly", online?: bool, install?: true, stop?: true}` | host computer only; `channel`: the update channel; `online`: the online result cache on or off; `install`: install the downloaded update and restart (409 when none is ready) |

* **Job states:** `queued`, `running`, `done`, `error`, `cancelled`.
* **Updates (2026-12-20):** `update.channel` is the release channel (`stable` or `nightly`),
  `update.current` the running version (`dev` for a build from the source), `update.text` what the
  last check of GitHub's releases found (as the launcher window shows it), `update.ready` whether
  a newer version has been downloaded and checked and waits to be installed (`POST /api/server`
  `{"install": true}` installs it and restarts; the Android app installs its own, `update.android`),
  and `update.download` the newer version's file for this system when it could not be downloaded
  by itself, else null. Only the host computer gets `update`; the check runs at start, every 6
  hours and when the channel changes.
* **`report`:** default true. It adds `result.report` with:
  * `launch.actions`: frames before green, with RPM;
  * `shifts` and `nitrous`: frame, time, gear, RPM, km/h, mph; `frame`/`time` are the physics frame that applies the input, `input_frame`/`input_time` the frame to press on (`input_lead_frames` earlier, 1 at 60 fps; launch actions carry `input_frame` the same way; a manual launch has `launch_frame` (clutch let in after green with boost, or 0 for first gear on green), `first_gear_frame` and `launch_input_frame` (two frames before the let-in: the launch button is read as pressed, then let in; −1 for frame 1, −3 for a launch on green));
  * `race` and `dyno`: 0–100/0–200 km/h, 0–60/0–100 mph, and 1/4 and 1/2 mile time and speed;
  * `tune`: the in-game display.
* **Cache:** results are cached; `no_cache: true` forces a fresh computation. Cars with identical performance share their cached results (a result computed for one is returned, under the requested car's name, for its twins; see `CAR_TWINS.md`). Cached results stay valid until the simulation code or the car's game data changes (a version that only changes the launcher, the web UI or the downloader keeps them); the cache is `cache/` in the application's data folder (`%APPDATA%\.motion_csr`, `~/.motion_csr`). Full build searches are also looked up in and shared through the online result cache (`relay/README.md`); a result from it is replayed exactly like a local one and reported with `cached: true`; it is served only once two different senders computed exactly it.
* **Game-data refresh:**
  * Game data has up to three stages (`data/metadata/upcoming`, `current`, `fallback`, with
    `versions.json`): current is the Google Play version or its active OTA, fallback the version
    before it, upcoming a version in preparation. Lookups use the newest selected stage that has a
    car's records, then the older selected ones, then existing defaults.
  * Only a new current release rotates current into fallback (the old fallback is deleted); a
    replaced upcoming version never moves. Missing fallback blocks are fetched again on refresh.
  * `/api/assets` includes `state.metadata_versions`: `current`, `fallback`, `upcoming` (the
    metadata versions), `stages` (per stage `release`, `metadata`, `branch`, `available`),
    `data_mode` and the `*_available` flags. Tracking updates commit with the data; failed
    downloads or validation retain the installed stages. Changed effective metadata invalidates the cached results of the cars whose inputs it changed.
  * While a refresh runs, new jobs wait in the queue.
  * Updated data is checked before it replaces the old data. If any car stops loading, the update
    is rolled back.
  * `/api/status` shows `refreshing` and `data_epoch`. `data_epoch` increases after each refresh.
    It also shows `data_stages` (the selected stages, newest first) and `data_available` (each
    installed stage with the release it stands for, e.g. `{"current": "6.9.81"}`).
* **Car list:** each car has `names` with `short`, `medium` and `long` game names, plus `stars` and
  `super_rare`. `super_rare_ec` is the E.C. level at which a SuperRarityStarUpgrade milestone
  makes the car super rare (TNR tuner and LP Classic cars); `/api/car-info` reports `super_rare` for
  the requested E.C. level and `super_rare_ec`.
* **Incomplete cars (2026-12-16):** a car of the car database without game metadata (no CarPricing
  row in either metadata stage, e.g. a new car whose metadata release is not out yet) has
  `incomplete: true` in `/api/cars` and `/api/car-info`; the update report lists such cars as
  `cars_incomplete`.

## Examples

Network selection via `POST /api/server` also performs one-time firewall setup for the selected
port. Saved Network startup follows the same policy. Windows requests UAC for a Private-profile,
LocalSubnet-only inbound TCP rule named `MotionCSR-Webview`; Linux supports UFW with the active
private LAN subnet/interface and pkexec (or sudo). Local mode never creates a rule.
`/api/status` includes `firewall_rule_added` and `firewall_error`. Failed/cancelled elevation leaves
the persisted flag false. A true flag prevents all later recreation, including after manual deletion;
switching to Local or exiting never deletes the rule. Later port changes require manual firewall edits.

The web category name is **Transmission**, and the request key remains `TRANSMISSION`.
Both `Transmission` and legacy `Gearbox` metadata names are supported.

PowerShell (server already running):

```powershell
$base = 'http://127.0.0.1:4444'
Invoke-RestMethod "$base/api/status"
$request = @{car = 'Mini_CooperS_2014'; goal = 'quarter_mile'} | ConvertTo-Json
$job = Invoke-RestMethod "$base/api/jobs" -Method Post -ContentType 'application/json' -Body $request
Invoke-RestMethod "$base/api/jobs/$($job.id)?since=0"
```

Poll until `state` is `done`, `error`, or `cancelled`; pass the last `next` value as `since` for incremental progress. Only a `done` job has a final result. See the project usage guide for a complete polling example.

POSIX shell:

```sh
curl -s -H 'Content-Type: application/json' -X POST http://127.0.0.1:4444/api/jobs -d '{"car":"Mini_CooperS_2014","goal":"quarter_mile"}'
```

## Tweakers Paradise: exact simulation

`POST /api/simulate` replays one build and input sequence. Only `car` and `goal` are required.
With omitted settings it uses maximum legal stages, all fitted fusions, the default tune,
dyno shift/nitrous frames, and the closest reachable launch to the dyno launch RPM.
The returned `setup` is a complete editable request for the next replay.

Optional exact settings:

- `stages`: every category, 0 (Stock) through 6 (S6).
- `fusions`: individual `[CATEGORY, stage, slot]` triples. An empty list means no fusions;
  omitting the field means all fitted slots. Slots fill in order within a stage, as in the game:
  slot `i` requires slot `i-1`, and a selection with a gap is rejected.
- `tune`: `[final_drive, nitrous, tyre_pressure]`. The last two values range from 0 to 1.
  Values must lie on the returned `axes`; locked axes use their sole legal value.
- `launch`: a three- or five-segment physical throttle program. Select a `program` from
  `reachable_launches`, or import the optimizer's exact `launch`.
- `launch_mode`: `auto` (default) or `manual`, preserved for optimizer imports.
- `fps`: `30` (default) or `60`; `input_phase`: `1` (default) or `0`, at 30 FPS only. Import an
  optimizer result with its own `fps` and `input_phase`. At 30 FPS every button-press frame must
  lie on the phase's grid (even press frames for phase 1, odd for phase 0; `shift_limits` has
  `input_step: 2` and grid-rounded limits) and the launch program must follow the grid rules.
- `gear_frames`: one button-press frame per upshift, indexed as 1→2, 2→3, etc.
  Use -1 for unused gears; all following entries must also be -1. This takes precedence
  over `shift_frames`. `shift_limits` returns the gear count, first legal upshift frame,
  minimum gap between subsequent shifts, and maximum frame. Illegal clutch timing is rejected.
- `shift_frames`: legacy increasing, distinct **button-press** frames, 0 through 1798.
  An empty list means no shifts. Omit it to initialize the dyno schedule.
- `nitrous_frame`: button-press frame, or null to disable. Used with either frame list.

One frame is 1/60 second; a button press applies one frame later. This differs from the
optimizer's raw `controls` execution frames: subtract one and sort its shift entries when
importing. Nitrous remains the final control entry. Inputs that the game ignores are reported,
not moved to a better frame. `finished: false` and null time mean the goal was not reached
within 30 seconds of simulated race time. Invalid input returns HTTP 400.

The standalone equivalent is `optimize.exe --simulate '<JSON>'` with the usual data paths.

`trace` contains every simulated frame with `frame`, `rpm`, `kph`, `mph`, and `gear`.
Samples describe the end of the labelled frame, matching what the player sees when pressing
on that frame. The graph plots these samples with separate RPM and speed axes.
The editor shifts later enabled gears forward when necessary to preserve clutch spacing;
disabling a gear disables all subsequent gears. No race-time optimization occurs.

The editor sends `clamp_gear_frames: true` so build changes can move shifts forward to
new clutch limits and disable unavailable gears. The response flags any correction with
`shift_frames_adjusted: true`. At 30 FPS the option also moves an off-grid shift or nitrous
frame to the next rendered frame (`nitrous_frame_adjusted: true` for the nitrous). Without this explicit option, illegal schedules return HTTP 400.
