# Optimizer performance — 2026-10-05

## Scope

This update reduces allocation and cache-copy overhead across cars. It retains the current search policy, allowed tuning axes, candidate order, strict tie handling, launch/control settlement, pruning rules and floating-point race calculations. The Huracan is a measurement case, not an implementation special case.

The working source already contained bounded parallel branch groups and disposal of private losing-branch caches. Those existing improvements were retained. The root `optimize.exe` was older than that source: its engine fingerprint was `116da2ae11b2bfd20f4b6473b03cbf1558b21ef088576814a6319053c34494f6`. The comparison baseline is a fresh executable from the pre-change source, fingerprint `e4e9a5b1c67e9bc7cff6f19ee5e3bb5e51d3b8c7e2fc71646cad383863db8ca9`.

## Changes

1. **Compact memo keys** (`race_cache.rs`). Up to eight shift/NOS slots are encoded losslessly in two 64-bit words. Each slot distinguishes absent controls, frame zero and every supported packed frame. Longer sequences, negative frames and large frame numbers retain vector keys. The common hash-table key/value payload is 24 bytes, with no separate control-vector allocation.
2. **Shared immutable snapshots** (`race_cache.rs`, `pipeline.rs`). Forking a race cache freezes its existing entries behind `Arc`; each branch retains private writes. Lazy forks preserve the original idle-parent contract. Sibling writes never become visible to one another. Exact metrics and lower bounds remain separate; exact metrics take precedence and merging lower bounds retains the strongest one.
3. **Stack-based control preparation** (`kernel.rs`, `sweep.rs`). Temporary arrays use the existing maximum control count. Sorting, deduplication, absent NOS handling, validation and zeroed unused shift slots preserve the previous behavior. Batch ordering and per-frame arithmetic are unchanged.

No new dependency or user setting is required. Persistent result-cache fingerprints change with the source as usual.

## Measurement method

Windows, AMD Ryzen 7 9800X3D, 8 physical cores / 16 logical CPUs, 16 optimizer workers, AVX-512 32-lane kernel. Baseline and updated executables use the same bundled data, default build-search options, `--no-cache --quiet --report`, and `CSR2_TRACE=1`. Runs are sequential. Wall time includes process startup. Peak committed memory comes from Windows `GetProcessMemoryInfo.PeakPagefileUsage`; working-set/private samples are also saved. GB below means decimal gigabytes.

An initial baseline ran during compilation and took 106.3 seconds; it is excluded from the headline speed comparison. The clean baseline and final build were measured without concurrent compilation. Individual wall times vary with scheduling and system load.

The full Huracan request is:

```json
{"car":"Lamborghini_HuracanLP6104_2014","ec_level":50,"acquisition":"gacha","goal":"half_mile"}
```

No tuning/build constraints are supplied. Result comparisons remove only the top-level `sec` field and compare canonical JSON for every remaining field, including build, fusion choices, tune, launch, controls, proof status and complete replay report.

## Measured results

| Request | Before | After | Time reduction | Peak commit before | Peak commit after |
|---|---:|---:|---:|---:|---:|
| Huracan EC50, half-mile, unrestricted | 85.0 s | 73.5 s | 13.5% | 2.00 GB | 1.07 GB |
| Mini Cooper S, quarter-mile, unrestricted | 294.0 s | 171.3 s | 41.7% | 4.83 GB | 1.79 GB |
| Aspark Owl, half-mile, unrestricted | 17.4 s | 15.5 s | 11.0% | 1.15 GB | 0.73 GB |
| Huracan EC50, half-mile, TP 0.30–1.00 | 74.0 s | 62.0 s | 16.3% | 1.96 GB | 1.12 GB |

All four cases produce identical complete result JSON after excluding only elapsed time. All four replays pass. These are individual measured runs, not statistical confidence intervals.

## Correctness checks

The native release test suite passes: 54 library tests plus 1 launcher test. Three existing expensive accuracy regressions remain opt-in; the measurements above directly compare old/new full optimizer results instead. New tests compare compact memo storage with ordinary vector-key maps, verify snapshot isolation and override behavior, cover lower-bound merging and exact-value exclusion, and compare stack-prepared controls with sorted/deduplicated vector references including edge cases.

The Huracan result is exactly **7.865658283233643 seconds**, with tune `[3.3499999046325684, 1.0, 0.3100000023841858]`, launch `[3, 53, 6]`, and controls `[24, 30, 59, 83, 123, 197, 36]`. Its replay succeeds. The saved completed job from the previously installed web app also matches the new complete result after removing elapsed time.

## Remaining costs and evidence

This does not restore the historical ten-second runtime. Current global TP passes retain roughly 100 adapted starts per finalist in the Huracan trace; those searches still run. The reported 11 GB peak was not reproduced by the freshly compiled pre-change source. Memory use remains workload-dependent rather than a fixed cap.

Disabling speculative prefetch was also measured: 73.4 seconds versus 73.5 seconds with the default, with identical output. That single-run difference does not justify changing the scheduling default; speculative prefetch remains as configured before this update.

Local measurement tools, raw results, timing traces, per-process memory samples, source snapshot, executable backups and build/data hashes are outside the publishable tree in `../archive/maintenance/performance-20261005`. The helper scripts are `../archive/maintenance/benchmark-performance.py` and `compare-performance.py`. Python is used only by these external measurement helpers, not by the application.

## Installed build

Both `MotionCSR.exe` and `optimize.exe` in the application root were rebuilt and replaced after validation. Their SHA-256 hashes match the tested release outputs. The installed optimizer fingerprint is `15bbb2bfbe6d88bc23f1ab24ad318fac8e452d59f58111cafbaebf442c6462a6`. The application was closed during replacement; settings and game data were preserved.

---

# Proof-based pruning and scheduling — 2026-10-06

## Scope

Candidates and whole tune boxes are discarded when a lower bound proves they cannot beat the incumbent. A bound may only be too low (a candidate is then simulated as before), never too high. Search coverage, candidate order, tie handling and every floating-point operation of a simulated race are unchanged; all results below are bit-identical with the pruning on and off.

## Changes

1. **Control-free tune-box bound** (`tuneproof.rs` `FreeBound`, `pipeline.rs`). A global pick is skipped when every tune it can reach is provably slower than the incumbent, whatever the controls.
2. **Schedule bound** (`tuneproof.rs` `tied_lb`, `sweep.rs`). Before a sweep forms its batches, each candidate is bounded from the exact prefix state at its start frame using monotone per-gear frame maps with rpm-tied torque. Long runs in one gear are taken as one table jump; upshifts as one block. Frame maps are cached per tune.
3. **Staged launch-table pruning** (`sweep.rs`). Launch states are raced in stages and dropped once dominated or bounded.
4. **Long-gear fix.** The per-gear jump table holds up to 8,192 frames (was 2,048), and a walk that reaches the end of a table jumps to its end instead of stepping frame by frame. This removed a 4x slowdown on long-geared cars (Mustang GT).
5. **Tune groups per thread** (`pipeline.rs`). The number of global tune groups searched concurrently follows the thread count (4 to 16, never more than the threads or groups available) instead of a fixed 4. With most candidates pruned, a group is mostly one thread's work. `CSR2_OUTER_WIDTH=N` still overrides it. Scheduling only; results do not depend on it.
6. **Prefix states reused** (`sweep.rs`). The prefix walk done for the schedule bound also supplies the batch checkpoints.

## Measured results

Windows, AMD Ryzen 7 9800X3D, 16 threads, `--no-cache --quiet`, half mile, every category at request stage 5 (zero-based; game S6), the Fiesta at request stage 4 (its maximum). "Pruning off" is the same executable with `CSR2_NO_TIED=1 CSR2_NO_FREE_PRUNE=1 CSR2_OUTER_WIDTH=4`. Value, tune, launch and controls are identical in both columns for every row.

| Request | Pruning off | Pruning on | Result |
|---|---:|---:|---|
| Huracan LP610-4, FD fixed 3.34 | 4.7 s | 2.7 s | 7.866236686706543 |
| Huracan LP610-4, tune open | 16.7 s | 7.6 s | 7.865658283233643 |
| Mustang GT Premium | 11.6 s | 6.7 s | 13.67304801940918 |
| Nissan GT-R Premium | 13.2 s | 5.2 s | 12.342293739318848 |
| Bugatti Chiron (reward) | 10.7 s | 4.6 s | 7.49191427230835 |
| Porsche Taycan Turbo S Cross Turismo | 17.2 s | 12.2 s | 7.583676338195801 |
| Ford Fiesta ST | 24.1 s | 18.1 s | 18.987855911254883 |

At 4 threads on the same machine: Huracan open 28.1 s -> 15.5 s, Mustang 22.3 s -> 12.9 s.

Peak memory rises with the number of concurrent tune groups: about 0.73 GB at 4 groups and 1.0 GB at 16 for the Mustang request (Linux, 16 workers).

## Correctness checks

- `cargo test --release --locked -p csr2-core --lib`: 56 passed, 3 ignored.
- `CSR2_PRUNE_VERIFY=1` races every pruned candidate and launch state exactly and fails the run unless bound <= value. Passed for all seven requests above (5.1 to 58.3 million pruned candidates per request).
- Results are identical with pruning on and off for all seven requests, and for the Mustang at 4, 8 and 16 concurrent groups.

## Tried and not kept

- Splitting the pre-batch bound across threads for sweeps under 1,024 candidates: no gain.
- Evaluating the three tune axes of a refinement round concurrently, and racing single-batch sweeps on the calling thread: within run-to-run variation at 16 threads. The refinement stage is a dependent chain of small sweeps; it leaves most threads idle and was left as is.

## Diagnostics switches

`CSR2_NO_TIED=1`, `CSR2_NO_FREE_PRUNE=1`, `CSR2_NO_PRES_CUT=1` turn the individual pruning steps off. `CSR2_PRUNE_STATS=1` prints counters, `CSR2_TRACE=1` stage times, `CSR2_UTIL_TRACE=<file>` a per-stage utilization record. None of them changes a result.

# Sprint goals and the lattice tune certificate — 2026-10-10

## Changes

1. **Sprint races end at the goal speed** (`Car::goal_sm`, `kernel.rs`, `lanes.rs`). A 0-60 or
   0-100 mph race stops on the frame the car reaches the goal speed instead of running to the
   1/4 or 1/2 mile; nothing after that frame can change the time.
2. **Lattice tune certificate** (`tunecert.rs`). Every goal now gets a tune certificate. Sprint
   and speed-trap goals, and the distance goals where the finish-time bounds cannot be built,
   race every candidate tune exactly. Tunes are composed from per-axis parts
   (`TuneSetup::compose`), and the nitrous rows of one (final drive, tyre pressure) pair share
   their race up to the nitrous frame.

## Measured results (sandbox, 2 threads, Huracan LP610-4, full tune range)

Sprint stop alone (fixed final drive 3.34): 0-60 mph 7.5 s -> 2.5 s, 0-100 mph 10.5 s -> 3.7 s,
identical results.  Certificate cost (full tune range, sprint stop in all columns):

| Goal | No certificate | Certificate, first version | Certificate with bounds | Result |
|---|---|---|---|---|
| 0-60 mph | 7.1 s | 7.9 s | 7.4 s | same |
| 0-100 mph | 18.8 s | 29.1 s (1.5 s per check) | 19.7 s (0.2 s per check) | same |
| 1/4 mile speed trap | 67.3 s | 75.5 s | 69.2 s (1.8 s per check) | same |
| 1/2 mile speed trap | 130.1 s | 157.1 s (3.8 s per check) | 141.4 s (1.8 s per check) | same |
| 1/2 mile time, EVO max 1925 | 50.0 s (no certificate) | 69.0 s | 53.1 s | same |

"Same": identical value, tune, launch and controls.  The bounds: speed-trap tunes whose top-gear
redline speed cannot reach the known trap speed are not raced (57 % of the 1/2 mile lattice);
sprint races stop once the clock plus the frames the grip-limited growth needs to reach the goal
speed are past the known time (99 % of the 0-100 races); EVO-limited 1/4 / 1/2 mile survivors go
through the line certificate first and are rated in order of their result.  The 1/2 mile time
regression without EVO limit is unchanged (13.0-13.5 s).  A 16-thread AVX-512 desktop runs the
certificate several times faster than this 2-thread sandbox.

## Correctness checks

`CSR2_CERT_VERIFY=1` races every candidate key with the scalar reference kernel and compares
the certificate's result bit for bit (auto and manual launch, shift margin, sprint and trap goals,
the EVO-limited 1/2 mile, lattices up to 724k keys, with and without the bounds), and checks
every composed tune against `TuneSetup::constants`.

---

# Parallel tune refinement — 2026-10-11

## Bottleneck and changes

The Tuatara utilization trace reproduced the dips in the supplied screenshots. Adapted
refinement retained several control starts per tune, but one repeated tune key made the
entire shortlist run serially. Independent tune keys now run in parallel, with the starts
for each individual tune kept in their original order on that tune's cache. Results are
reassembled in the original shortlist order before strict comparisons.

Independent dyno seeds also use spare workers. A sweep with only one segment runs directly
on its caller instead of entering a parallel iterator. The default limit on concurrent
global tune groups now scales up to 32 workers rather than stopping at 16; the existing
`CSR2_OUTER_WIDTH` diagnostic override remains available. Candidate coverage, tie handling,
race arithmetic, launch/control searches and certification are unchanged.

An experimental policy that serialized nested screens whenever outer tasks occupied the
pool was discarded: it did not improve wall time. The retained version continues allowing
nested parallel work and only bypasses parallel dispatch for a single segment.

## Measurements

Local Windows host: Ryzen 7 9800X3D, 8 physical / 16 logical processors, AVX-512 x32,
16 workers. Runs were sequential, with the same data, `--no-cache --quiet --report` and
`CSR2_TRACE=1`; no compilation overlapped measured runs. Wall time includes process startup.

| Request | Before | After | Wall-time reduction |
|---|---:|---:|---:|
| Tuatara Gold, Stock–S6, half mile | 35.71 s | 31.67 s | 11.3% |
| Same request, repeated pair | 36.34 s | 32.33 s | 11.0% |
| Tuatara Gold, minimum S6, fusions free, half mile | 36.20 s | 31.16 s | 13.9% |
| Aspark Owl, unrestricted, half mile | 8.61 s | 7.87 s | 8.6% |
| Huracan LP610-4, EC50, unrestricted, half mile | 23.91 s | 24.44 s | −2.2% |

These are measured pairs, not confidence intervals or a universal speedup. The Huracan
pair did not improve. The stock Mini quarter-mile correctness case remained about 0.41 s.

In the repeated Stock–S6 Tuatara pair, average process CPU occupancy rose from 68.5% to
72.9%, computed as process CPU seconds / (wall seconds × 16). This is not Task Manager's
frequency-adjusted utilization metric. Peak committed memory was 1.33 GB before and 1.27 GB
after. The initial refinement stage fell from about 2.34 s to 1.01 s in the first pair.
Dependent search stages still leave utilization dips; this does not promise continuous
100% CPU use. The 13900K needs its own before/after measurement.

A separate compatibility run forced `CSR2_LANES=avx2x16` with 32 workers on the same
16-logical-CPU host. Tuatara minimum-S6 time fell from 41.12 s to 36.82 s, with identical
complete output and replay. The wider queue increased peak committed memory from 1.45 GB
to 2.42 GB. This validates the 32-worker AVX2 path, not actual 13900K performance; additional
concurrent private stores trade memory for parallelism.

## Verification and artifacts

The release suite passes 63 library tests plus 1 launcher test; 3 existing expensive
regressions remain opt-in. The new regression compares the full serial and four-worker
result for a constrained Tuatara tune search. The external benchmark compares complete
result JSON, including the replay report, after removing only elapsed time. Both Tuatara
settings, its repeated unrestricted pair, Aspark, Huracan and stock Mini match exactly.

Benchmark scripts, baseline/candidate binaries, raw results, phase logs and CPU samples
are in `../archive/maintenance/performance-20261011`. `bench.py` measures one run;
`verify.py` performs sequential before/after comparisons. The final tested candidate is
`candidate-d.exe`. The portable package contains only `MotionCSR.exe` and `optimize.exe`;
the first-launch data generation behavior is retained.

# Coupled early shifts and launch — 2026-10-11

The CC850 stock-transmission reference video
https://www.youtube.com/watch?v=H6C-z9NC35c shows 8.783 seconds. Its displayed
703 PP / 1850 EVO and dyno milestones (including 8.861 half mile and 6.279 quarter
mile) match the local stock-transmission, other-parts-S6, fully fused tune.
The old unrestricted build search returned 8.794683456420898 with an idle launch.

The search could remain trapped because it varied launch and individual shifts
separately. `SearchContext::early_shift_polish` now introduces early upshift
prefixes of every length, searches the full launch table for each, and settles
launch and controls together before comparing against the incumbent. It is
independent of car identity, RPM targets, and reference times. Winning candidates
are finalized and tune-certified again. Both cold and warm continuation paths use
it. A seed that cannot finish within the race horizon is discarded rather than
aborting the request. The original physics model is unchanged.

The delivered CC850 result is **8.778655052185059** (8.779 displayed), with auto
launch at 4812 RPM, stock transmission, S6 other parts, full fusions, nitrous
slider 100 and tyre acceleration 54 / grip 46. The shifts into second, third and
fourth execute at 0.100, 0.583 and 0.917 seconds; NOS executes in fourth at 1.183
seconds. This is a different sequence from the video's reported launch around
5565 RPM. It is a verified simulator replay, not an in-game validation or proof
of global optimality.

Sequential uncached before/after measurements, 9800X3D, 16 workers:

| Request | Before value | After value | Before wall | After wall |
|---|---:|---:|---:|---:|
| CC850, transmission capped at stock | 8.794683 | 8.778655 | 31.57 s | 31.81 s |
| Tuatara Gold, unrestricted | 6.930007 | 6.930007 | 33.23 s | 32.35 s |
| Aspark Owl, unrestricted | 6.770933 | 6.770933 | 8.18 s | 9.08 s |
| Stock Mini, quarter mile | 15.265124 | 15.265124 | 0.33 s | 0.52 s |
| CC850, fixed S6 except stock transmission, manual launch | 8.794683 | 8.780033 | 4.62 s | 5.25 s |

These are single pairs, not statistical speed claims. More search adds work;
changes in the winning search path can offset that overhead. Every result passed
its replay check. Artifacts and the comparison script are in
`../archive/maintenance/cc850-20261011`. A bundled-data unit regression requires
the auto-launch CC850 fixed build to beat 8.783 seconds.

The release test suite passes 64 library tests and 1 launcher test; the 3 existing
expensive regressions remain ignored. The installed optimizer and both entries in
the rebuilt two-executable portable ZIP are verified against the tested release.

# Build screening experiments — 2026-10-12

Tested screen-context reuse, whole-build bounds before finalist optimization, and
progressive screening gated by those bounds. None demonstrated a net benefit
worth enabling. Production source was restored and the release executables were
left unchanged. All 22 benchmark runs replayed correctly and retained the complete
comparison result apart from elapsed time.

In the first Tuatara pair, context reuse changed 32.19 s to 32.00 s while peak
committed memory rose about 300 MB. A seemingly larger CC850 gain did not survive
three paired runs using the same executable: median 29.66 s with reuse off versus
30.46 s on. The build bound rejected no finalists across Tuatara, CC850, Aspark
and Huracan EC50. Progressive screening avoided some deeper scans, but its proof
overhead outweighed the savings (Tuatara 33.24 s).

Detailed results, limitations, source patches and reproduction scripts:
`../archive/maintenance/build-screening-20261012/README.md`.

# Wall-time experiment: other approaches and two exact savings — 2026-10-13

## Question

Can a different way of predicting race performance cut the long requests (Lotus Emira i4,
quarter mile, upgrades and tune fully open: about 2 minutes on the 9800X3D)?  Results must
stay bit-identical.

## Where the time goes

Sandbox, 2 threads, `--no-cache`, Emira i4 quarter mile, fully open: 952 s.  The build search
ran 7 cold pipelines (the start build and 6 finalists).  In each pipeline the second global scan
(the TP pass: 1152 grid keys x 2 starts, then about 114 adapted descents) took 75-80 % of the
time.  One fixed build races about 40 million distinct candidates.  Only 1.4 % of them are
repeats across the private race stores, so a shared cache would gain nothing.  The quarter mile
raced every candidate plainly: bounded evaluation was switched off for quarter-mile goals on
2026-09-30, before the schedule bound existed.

## Approaches tried and not kept

* **Frame-synchronous frontier search** (launch, shifts and NOS chosen per frame on exact kernel
  states, with dominated states dropped).  It is exact to replay, but the non-dominated fronts do
  not collapse.  NOS timing and shift timing make real trade-offs between distance, speed and
  nitrous left: about 100 groups of hundreds of states per frame.  With 4,096 states per frame it
  missed the optimum (12.398 vs 12.197).  With 40,000 it still missed (12.224) and took 53 s for
  one tune.  The existing local control search is far cheaper per tune.
* **Bound-guided tune search.**  The control-free bound (`FreeBound`) costs about 139 ms per tune
  key, more than an exact control screen (about 8 ms).  It is also about 4 % loose: 11.73 at the
  Emira optimum of 12.197.  Steering the search by it would cost more than it saves.
* **Running incumbent as the pick cutoff.**  Skipping global picks against the best finished pick
  instead of the incoming incumbent skipped no extra picks.  The bound gap is larger than the
  change in incumbent.
* Frame skipping or state merging cannot be exact.  Distance is accumulated in binary32 and the
  rpm is a moving average of the history, so no two branches meet bit for bit.

## Kept: two changes with identical results

1. **Quarter-mile bounded evaluation on** (`race_cache::prune_goal`).  Mid-race abandonment and
   the launch-table cut now apply to quarter-mile goals as well as the half mile.
   `CSR2_NO_PRUNE_QM=1` restores the plain quarter-mile sweep for A/B runs.
2. **TP-pass reach box** (`pipeline.rs`, `global_adapted_scan`).  In the TP pass every descent
   runs under `TpBasinFeasibility` with its start's tyre pressure as the floor.  The reach box
   proven against the incumbent therefore starts at that tyre pressure instead of 24 ticks below
   it.  The tyre-pressure axis is ascending, so no tune below the floor is ever accepted.

## Measured results (sandbox, 2 threads, sequential, wall time includes startup)

| Request | Before | After | Change | Result |
|---|---:|---:|---:|---|
| Emira i4, quarter mile, fully open | 951.7 s | 678.4 s | -29 % | identical |
| Emira i4, quarter mile, fixed build (ENG stock, rest S5) | 168.2 s | 118.0 s | -30 % | identical |
| Huracan LP610-4 EC50, quarter mile, S6 | 43.5 s | 28.0 s | -36 % | identical |
| Mustang GT Premium, quarter mile, S6 | 44.6 s | 36.1 s | -19 % | identical |
| Nissan GT-R Premium, quarter mile, S6 | 48.5 s | 24.9 s | -49 % | identical |
| Huracan LP610-4 EC50, half mile, S6 | 60.1 s | 50.0 s | -17 % | identical |
| Mustang GT Premium, half mile, S6 | 50.9 s | 50.0 s | -2 % | identical |

"Identical": complete result JSON, including the replay report, after removing only `sec`.
The fully open Emira row was measured with the quarter-mile switch enabled through the
environment on an equivalent build.  These are single runs, not confidence intervals.  The
9800X3D needs its own measurement.

`cargo test --release --locked -p csr2-core --lib`: 66 passed, 3 ignored.  The runtime-data
check (`clean_checkout_has_complete_runtime_data`) needs a complete data folder; it was not
present in the sandbox and fails there on the unchanged source too.

## Remaining costs (before the two-phase TP pass below)

With quarter-mile bounds on, the schedule-bound walk itself took 290 of 1356 thread-seconds on
the fully open Emira request: it drops 212 of 309 million attempts.  A cheaper walk is the next
exact lever.  The larger cost is search policy.  The TP pass descents and the cold pipelines of
losing finalists account for most of the time.  Changing them changes which local optimum is
delivered, so it needs an equal-or-better acceptance test on a benchmark set rather than
bit-identity.

# Two-phase TP pass — 2026-10-13

## Rule

The delivered result must be the best the game allows.  How the search gets there is open, so
this change is judged by its results (equal or better on every benchmark), not by bit-identical
search paths.

## Change

The TP pass (`global_adapted_scan` with `tp_extremes`) screens 768-1152 tune keys and then runs
an adapted descent from about 100 retained starts.  Those descents took 75-80 % of a pipeline.
Each start now first gets only its own control and launch search (phase 1).  The descent
(phase 2) runs only for starts whose phase-1 value is within `TP_CONTINUE_DELTA` = 2 % of the
best start.  The other starts keep their phase-1 value as candidates.  `CSR2_TP_DELTA` changes the
margin; `CSR2_TP_ALL_DESCENTS=1` restores a descent from every start.  The first global pass is
unchanged.

How the margin was chosen: on the fixed builds below, the descent that won the TP pass started at
most 1.31 % behind the best start (Alfa Romeo 4C Spider).  On 20 of the 21 it was within 0.51 %.
Even at a 1 % margin, which missed that 4C descent, every delivered result was unchanged
(later stages found the same optimum).  2 % keeps a margin of 1.5x over the largest gap seen.

Also tried, not kept: a third phase that continues only the descents whose first-round value is
within 0.5 % of the best.  It saved only about 3 % more, and on the Fiesta the winning descent
was 14th of 29 after its first round.

## Results (sandbox, 2 threads; "before" = quarter-mile bounds and TP reach box already on)

Benchmark A, fixed builds (11 requests): 677 s -> 558 s (-18 %), every value identical.
Benchmark B, 10 random cars (2 per tier, quarter / half mile alternating, maximum stages):
550 s -> 421 s (-23 %), every value identical.  With a 1 % margin: -31 % and -33 %, also all
identical.

| Request (build search, fully open) | Current engine | Exact changes only | + two-phase TP pass |
|---|---:|---:|---:|
| Lotus Emira i4, quarter mile | 951.7 s | 678.4 s | 488.5 s (-49 %) |

The Emira result JSON is identical to the current engine's in all three columns.  At a 1 %
margin the open Aspark Owl (half mile), Mustang GT and GT-R (quarter mile) and Fiesta ST
(half mile) also returned identical results, 7-29 % faster.  On 16 threads phase 2 has fewer
independent starts to spread over the workers, so the 9800X3D gain may be smaller; it needs its
own measurement.

`cargo test --release --locked -p csr2-core --lib`: 66 passed, 3 ignored (the runtime-data
check needs a complete data folder; skipped in the sandbox).

# Diagonal final neighbour polish — 2026-10-13

## Problem

The Huracan LP610-4 EC50 half mile (build search fully open, and the fixed S6 build) returned
7.867952347 at tune FD 3.36 / NOS 100 / TP 0.30.  The 2026-10-05 result, 7.865658283 at
FD 3.35 / TP 0.31, still replays exactly and is found at once when the tune is fixed there.  The
`# codebase` engine misses it too, so the cause predates the two-phase TP pass.  The optimum is one
tick away on two axes at once; the final neighbour polish only stepped along one axis.

## Change

`final_neighbor_polish` first runs its axis ring (+-1 and +-2 ticks on one axis) exactly as before
until nothing improves.  Only then does it settle the diagonal ring: +-1 tick on two or three
unlocked axes, up to 20 tunes.  If a diagonal tune wins, the loop continues with the axis ring
from there (same cap of 8 rounds).  Because the diagonal ring starts from the converged axis-only
result, it can only improve it.  `CSR2_NO_DIAGONAL_POLISH=1` turns it off.

Not kept:
* Diagonals in every round: the Fiesta ST quarter mile then took a different path and finished
  worse (11.799753 instead of 11.797628).
* A cheap pre-screen of the diagonals (full launch table + quick controls from the incumbent):
  the winning Huracan diagonal ranked 4th of 12 by that value, so it cannot decide which to settle.

## Results (sandbox, 2 threads; all three experiment changes, against the exact changes only)

Benchmark A (11 fixed builds): 677 s -> 644 s, Huracan EC50 half mile 7.867952 -> 7.865658, the
other 10 values identical.  Benchmark B (10 random cars): 550 s -> 499 s, all identical.  The
diagonal ring costs most of the two-phase saving on these single builds (about 20 settles per
pipeline).

| Request (build search, fully open) | Current engine | Experiment | Result |
|---|---:|---:|---|
| Huracan LP610-4 EC50, half mile | 230.8 s, 7.867952 | 200.7 s, 7.865658 | better |
| Lotus Emira i4, quarter mile | 951.7 s | 580.1 s | identical JSON |

`cargo test --release --locked -p csr2-core --lib`: 66 passed, 3 ignored.

# 9800X3D utilization and pruning check — 2026-10-13

## Method

Native Windows runs on the 9800X3D (16 logical CPUs, 16 workers), started by the benchmark agent
in `archive/benchmarks/pass4` (`bench_agent.bat` waits for `run.trigger` and runs `job.ps1`).
`--no-cache --quiet --report` with `CSR2_TRACE=1`, `CSR2_PRUNE_STATS=1` and `CSR2_UTIL_TRACE`.
Occupancy = process CPU seconds / (wall x 16).  Both requests are fully open build searches.

## Changes

1. **Control-free check only before a descent** (`global_adapted_scan`).  In the two-phase TP
   pass a skipped start used to save only its own short search, which costs less than the check.
   The check now runs when a start is about to descend.  The first global pass is unchanged.
2. **Neighbour polish width 16** (was 4; `CSR2_NEIGHBOR_WIDTH`).  With the diagonal ring a round
   settles up to 32 tunes; four at a time left about half the machine idle.  Scheduling only.
3. **Build screens race without bounds** (`build_search.rs`, `SearchContext::without_bounds`).
   Their warm searches are short; the summed screen time with bounds was 59.4 s against 42.7 s
   without abandonment (Emira) and 19.7 s against 15.1 s (Huracan).  `CSR2_SCREEN_BOUNDS=1`
   restores them.  Values are unchanged.

## Results (9800X3D, wall time)

| Build | Emira i4, quarter mile | Huracan LP610-4 EC50, half mile |
|---|---:|---:|
| `# codebase` | 91.8 s, occupancy 73 % | 22.5 s, 72 % (7.867952) |
| experiment before this section | 62.2 s, 60 % | 18.8 s, 64 % |
| + changes 1 and 2 | 46.4 / 46.8 / 47.4 / 48.0 s | 17.3 / 17.5 / 17.8 / 18.1 s |
| + change 3 | 45.1 / 47.0 s, 73-76 % | 17.6 / 17.7 s, 69-70 % |

Every run returned 12.196695328 (Emira) and, for the experiment, 7.865658283 (Huracan).

## Does pruning pay for itself? (all three changes except 3; one run each)

| Switched off | Emira i4 (base 47.1 s) | Huracan EC50 (base 17.8 s) |
|---|---:|---:|
| mid-race abandonment (`CSR2_NO_PRUNE`) | 50.4 s, CPU +17 % | 25.2 s |
| quarter-mile abandonment (`CSR2_NO_PRUNE_QM`) | 52.0 s | - |
| schedule bound (`CSR2_NO_TIED`) | 48.4 s, CPU +11 % | 21.1 s |
| control-free check (`CSR2_NO_FREE_PRUNE`) | 48.7 s | 19.2 s |
| launch-table cut (`CSR2_NO_PRES_CUT`) | 47.1 s, CPU +3 % | 17.8 s, CPU +3 % |

Every switch pays overall; the launch-table cut only in CPU time.  Per stage the bounds pay in
the refine rounds and the TP pass but not in the build screens (change 3).  Without the bounds
occupancy rises to about 80 %: the bounds trade parallel work for less work.

## Remaining idle time

Occupancy is about 73 % (Emira) and 70 % (Huracan).  The idle time is mostly at stage
boundaries: the end of each build-screen round (the slowest screens of a round run alone for
about a second), the end of each finalist pipeline, and the dependent chain of the final neighbour
polish and early-shift polish.

`cargo test --release --locked -p csr2-core --lib`: 66 passed, 3 ignored.

# Second wall-time round — 2026-10-13

## Changes

1. **TP-pass phase 1 without the launch table** (`global_adapted_scan`).  The launch-table
   searches were about 17 % of the CPU time (2,660 launch states for the Emira i4).  Phase 1 now
   runs only each start's control search at the incoming launch; the starts that continue run the
   full pick (launch table, controls, descent) exactly as before.  On all 21 fixed builds the
   winning start's phase-1 gap was the same with or without the launch search (largest 1.32 %
   without, 1.31 % with), so the 2 % margin keeps its safety factor.
2. **Two-axis diagonals only** in the final neighbour polish (12 tunes, was 20;
   `CSR2_DIAGONAL_3AXIS=1` restores three-axis steps).  The Huracan optimum is a two-axis step;
   no three-axis step won anywhere.  Settling the diagonals from the incumbent controls only (no
   dyno seed) was tried and not kept: the Huracan then ended at 7.866237.

Tried, not kept:
* Settling the early-shift seeds in parallel: no change in wall time (Emira 45.2-45.3 s,
  Huracan 14.4-14.8 s, Fiesta 28.3-28.9 s, GT-R 13.0-13.2 s), because finalist pipelines already
  run side by side.
* Two-phase first global pass: its winning starts were up to 1.16 % behind the best start
  (Taycan), so at a 2 % margin nearly every start still descends.

## Results (9800X3D, build search fully open)

| Request | `# codebase` | before this round | this round |
|---|---:|---:|---:|
| Emira i4, quarter mile | 91.8 s | 45.1-47.0 s | 42.7 s |
| Huracan LP610-4 EC50, half mile | 22.5 s (7.867952) | 17.6-17.7 s | 14.2 s (7.865658) |
| Aspark Owl, half mile | 9.8 s | - | 6.8 s |
| Mustang GT Premium, quarter mile | 15.8 s | - | 12.3 s |
| Nissan GT-R Premium, quarter mile | 20.7 s | - | 12.8 s |
| Ford Fiesta ST, half mile | 53.0 s | - | 25.5 s |

Every experiment run returned the `# codebase` value, except the Huracan, which is better.  The
sandbox suites (21 fixed builds) give the same values as before the round, Huracan better.
The diagonal ring as a whole costs 6-18 % (Emira 40.8 s, Huracan 13.3 s, Fiesta 22.9 s, GT-R
11.5 s without it, measured before change 2), but without it the Huracan is 7.867952 again.

# Allocator and utilization — 2026-10-13

## Change

**mimalloc as the process allocator** (`lib.rs`, dependency `mimalloc` 0.1 without default
features; it compiles a small C library through the existing `cc` build dependency).  The searches
allocate and free many small buffers (controls, candidate lists, schedules) on every worker; the
platform allocators serialize part of that, the Windows heap most.  Allocation never affects a
value.  The Linux cross build (`build_motion_csr_linux.bat`, cargo-zigbuild) still works.

## Results (9800X3D, 16 workers, build search fully open, every value unchanged)

| Request | before | mimalloc | occupancy |
|---|---:|---:|---:|
| Emira i4, quarter mile | 42.3 s | 36.7 / 36.8 s | 73 % -> 78-79 % |
| Huracan LP610-4 EC50, half mile | 13.3 s | 12.1 / 13.4 s | 69 % -> 65-71 % |
| Ford Fiesta ST, half mile | 24.9 s | 22.6 / 23.3 s | 74 % -> 75-77 % |
| Nissan GT-R Premium, quarter mile | 12.0-12.8 s | 10.2 / 10.2 s | |
| Aspark Owl, half mile | 6.2-6.8 s | 5.4 / 5.5 s | |
| Mustang GT Premium, quarter mile | 12.3 s | 10.2 / 10.3 s | |

Sandbox (Linux, 2 threads): Huracan EC50 fixed S6 40.5 s -> 36.2 s.  With mimalloc the
allocator is about 1 % of the CPU profile (malloc/free/memmove were about 9 %).

## Utilization measurements (not changed)

Thread scaling, same build before mimalloc (wall time; Emira CPU seconds in brackets):

| Threads | Emira i4 | Huracan EC50 | Fiesta ST |
|---:|---:|---:|---:|
| 4 | 105.5 s (400) | 28.7 s | 51.1 s |
| 8 | 60.7 s (415) | 17.4 s | 31.3 s |
| 12 | 48.5 s (471) | 14.5 s | 27.0 s |
| 16 | 42.3 s (496) | 13.3 s | 24.9 s |

8 -> 16 threads still gives 1.43x, so the SMT threads add real throughput and the idle quarter
at 16 threads is real.  It sits in narrow stages of the dependent chain: the global passes'
descents, the final neighbour polish, the early-shift polish and the ends of build-screen rounds
and finalist pipelines.

Tried, not kept (every value unchanged; wall time worse: Emira 46.6 / 48.0 s against 42.7 s):
settling the two seeds of a neighbour at once, splitting global-pass groups below the thread
count, and settling the early-shift seeds in parallel.  The extra forks copy cache maps and repeat
cache work, which cost more than the idle workers gained.  A larger frame-map cache
(`CSR2_TIED_CACHE=1024`) did not help either: almost every build is a new tune.

## Current CPU profile (sandbox, Huracan EC50 fixed S6, mimalloc)

Schedule bound (walk, setup, schedules, cells, checks) about 29 %, race kernels about 30 %, tune
certificate about 9 %, scalar prefix walks before the lane batches about 6 %, launch-table memo
about 3 %, lower-bound memo lookups through fork layers about 3 %.

# Cold-pipeline cache, parallel early-shift polish — 2026-10-14

## Changes

1. **Persistent cold-pipeline cache** (`build_search.rs` `ColdCache`, used by
   `optimizer_request`).  A build's cold pipeline (seed ... final neighbour polish, no warm
   input) depends only on the engine, the game data, the car, the request's context inputs
   (goal, profile, tuning scope and limits, EVO limits, horizon, shift margin, launch mode) and the
   build (stages and fusion loadout).  It is now stored per build as a `cold` entry of the result
   cache and reused by any later search that reaches the same build: a repeated search after a
   changed PP or fusion limit, an open search after a narrower one, a rerun after the `search`
   entry was removed.  A hit is replayed exactly before use (a mismatch is a miss and is deleted);
   the warm continuation then runs on a fresh context, which carries only exact memo state, so it
   gives the same result.  `--no-cache` disables it with the rest of the cache.  An entry is about
   2 KB.
2. **Early-shift polish settles its seeds in parallel** (`search_context.rs`).  The seeds of every
   shift count, taken from the incoming state, are settled at once on private stores; the serial
   loop takes a precomputed settle only while the state is still the incoming one and settles
   serially after an improvement, so every decision is the serial one (`CSR2_SERIAL_EARLY_SHIFT=1`
   restores the old loop).  Tried before mimalloc and rejected (the forks cost more than they
   gained); with mimalloc the stage takes about half as long (Emira start pipeline 0.43 -> 0.23 s).
3. Diagnostics: `CSR2_CPU_TRACE=<file>` samples the process CPU time every 20 ms next to the stage
   trace (busy threads over time; unlike the span trace it sees every bit of work).

## Results (9800X3D, 16 workers, every value unchanged)

21 fixed builds (Suite A + Suite B), serial -> parallel early-shift polish: 19 faster by 0.1-0.3 s
(2-10 %), one equal, one 0.1 s slower; open searches unchanged within noise (Emira 36.6 / 35.9 s against
37.4 / 36.6 s).

Cold-pipeline cache, 16 open searches (the six usual and the ten Suite B cars, nothing fixed):
filling the cache costs nothing measurable; with the cold entries present (the `search` entry
removed) every search returns the same value in a fraction of the time:

| Request | no cache | filling | cold entries reused |
|---|---:|---:|---:|
| Emira i4, quarter mile | 36.7 s | 36.5 s | 3.3 s |
| Huracan LP610-4 EC50, half mile | 12.1 s | 12.2 s | 3.0 s |
| Ford Fiesta ST, half mile | 22.9 s | 23.1 s | 1.7 s |
| Audi RS3, half mile | 17.2 s | 17.5 s | 6.9 s |
| (12 more) | 5.2-36.1 s | | 0.7-3.4 s |

Emira with `pp_max` 355 after the open search (excludes the open winner): 24.7 s -> 18.2 s, same
value.  Huracan with `pp_max` 705 after the open search: no common builds, unchanged (39 s).

## Measured, not kept

* **Speculative cold pipelines on idle threads** (finalists of the next outer round run ahead on
  a lowest-priority pool): Emira 37 -> 35 s, but only searches with a second outer round gain,
  and the background work still slows the others (RS3 +0.8 s; ungated: Huracan, Fiesta, Mustang
  +0.4-1.0 s).  At normal priority it only moves work: the first finalist round grows by what the
  second saves.
* **Warm-only finalists** (no cold pipeline): the warm continuation runs the same global and TP
  passes, so it saves little (Emira finalists 6-14 s against 10-14 s), and on 9 of 37 finalists it
  ends worse than the cold pipeline (up to 0.2 %, RS3).
* **Skipping builds by the control-free bound**: over a whole build it is about 11 % below the
  real time (Owl 5.99 against 6.77); finalists are 0.1-0.3 % apart.
* **Less spinning of idle workers** (rayon's 32 idle rounds cut to 4 or 1, or spin hints instead
  of yields): CPU time 2 % lower, wall time unchanged.  The process CPU sampler shows why: the
  Emira does about 460 CPU seconds of real work at about 13 of 16 threads throughout, so perfect
  scheduling would still take about 29 s.
* **Spare-thread heuristic always on**: Emira 49 s, every request 20-35 % slower.

# Search-structure measurements and the screened wide ring — 2026-10-14

A tune probe (experiment only) scored about 500 tune keys per fixed build (the 343 within three
ticks of the delivered tune plus random keys of the 301 x 101 x 101 lattice) in four ways:
the dyno controls with the best launch, one quick control search from them, a frame-by-frame
physics shift rule (change up on the first frame where changing up now leaves the car further
down the road 30 frames later than changing up one frame later; NOS frame and launch scanned),
and the full settle the final neighbour polish uses (replayed exactly: every value matched).

| Score | median gap to the settle | true best ranked | CPU per tune |
|---|---|---|---|
| dyno controls (the stock shift table) | 1.0-4.9 % | #4-#155 | 10-60 ms |
| quick control search from them | 0.02-0.23 % | #2-#48 | 15-80 ms |
| physics rule (full frame scan) | 0.003-0.8 % | #1-#57 | 90-300 ms |
| physics rule + quick search | 0.001-0.07 % | #1-#60 | 100-300 ms |
| physics rule, cheap form (bisection or rpm gate) | 0.3-45 % | #1-#404 | 20-130 ms |
| full settle | - | - | 300-1200 ms |

Findings:

* The physics rule beats the stock shift table by 10-100x, but at the 1/60 s level the shift
  frames and the NOS frame are coupled: on the GT-R optimum the rule changed up every gear and
  fired NOS exactly one frame late (0.2 %).  It does not beat the dyno controls plus one quick
  search at equal cost, so it did not replace the seed (cheaper forms lose the accuracy).
* Near the optimum the landscape is smooth only to a few ms (a model with pairwise interactions
  leaves 0.03-1.8 ms residuals over the radius-3 cube), while the best tunes are 0.1-1 ms apart:
  models find the area, exact settles pick the winner.
* TP pass: the winning descent's start ranks #1-#21 among about 116 starts by its first-phase
  value (up to 1.7 % behind the best start, Emira open), so no smaller descent set is safe.
* The probe found a better result than the optimizer: Fiesta ST stage-4 quarter mile 11.796393
  at FD -3 / TP +1 ticks from the delivered 11.797628 (outside the axis and diagonal rings).

## Change: screened wide ring (`search_context.rs`)

Once the axis and diagonal rings of the final neighbour polish have nothing better, every other
key within two ticks on each axis (about 100) is raced once with the incumbent's controls and
launch, and the four fastest are settled like ring neighbours (`CSR2_WIDE_R`, `CSR2_WIDE_K`; 0
turns it off).  Two settled keys were not enough for the Fiesta; quick-searching every key
instead of racing it cost more for the same result.

Results (9800X3D, `# codebase` before -> with the wide ring, one run each): 21 fixed builds
91.4 s -> 97.1 s in total, 16 open searches 241.4 s -> 253.1 s (Emira open 36.3 -> 37.8 s).
Every value is equal except the Fiesta ST stage-4 quarter mile, now 11.796393 (was 11.797628).

# Exact race-speed round: schedule-bound walk, lane repacking, prefix replays — 2026-10-14

Profile before the round (Emira fixed build, sandbox, call stacks): launch-table searches 26 %,
lane kernels of the control sweeps 25 %, schedule bound `tied_lb` 21 %, scalar prefix replays
7 %, tune certificate 3 %.

## Kept: cheaper schedule-bound walk (`tuneproof.rs`)

1. **Low orbits.**  A walk jumps over a run of closed-clutch frames with one orbit read, but the
   ascending orbit of a gear started at 0.45 x the previous gear's redline speed; states below
   it (a gear entered far below its usual speed after an early upshift) were walked frame by
   frame, up to several hundred frames.  Each gear now also has an orbit from speed 0 up to that
   start.  The orbit point at or above the speed bounds every later frame (monotone maps), so the
   bound stays valid; it may be up to one frame's speed gain looser for those walks.  GT-R
   quarter mile: single closed-clutch steps 131 M -> 10 M, walk time -25 %, drops 12.83 M ->
   12.83 M.  `CSR2_TIED_NOLOW=1` turns it off.
2. **Finish frame without bisection.**  The frame on which an orbit jump passes the goal is
   found from a linear guess and stepped to, instead of bisecting the run: the same frame (the
   distance bound grows with the frame), so the same bound, in fewer evaluations.

Soundness: `CSR2_PRUNE_VERIFY=1` (every pruned candidate raced exactly, bound <= value) passed on
the GT-R (15.0 M pruned candidates) and the Huracan EC50 half mile (20.7 M).  Library tests pass.

Results (9800X3D, `# codebase` -> with the change, 21 fixed builds and 16 open searches, two
rounds): every value equal; CPU time -1.8 % / -2.1 %; wall time within run-to-run variation
(open searches 252.1 -> 246.3 s and 255.9 -> 252.8 s in total).  The sandbox Xeon gains more
(GT-R fixed 36.0 -> 30.7-32.4 s): its walks are a larger share of the work.

## Measured, not kept

* **Repacking survivors across batches.**  The bounded batches use their lanes at 32-51 % (GT-R:
  175 M lane-frames raced, 438 M paid), but a lane step costs about the same at 8, 16 or 32 lanes,
  so the steps (26.3 M) are what costs.  Racing all bounded batches of a segment as one merged
  lane set (lanes on the same frame share the clock whatever batch they come from) gave exactly
  the same 26.3 M steps, also with one segment per sweep: after the schedule-bound judge most
  sweeps have a single batch left, and its lanes are done before the next batch starts.  Wall
  time +5 %.
* **Scalar tail** (the last 2 or 4 lanes of the narrowest runner on the scalar kernel): +4 % /
  +12 %; an 8-lane step with one lane is still cheaper than a scalar frame.
* **Prefix replays.**  34.6 M scalar frames per GT-R run (24.8 M prefix walks of the judge, 9.4 M
  batches whose candidates all race the same controls) against 26.3 M lane steps.  A prefix walk
  is a single trajectory, so lanes cannot speed it up; only 17 % of its frames repeat a walk of
  an earlier sweep (same tune, green state and prefix controls), about 2 % of the CPU at best.
* Lane trajectories of launch states never merge (3,143 GT-R launch states all distinct from frame
  5 to 320), confirming that launch states cannot share races.

# Launch-path enumeration pruning — 2026-10-17

## Problem

The launch humanizer (*Launch path* in USAGE.md) enumerates every legal program from idle with
up to five segments and keeps those whose green RPM lies within 1 RPM of the delivered launch.
Profiled per request (sandbox, 2 threads): the enumeration took 0.11-0.88 s for ordinary cars
and 2.0 s for the Taycan, the exact evaluation of the candidates at most 0.004 s.

## Change (`prerace::launch_candidates`)

* **Branch pruning.**  A branch is not stepped when all its green states provably lie outside the
  RPM window.  Bounds from `PreState::step`, each with a 0.1 % + 2 RPM margin far above any
  float32 rounding: a pressed frame raises the RPM by at most `rev_rate * 1.5 * dt` (capped at
  the redline), a released frame lowers it by at most `rev_rate * dt` (floored at idle).
  Pressing only lowers the RPM while a limiter cut runs; with no cut it climbs to the redline
  and falls from there after a new cut, so the lowest reachable RPM is bounded for both cases.
  Longer presses / releases are cut off with `break` only where the bound holds for all of them.
* **No allocation per state.**  Programs are offered as a slice; a `Vec` is built only for a
  state inside the window.

The candidate set, and so the delivered launch, is unchanged: the old full enumeration is kept
as a test reference and compared candidate for candidate (same programs, same green states,
same order) on synthetic cars with launch frames 0 and 1, and (`--include-ignored`) on 66
windows of real cars: full 30.8 s, pruned 9.2 s.

## Results (sandbox Xeon, 2 threads, `--no-cache`, same binary apart from `prerace.rs`)

| Set | Requests | Enumeration before | after | Results |
|---|---|---|---|---|
| profiling set (incl. Taycan stock) | 13 | 5.63 s | 0.63 s | 13/13 identical (value, controls, launch, tune, report) |
| humanizer sample | 60 | 18.08 s | 3.67 s | 60/60 identical |

The humanizer is now a small share of a request (the search itself takes seconds to minutes).

# Speed-trap race bound — measured, not kept (2026-10-27)

Speed traps race every control candidate to the line (the time goals abandon most of theirs
mid-race), so a valid upper bound on the trap speed was built and tried:

* Distance-domain bound (`LineCtx::trap_ub`): from an exact race state, every later frame's
  speed gain is bounded by the closed-clutch frame maps of the remaining gears (`tied_map`,
  coarse deficit), each remaining upshift adds at most one shift frame's peak-torque gain, and
  `v'^2 - v^2 <= 2 (gain / dt) dx` per frame turns the remaining distance into a speed limit at
  the line.
* Sound: `CSR2_PRUNE_VERIFY=1` raced all 15.5 M candidates of a Huracan 1/4 mile trap exactly
  and every dropped candidate's bound held; every result identical.
* Effect: with checks every 48 frames it dropped 47 % of the sweep candidates (73 % with checks
  every 8 frames), but candidates differ mostly in shift and NOS timing, which a distance bound
  sees only after the loss has happened, so the drops come late in the race; lanes run in SIMD
  lock-step, so a late drop saves little; and the bounded sweep itself costs more than the plain
  one for traps (the start-frame judge cannot tell the candidates apart: same gears to come).
  Interleaved runs, same binary, Huracan S5 1/4 mile trap, sandbox, 2 threads: off 44.7 / 44.2 s,
  bounded without checks 47.1 / 47.8 s, bounded with checks 47.4 / 46.6 s; 1/2 mile trap: off
  86.2 s, bounded 93.1 s (stride 48) and 102.9 s (stride 16).
* A bound that sees the timing (a frame walk of the candidate's schedule up to its last gear,
  then the distance bound) needs a lower bound on the distance covered meanwhile; the kernel's
  over-rev braking (`over_pre`, up to half the peak power) makes any speed lower bound too weak
  to be useful.  The patch is kept in `archive/experiments/speed_trap_bound_2026-10-27.patch`.


# 30 FPS input grid: wall time of the two phases — 2026-10-30

A 30 FPS request solves both input phases (USAGE.md, *Frame rate*).  Each phase searches half
the input frames, so a phase costs less than a 60 FPS run, but the two together cost more.
Sandbox, 2 threads, `--no-cache`:

| Request | 60 FPS | 30 FPS before | 30 FPS now |
|---|---:|---:|---:|
| BMW M3 GTR 1/4 mile, build search | 30.7 s | 39.5 s | 39.5 s |
| Mini Cooper S 1/4 mile, manual, fixed S5 | 77.1 s | 106.8 s | 63 s |
| 5 manual fixed builds (A/B set) | — | about 245 s | 102 s |

**Kept: the early let-in at phase 0** (`prerace::EARLY_LET_IN`).  At phase 0 a manual launch
had only the launch on frame 2, so phase 0 never won a manual race (34-52 ms behind phase 1 on
every request), and every tune certificate took the slow path of a launch after green
(5 s per finalize pass instead of 0.2 s).  With the let-in on -2 (first gear on green, clutch
held one frame) phase 0 wins 3 of 5 manual requests (best result 2.1-5.5 ms better, one equal
to the 60 FPS value) and the manual requests take 41-59 % of the time.  Phase-1 results and
every 60 FPS result are identical (22 / 22).

**Kept (2026-10-31): both phases side by side.**  The phases are independent searches, so
running them together changes no result; it fills the idle time of the dependent search chain
(about 27-30 % of 16 threads, see *Utilization measurements*).  The input grid became per-search
state for this (`Car::input_phase` of each context, explicit parameters elsewhere; no
process-wide setting), and each phase runs on a worker pool of its own (`pool::run_tagged`).
On 2 threads there is nothing to fill (35.8 s against 36.0 s with two processes).

9800X3D, 16 threads, `--no-cache`, two interleaved rounds (wall time, s):

| Request (30 FPS) | sequential | side by side, own pools | side by side, one shared pool |
|---|---:|---:|---:|
| BMW M3 GTR 1/4 mile, build search | 7.0 / 6.8 | **5.1 / 5.3** | 6.1 / 6.0 |
| Mini Cooper S 1/4 mile, manual, fixed S5 | 10.1 / 10.2 | **8.5 / 8.7** | 9.2 / 9.3 |
| Vanquish Volante 1/2 mile, build search | 14.5 / 14.1 | **11.5 / 11.2** | 12.9 / 13.1 |
| Huracan EC50 1/2 mile, fixed S6 | 5.3 / 5.3 | **4.4 / 4.5** | 4.7 / 4.8 |

Own pools: 15-25 % less wall time.  One shared pool (both phases as tasks of one rayon pool) gains
less, and a worker waiting inside one phase's locked search could take up the other phase's
work: not kept.  All 24 results (value, tune, launch, controls, both phases) identical across
the three; 60 FPS results identical to the previous build.  `CSR2_PHASE_POOLS=sequential` runs the
phases one after the other (diagnostics); `CSR2_INPUT_PHASES=1` (or `=0`) solves only that phase.

## Race type: casual races solve input phase 1 only (2026-10-31)

A casual race (`"race_type": "casual"`, the default with an automatic launch) always starts in
input phase 1 (USAGE.md, *Race type*), so the optimizer solves only that phase. PC (16 threads),
`--no-cache`, two rounds each, same requests as the phases-side-by-side measurement:

| Request | casual (s) | competitive (s) | casual value = competitive's phase-1 value |
|---|---|---|---|
| BMW M3 GTR, build search | 4.1 / 3.5 | 5.2 / 5.3 | yes (4.372063; competitive delivers phase 0, 4.370861) |
| Mini, fixed build, manual | 5.3 / 5.3 | 8.7 / 8.6 | yes (12.121851, phase 1) |
| Vanquish Volante, build search | 7.3 / 7.4 | 11.5 / 11.6 | yes (6.850291; competitive delivers phase 0, 6.848638) |
| Huracán, fixed build | 2.8 / 2.7 | 4.4 / 4.5 | yes (7.869104, phase 1) |

Competitive results are identical (value, phase, controls) to the build before the switch.
Casual takes 60-79 % of the competitive wall time. For BMW and Vanquish the earlier default
delivered a phase-0 race, which a casual race cannot get; the casual result is the reachable one.

# Joint nitrous x launch rescue — 2026-11-04

The McLaren F1 EC50 half mile (manual launch) has a community record of 6.904 s; the optimizer
delivered 6.905668 at 30 FPS (input phase 0; phase 1 6.909060) and 6.905231 at 60 FPS
(tune [2.00, 0.78, 0.00]).  At 30 FPS, a wide independent search (`examples/hunt30.rs`: launch
table and RPM scans, an on-grid early-input grid over the 1→2, 2→3 and nitrous frames, 1500
multi-start control searches; `pass4/mc2`) and runs with forced nitrous levels found nothing
faster, and the tune certificate agreed with exhaustive search (`CSR2_CERT_VERIFY`).  Even the
synthetic launch-RPM bound with the delivered controls (any green state, reachable or not) is
6.905552 at 30 FPS and 6.904873 at 60 FPS, both above the 6.9045 a displayed 6.904 needs
(`{0:0.000}` rounds).  Under the model the record is not reachable at either frame rate.

At 60 FPS the scan missed a faster basin.  With nitrous forced to 1.00 the optimizer reaches
6.905001 (launch [-9, 27, 4], nitrous frame 30).  Its global pick at [2.00, 1.00, 0.00] stopped
at 6.905488 (launch [0, 45, 3], nitrous frame 36): from there the launch table alone and the
nitrous frame alone are both slower (nitrous 30 with the old launch 6.905661; the new launch with
nitrous 36 6.906146).  Only the joint move helps, which neither the launch step nor the
coordinate control search makes.

**Kept: a joint nitrous x launch rescue** (`RaceStore::nos_launch_rescue`,
`SearchContext::try_rescue`).  In every full global pick (before its adapted descent) each
nitrous frame within 8 frames of the pick's (on the input grid) is raced against the whole launch
table; the best that beats the pick is adopted, its controls re-searched (`quick_controls`), and
the move repeated (at most 4 rounds).  The rescue is only recorded, never fed back into the scan,
so the scans and every later stage run exactly as before.  After the cold or warm pipeline's own
final result, the best rescue of both scans that races faster is finalized (certificate, launch
polish), early-shift polished, and delivered only if it still beats that result.  The delivered
value can therefore only improve.

A first version that fed the joint move into the picks themselves was rejected: it changed the
scan's path, and 4 of 222 automatic-launch fixed builds ended slower (by up to 0.012 s).

A/B against `# codebase`, PC (9800X3D, 16 threads), `--no-cache`, `pass4/mc4`:

| Set | requests | faster | slower | identical | wall time A / B (s) |
|---|---:|---:|---:|---:|---|
| McLaren F1 EC50 1/2 mile manual, 60 + 30 FPS | 2 | 1 (60 FPS: 6.905231 → 6.905001) | 0 | 1 | 13.4 / 18.5 |
| fixed builds, manual, 60 FPS (every 6th of `ab_manual`) | 111 | 0 | 0 | 111 | 23.1 / 23.0 |
| fixed builds, manual, 30 FPS competitive | 111 | 0 | 0 | 111 | 11.5 / 11.5 |
| fixed builds, automatic (every 6th of `ab_requests`) | 222 | 0 | 0 | 222 | 350.4 / 357.5 |
| fixed builds, automatic (offset 3; 115 valid) | 115 | 0 | 0 | 115 | 211.8 / 218.2 |

Every identical value also has identical tune, launch and controls.  The rescue costs 0-3 % of
the wall time on the corpus; the McLaren run pays about 4 s for the extra finalization that
delivers the faster race.  6.905001 still displays as 6.905.

## Rescue only after the pipeline, for the closest picks (2026-11-05)

The first version cost too much for what it gains: every full global pick ran the joint move
(16 extra launch-table searches, up to 4 rounds) inside the scans, and the second scan repeated
the first scan's picks.  On the McLaren 60 FPS build search, 131 picks spent 92 s of CPU time on
it (2 threads), while only 2 of them, two copies of the same start 3.7e-5 behind the incumbent,
found anything.

**Now:** a full pick only records its state (value, tune, launch, controls before its descent)
when it is within `RESCUE_GAP` = 2e-4 of the scan's incumbent.  After the pipeline's own final
result, the recorded starts still within 2e-4 of that result are sorted, duplicates removed, and
at most `RESCUE_MAX` = 8 of them, the closest first, get the joint move; the best one that races
faster is finalized exactly as before.  The scans are unchanged, so every value is again identical
to the build without the rescue unless the rescue delivers a faster race.  On the McLaren the
rescue now runs 3 starts and still delivers 6.905001 (same tune, launch and controls).

Local check (2 threads; the PC A/B is in `pass4/um1`):

| Request | no rescue | rescue in the picks (2026-11-04) | rescue after the pipeline |
|---|---:|---:|---:|
| McLaren F1 EC50 1/2 mile manual, 60 FPS, build search | 74.6 s, 6.905231 | (PC: +38 %) | 74.9 s, 6.905001 |
| 12 manual fixed builds (every 60th of `ab_manual`) | 6.0 / 6.1 / 6.2 s | | 6.7 / 5.8 / 5.9 s |
| 23 automatic fixed builds (every 60th of `ab_requests`, E.C. 0) | 6.8 s | | 6.8 s |

All 35 fixed builds: identical value, tune, launch and controls.  The gap is a cost limit, not
an exactness rule: a pick further behind than 2e-4 is no longer rescued.

## Input frames in the lanes, unbounded screen, parallel start-up (2026-11-11)

Profile of a search without bounds (BMW M3 GTR 1/4 mile speed trap, fixed S5): 78 % of the CPU
time is lane racing, and a sixth of the whole run was the *scalar reference step* inside the
lanes.  A lane with a shift or the NOS input on a frame left the vector path for that frame.
Only 1.1 % of all lane-frames are such frames (24 million of 2.3 billion), but one reference
step costs more than a whole 32-lane vector frame.

**1. Input frames stay in the lanes (`lanes.rs`: `lane_inputs`).**  For a launched lane in gear
without launch boost, an input only changes the state the frame starts from: the upshift sets the
next gear, opens the clutch and computes the shift's wheelspin exactly as the reference step does
(same operations, same order), the NOS input arms the nitrous.  After that the frame is a plain
vector frame; the only difference is the throttle, which the reference step takes before the
shift (1), passed as a mask.  Launch frames, launch boost and the shift margin
(`shift_guard` > 0) still take the reference step.  `CSR2_NO_LANE_INPUTS=1` restores the old
path; `CSR2_LANE_VERIFY=1` runs the reference step beside every such frame and compares the
complete lane state bit for bit (126 million frames checked on six searches: 30/60 FPS,
automatic/manual launch, time goals, sprint and trap).

**2. The global screen races without the schedule bound (`pipeline.rs`: `screen_jobs`,
`RaceCache::plain`).**  A screened key gets two short coordinate searches and most keys are never
searched again, so building the bound's frame maps (1-3 ms per tune) cost more than the races it
saved.  Same values, same picks.  `CSR2_SCREEN_BOUNDS=1` restores the bounded screen.

**3. Start-up (`car_repository.rs`, `metadata.rs`).**  Loading the game data was 0.40 s of
single-threaded work before the first race (12 % of a 3.5 s fixed build on 16 workers).  The
source files are now decoded side by side, each file's current and fallback stage in parallel,
and the fallback rows are moved into the merged table instead of copied (row identity compared
without building a string per row).  `--car-info` 0.40 s -> 0.24 s on 2 cores; identical output
for `--car-info`, `--list-cars` and `--data-fingerprints`.

Local results (sandbox, 2 threads, `--no-cache`, CPU seconds, old binary vs new, interleaved):

| Fixed build | before | after | |
|---|---:|---:|---:|
| Huracan EC50 1/2 mile S6 | 35.5 | 33.2 | -6 % |
| BMW M3 GTR 1/4 mile S5 | 10.1 | 9.2 | -8 % |
| Mini 1/4 mile S5 | 64.4 | 58.7 | -9 % |
| BMW 0-60 | 5.2 | 4.6 | -11 % |
| Huracan 0-100 | 6.1 | 4.8 | -21 % |
| BMW 1/4 mile speed trap | 18.0 | 15.0 | -16 % |
| Huracan 1/2 mile speed trap | 130.0 | 108.5 | -17 % |
| Mini 1/4 mile manual casual | 85.6 | 77.6 | -9 % |
| BMW 1/4 mile 60 FPS | 24.0 | 21.6 | -10 % |

All nine: identical value, tune, launch and controls.  The lane change alone is -6 to -16 %
(largest where no bound applies: sprints and traps), the screen -1 to -12 % on time goals.
PC A/B: `pass4/job_li1.ps1` (requests in `pass4/li1`, results in `out/li1.txt`).

Measured, not kept:

- **Memo of schedule-bound walks** (cells keyed by schedule tail, frame and NOS windows, with a
  dominance test on speed and distance): answered 73 % of the judged candidates, but a lookup
  costs as much as the 0.5 us walk it replaces; 2-4 % slower in the interleaved run.
- **Building the bound only after N plain candidates** (N = 500 ... 20000): slower than the
  bound from the first sweep everywhere except the screen.
- **Larger frame-map cache** (`CSR2_TIED_CACHE` 256 / 1024 instead of 64): within noise, up to
  1 GB more memory.

## Start-up after a game-data update (2026-11-16)

A start-up with new game data (6.9.0, metadata update, 1291 cars) spent 22 s in the updater; 16 s
of it between "checking the current data" and "validating the new data", 4 s in the metadata
check before it.  The install step used to:

- copy every car file (77 MB, about 1300 files) and both metadata stages into `assets/backup`,
- delete the live metadata tree and copy the staged one in its place,
- load every car twice (before and after) on one thread, and compare every installed car with the
  new one by parsing both, and every fallback car on one thread.

**Now** (`game_assets.rs`: `install`, `make_backup`, `install_metadata`, `install_car_data`;
`car_fallback::preserve`):

- the backup holds only what the install changes: the list of car files with the originals of
  the cars it replaces or deletes (usually a few dozen), copies of the three derived files and the
  fallback car data, and the live metadata tree, *moved* aside by a rename (a copy only where the
  file system refuses the rename);
- the staged metadata tree is moved into place by a rename;
- the load check runs over all cars in parallel, as do the car comparison (a file with the same
  bytes is unchanged without parsing it) and the fallback comparison;
- the two metadata-service requests of a stage (required and optional blocks) are sent side by
  side;
- the log ends with `install steps: check …, backup …, metadata …, cars …, fusion capability …,
  validate …`.

Rollback restores exactly the previous state (tests `rollback_restores_changed_removed_and_added_cars`,
`rollback_restores_both_stages_tracker_and_derived_data`,
`first_install_can_back_up_and_roll_back_an_empty_data_folder`).  Nothing in the data changes:
the installed files are the same as before.

Measured on a copy of the PC data (sandbox, 2 cores, Linux, warm file cache; ignored test
`install_timing` with `CSR2_BENCH_DATA`, metadata update plus 25 changed cars):

| Install step | before | after |
|---|---:|---:|
| whole install | 3.1-3.3 s | 1.6-1.9 s |
| backup + metadata | (copies) | 0.0 s |

On Windows the copies cost far more (each new file is also scanned), which is where most of the
16 s went; the `install steps` line of the next update shows the PC's times.  The metadata check
itself takes 0.3 s without the network (`prepare_timing`); the rest of its 4 s is the metadata
service.

## Start-up without new game data (2026-12-24)

Three-stage game data, the active-OTA lookup and the new-cars list had made every start slower: the
updater sent its requests one after the other (release pointer, Google Play version, active OTA,
database version, asset catalogue, metadata, world records), then the car list was built and the
Recent runs were checked, and only then did the server start.

**Now:**

- **The server first** (`motion_csr.rs`, `startup`). With usable game data the car list is loaded, the
  server starts, and the update runs beside it exactly as the **Update** button's does: jobs stay
  queued until it is done, the Recent runs are checked after it. A first setup, `--force` and data
  whose car list does not load still update before the server starts.
- **Requests sent ahead** (`game_assets.rs`, `Ahead`). The requests an update makes when no new version
  is out follow from the installed stages, so they are all sent at its start. An answer is used only
  for exactly the request the update then makes (version, block list and hashes); anything else is
  requested as before. `CSR2_UPDATE_AHEAD=0` switches it off (diagnostics).
- Pages load the car list again only when the data, the names or the world records changed, not after
  every check; an unchanged world-record list is not written again.

| | before | after |
|---|---:|---:|
| page reachable, sandbox, 2 cores, stand-in network (each request 0.5 s, then fails), 4 runs | 3.86-3.94 s | 0.38-0.44 s |
| update check, PC, real services, nothing new, 5 runs each | 3.03-3.99 s | 1.53-1.62 s |

On the PC the page took 5.2 s before (one run). The two ways of updating leave the same 1377 files
(ignored test `update_live`). What remains before the page is the car list: about 0.24 s on the PC.

# NEON lane kernel and per-architecture builds — 2026-11-20

## Change

* **NEON lane kernel** (`simd.rs`, `mod neon`; AArch64 only): `Neon<K>` holds `4 K` lanes as `K`
  `float32x4_t`, registered as `neon16` (4 x 4 lanes, the default on ARM64) and `neon32`
  (8 x 4 lanes, half-width companion `neon16`).  Every operation is the exact binary32 instruction
  of the `LaneVec` contract: FADD/FSUB/FMUL/FDIV/FNEG (no FMLA/FMLS), ordered FCMGT/FCMGE/FCMEQ,
  `!=` as NOT FCMEQ (true for NaN), BSL blend, FCVTZS truncation, SCVTF round-to-nearest; masks
  are 0 / all ones, `mbits` = AND with the lane weights + ADDV.  NEON is part of the ARMv8-A
  baseline, so there is no runtime check.  It replaces the portable array kernels that ARM64
  builds used until now.
* **Each build carries only its own kernels** (`sweep.rs`): x86-64 builds compile AVX-512 / AVX2 /
  SSE2, ARM64 builds compile NEON, other architectures the portable arrays.  The portable kernels
  remain available for diagnostics with `cargo build --features portable-lanes`.
* **`strip = true`** in the release profile (symbol tables; no code change).

## Bit-identity

The 19 benchmark requests of `android/bench_requests.jsonl` (`--no-cache`), ARM64 binaries run
under qemu-user in the sandbox, compared with the x86-64 (AVX-512) results by `android/compare.py`
(value, tune, launch, controls, stages):

| Lane kernel | identical |
|---|---:|
| `neon16` | 19 of 19 |
| `neon32` | 19 of 19 |

The phone run (`android_test.bat`) repeats this on the device.

## Sizes (release binaries)

| Binary | before | after |
|---|---:|---:|
| `csr2-optimize`, x86-64 Linux | 5,753,304 | 4,581,328 |
| `csr2-optimize`, ARM64 | 4,461,160 | 3,423,472 |
| `motion-csr`, ARM64 | 3,670,248 | 3,227,504 |

Of the `csr2-optimize` savings, stripping is 0.72 MB (x86-64) / 0.91 MB (ARM64); dropping the
portable kernels is a further 0.46 MB on x86-64, and on ARM64 the two NEON kernels are 0.13 MB
smaller than the two portable ones they replace.

## Speed

Measured on the phone (Xiaomi 14 Pro), `android_test.bat -Lanes portable16` with the previous APK,
then `android_test.bat -Lanes neon16,neon32` with the new one: pending (to be filled in from
`android/bench_lanes_<kernel>.txt`).  Emulator timings are not representative and are not used.
The default stays `neon16` unless `neon32` is faster on every benchmark.

## Second round: profile, pair loads, `neon8` (2026-11-20)

Profile (sandbox, x86-64 with `CSR2_LANES=sse2x16`, the closest x86 analogue of 4 x 4 NEON lanes;
the 19 requests): the lane race kernel takes about 57 % of the CPU time (batch 48 %, NR leaves 8 %,
bounded 2 %), the scalar kernel 6 %, the tied-setup bound 5 % and the lane rollouts about 2 %.
Within the lane kernel the curve lookups' sample loads (`gather_pair`) are about 5 %.

* **Rollout SIMD frames: measured, not ported.**  On x86 the AVX-512 / AVX2 rollout frames
  (`tuneproof.rs`) do not change the wall time of the 19 requests (81.2 s AVX-512, 79.1 s AVX2,
  80.6 s with `CSR2_ROLLX_SIMD=0`, all 19 identical), so a NEON port would add code for no gain.
* **NEON `gather_pair`** (`simd.rs`): each lane's sample pair (v[i], v[i + 1]) is one 64-bit load
  addressed straight from the index register, de-interleaved with UZP1/UZP2, instead of the
  default's round trip of indices and samples through the stack.  Pure loads: the same values.
* **`neon8`** (`sweep.rs`): an 8-lane NEON kernel as the small-batch companion of the wider
  kernels, as `avx2x8` is on x86-64 (`QUARTER`, per architecture).  +131 KB on the ARM64
  `csr2-optimize` (3.55 MB); kept only if the phone shows a gain.

Bit-identity (qemu, the 19 requests against x86-64): `neon16` 19 of 19, `neon8` 19 of 19 (as the
only kernel, `CSR2_LANES=neon8`), `neon32` 19 of 19; x86-64 unchanged (19 of 19).

Phone: `android_test.bat -Lanes neon16,neon32 -Threads 8,6` (lane kernel x worker threads; the
Xiaomi 14 Pro has 1 + 5 + 2 cores of three speeds): pending.  First phone figure (web UI,
Hennessey F5 Revolution Roadster, purple star): 96.7 s portable, 64.1 s NEON, 58.5 s with
this round.

## Profile-guided optimization: measured, not kept (2026-11-21)

`-Cprofile-generate` build trained on 12 other cars (tiers 3+, every goal, none of the benchmark
cars), `-Cprofile-use` build timed on the 19 benchmark requests (sandbox, 2 threads, alternating):
80.8 / 78.9 s without, 79.2 / 77.9 s with PGO, 19 of 19 identical.  About 1.5 %, at the noise
level, while the build would need an instrumented training run (7x slower; on the phone too,
since an x86 profile does not fit the ARM code) and a matching `llvm-profdata`.  Not kept: the
hot code is the straight-line lane kernel, where branch and layout hints have little to work on.

## Result cache: simulation-only key, one compressed file (2026-12-19)

**Key.** The engine fingerprint covered every source file and the package version, so every
launcher, web UI or downloader change dropped the whole cache: the PC's cache held entries of nine
engines, and the optimizer of 2026-12-18 could answer none of the 31 build searches computed between
2026-12-08 and 2026-12-17, although the simulation code had not changed since 2026-12-08. The
fingerprint now covers only what can change a result (`engine/csr2-core/engine_scope.rs`: the
simulation sources, the `Cargo.toml` entries and locked versions of libc, libm, rayon and
serde_json with their dependencies, the release profile), so such changes keep every entry. A test
fails when a simulation file uses a module or crate outside the fingerprint.

**Storage.** One append-only file per engine (`cache/results-v2-<engine>.pack`): per record the
SHA-256 of the key, a CRC-32 and the value as compact JSON, raw deflate with a 32 KiB preset
dictionary of stored values (`flate2` with the pure-Rust `zlib-rs` backend). The key is kept as its
hash instead of in full (the key's request, with the fusion loadout of every cold entry, was 63 % of
the old bytes); every hit is still replayed exactly. The first write deletes the files of other
engines.

| The PC's cache | Files | Bytes | On disk (NTFS, 4 KiB clusters) |
|---|---|---|---|
| first format, all entries | 1024 | 1 939 972 | ≈ 4.0 MB |
| first format, the 379 entries of the current simulation | 379 | 721 497 | ≈ 1.5 MB |
| pack file, the same 379 entries | 1 | 45 449 | 48 KB |

Compression of the 379 values alone: 169 110 bytes as JSON, 95 774 with deflate, 30 582 with the
dictionary (chosen from the other 645 entries; a greedy choice of values gave no gain over a random
sample).

**A/B (PC, 2026-12-19).** The conversion (`tools/result_cache/convert`) carried 379 entries over and
dropped 645 of older simulation code. The new optimizer answered all 31 converted build searches
from the cache (`--cache-only`) and the Recent-runs entry stayed. Four of them computed from scratch
by the old and the new optimizer: identical to each other and to the cached answers (apart from
`cached` and `sec`). Fixed builds without cache (60 and 30 FPS, both input phases): 6 of 6 identical.
The 31 cached answers took under a second together (one `--batch` run; the file is read once per run).

## Online result cache (2026-12-19)

Local relay (`wrangler dev`, protocol 2), sandbox, 2 threads, Mini Cooper S, quarter mile, full
build search:

| Run | Time | Result |
|---|---|---|
| first user, empty caches (computes, submits: 1 confirmation) | 271 s | 12.015080451965332 |
| second sender submits the same result (2 confirmations: served) | – | – |
| third user, empty local cache (relay hit, exact replay) | 0.20 s | identical (apart from `cached`, `sec`) |
| falsified result (11.9 s claimed) for the shop request, confirmed by two fake senders | 223 s | replay rejected it, reported it, computed 12.060697555541992; a second honest user withdrew it and confirmed the real one |

Determinism, the basis of the confirmation (PC, four build searches): the results with 16, 3 and 1
threads are byte-identical (21, 40 and 103 s).

A lookup is one GET of about 2 KB; an unreachable relay costs at most the 3 s connect timeout once per
run (the run then stays offline). The engine fingerprint is unchanged: the client lives in
`online_cache.rs` and `result_cache.rs`, outside the simulation.
