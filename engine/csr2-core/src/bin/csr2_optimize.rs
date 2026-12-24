//! `csr2-optimize`: Python-free optimizer entrypoint (2026-09-29ai, cache/progress/batch 2026-09-29ak).
//!
//!     csr2-optimize [options] '<request JSON>' | -          one request (optimize.py contract)
//!     csr2-optimize [options] --batch FILE|-                JSON-lines requests -> JSON-lines results
//!     csr2-optimize [options] --precompute [--cars all|A,B] [--goals G1,G2] [--acquisitions gacha,shop]
//!     csr2-optimize --cpu-info
//!     csr2-optimize --data-fingerprints     {car: {data, car}} result-cache fingerprints of every car
//!     csr2-optimize --twins                 groups of cars with identical performance (shared results)
//!
//! Options:
//!   --out DIR / --meta DIR   game data (default: project data/out + data/metadata)
//!   --threads N              worker threads (default: request "threads", CSR2_THREADS, all CPUs);
//!                            results never depend on it
//!   --cache-dir DIR          result cache (default: CSR2_CACHE_DIR or the data folder's cache/)
//!   --no-cache               neither read nor write the cache (also CSR2_NO_CACHE)
//!   --cache-only             answer only from the cache (exit code 3 on a miss)
//!   --quiet                  no progress lines on stderr
//!   --progress-json          progress as JSON lines on stderr ({"event": "log"|"update", ...})
//!   --report                 attach `report` (launch actions, shift/NOS pattern, race + dyno milestones,
//!                            in-game tune display) to each result
//!   --full                   keep "history" / "piped" in the printed result
//!   --finalists N --max-rounds N --outer N --margin X
//!                            build-search policy (defaults 2 / 8 / 3 / 0.060, as build_search.search)
//!
//! Exit codes: 0 ok, 1 error / refused request, 2 usage, 3 cache miss (--cache-only).
//! CSR2_KERNEL=scalar selects the scalar race kernel (identical results).

use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use serde_json::{Value, json};

use csr2_core::build_search::{
    BuildKey, BuildSearchConfig, BuildSearchObserver, BuildSearchSpace, BuildSolution,
};
use csr2_core::car_repository::CarDataRepository;
use csr2_core::fusion::category_name;
use csr2_core::optimizer_request::{CACHE_MISS, RequestOptions, optimize_request_with};
use csr2_core::result_cache::{ResultCache, engine_fingerprint};
use csr2_core::sweep::Mode;

#[derive(Clone, Copy, PartialEq)]
enum Progress {
    Quiet,
    Text,
    Json,
}

/// Progress on stderr: optimize.py's text lines, or JSON events mirroring Python's `on_update`.
struct CliObserver {
    progress: Progress,
    space: Option<BuildSearchSpace>,
}

impl BuildSearchObserver for CliObserver {
    fn begin(&mut self, space: &BuildSearchSpace) -> Result<(), String> {
        self.space = Some(space.clone());
        Ok(())
    }

    fn log(&mut self, line: &str) -> Result<(), String> {
        match self.progress {
            Progress::Quiet => {}
            Progress::Text => eprintln!("{line}"),
            Progress::Json => eprintln!("{}", json!({"event": "log", "line": line})),
        }
        Ok(())
    }

    fn update(
        &mut self,
        build: &BuildKey,
        sol: &BuildSolution,
        elapsed_sec: f64,
    ) -> Result<(), String> {
        if self.progress != Progress::Json {
            return Ok(());
        }
        let describe = self
            .space
            .as_ref()
            .map(|s| s.describe(build))
            .unwrap_or_default();
        let mut stages = serde_json::Map::new();
        for (c, &st) in build.stages.iter().enumerate() {
            stages.insert(category_name(c as u8).to_string(), json!(st));
        }
        let controls: Vec<Value> = sol
            .control
            .iter()
            .map(|x| x.map_or(Value::Null, |v| json!(v)))
            .collect();
        let mut event = json!({
            "event": "update", "build": describe, "stages": stages,
            "fusion_prefix": build.prefix.iter().map(|&(c, s, p)| json!([category_name(c), s, p])).collect::<Vec<_>>(),
            "value": sol.value, "tune": sol.tune.to_vec(), "launch": sol.launch, "controls": controls,
            "sec": elapsed_sec, "final": false,
        });
        csr2_core::stage_numbers::result_out(&mut event);
        eprintln!("{event}");
        Ok(())
    }
}

struct Cli {
    out_dir: Option<String>,
    meta_dir: Option<String>,
    threads: Option<usize>,
    cache_dir: Option<String>,
    no_cache: bool,
    cache_only: bool,
    progress: Progress,
    full: bool,
    report: bool,
    batch: Option<String>,
    precompute: bool,
    cars: String,
    goals: String,
    acquisitions: String,
    cpu_info: bool,
    list_cars: bool,
    data_fingerprints: bool,
    twins: bool,
    car_info: Option<String>,
    simulate: Option<String>,
    request: Option<String>,
    config: BuildSearchConfig,
    finish_file: Option<String>,
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: csr2-optimize [--out DIR] [--meta DIR] [--threads N] [--cache-dir DIR] [--no-cache] \
               [--cache-only] [--quiet|--progress-json] [--full] [--report] [--finish-file PATH] ('<request JSON>' | - | --batch FILE|- | \
               --precompute [--cars all|A,B] [--goals G1,G2] [--acquisitions gacha,shop] | --cpu-info | --list-cars | --data-fingerprints | --twins | --car-info '<JSON>' | --simulate '<JSON>')"
    );
    ExitCode::from(2)
}

fn parse() -> Result<Cli, ()> {
    let mut c = Cli {
        out_dir: None,
        meta_dir: None,
        threads: None,
        cache_dir: None,
        no_cache: false,
        cache_only: false,
        progress: Progress::Text,
        full: false,
        report: false,
        batch: None,
        precompute: false,
        cars: "all".into(),
        goals: "quarter_mile,half_mile".into(),
        acquisitions: "gacha".into(),
        cpu_info: false,
        list_cars: false,
        data_fingerprints: false,
        twins: false,
        car_info: None,
        simulate: None,
        request: None,
        config: BuildSearchConfig::default(),
        finish_file: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or(());
        match a.as_str() {
            "--out" => c.out_dir = Some(val()?),
            "--meta" => c.meta_dir = Some(val()?),
            "--threads" => c.threads = Some(val()?.parse().map_err(|_| ())?),
            "--cache-dir" => c.cache_dir = Some(val()?),
            "--no-cache" => c.no_cache = true,
            "--cache-only" => c.cache_only = true,
            "--quiet" => c.progress = Progress::Quiet,
            "--progress-json" => c.progress = Progress::Json,
            "--full" => c.full = true,
            "--report" => c.report = true,
            "--finish-file" => c.finish_file = Some(val()?),
            "--batch" => c.batch = Some(val()?),
            "--precompute" => c.precompute = true,
            "--cars" => c.cars = val()?,
            "--goals" => c.goals = val()?,
            "--acquisitions" => c.acquisitions = val()?,
            "--cpu-info" => c.cpu_info = true,
            "--list-cars" => c.list_cars = true,
            "--data-fingerprints" => c.data_fingerprints = true,
            "--twins" => c.twins = true,
            "--car-info" => c.car_info = Some(val()?),
            "--simulate" => c.simulate = Some(val()?),
            "--finalists" => c.config.finalists = val()?.parse().map_err(|_| ())?,
            "--max-rounds" => c.config.max_rounds = val()?.parse().map_err(|_| ())?,
            "--outer" => c.config.outer = val()?.parse().map_err(|_| ())?,
            "--margin" => c.config.margin = val()?.parse().map_err(|_| ())?,
            "-h" | "--help" => return Err(()),
            _ if c.request.is_none() && !a.starts_with("--") => c.request = Some(a),
            _ => return Err(()),
        }
    }
    Ok(c)
}

/// Explicit paths stay relative to the caller; defaults are in the data folder (`project_paths`).
fn data_dir(explicit: &Option<String>, subdir: &str) -> Result<String, String> {
    if let Some(d) = explicit {
        return Ok(d.clone());
    }
    Ok(csr2_core::project_paths::discover()?
        .join("data")
        .join(subdir)
        .to_string_lossy()
        .into_owned())
}

fn cpu_info_json() -> Value {
    let c = csr2_core::cpu::info();
    json!({
        "logical": c.logical, "physical": c.physical, "smt": c.smt,
        "performance_cores": c.performance_cores, "efficiency_cores": c.efficiency_cores,
        "isa": c.isa, "lanes": c.lanes, "default_threads": csr2_core::pool::default_threads(),
        "engine_fingerprint": engine_fingerprint(),
    })
}

fn strip(mut v: Value, full: bool) -> Value {
    if !full && let Some(o) = v.as_object_mut() {
        o.remove("history");
        o.remove("piped");
    }
    v
}

fn main() -> ExitCode {
    // 2026-09-30au: CSR2_PRUNE_STATS=1 prints mid-race abandonment counters at exit (diagnostics).
    struct PruneStats;
    impl Drop for PruneStats {
        fn drop(&mut self) {
            csr2_core::trace::dump();
            if std::env::var_os("CSR2_LANE_VERIFY").is_some() {
                eprintln!(
                    "lane verify: {} input frames checked against the reference step",
                    csr2_core::lanes::LANE_VERIFIED.load(std::sync::atomic::Ordering::Relaxed)
                );
            }
            if csr2_core::race_cache::free_verify() {
                let v: Vec<u64> = csr2_core::race_cache::FREE_VERIFIED
                    .iter()
                    .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
                    .collect();
                eprintln!(
                    "free verify: {} exact races checked, largest bound/value {:.6}",
                    v[0],
                    v[1] as f64 / 1e6
                );
            }
            if std::env::var_os("CSR2_GUARD_STATS").is_some() || csr2_core::sweep::guard_verify() {
                eprintln!(
                    "shift margin: look-aheads open (calls, frames) / bounded (calls, frames) {:?}; lane races verified {:?}",
                    csr2_core::kernel::GUARD_STATS,
                    csr2_core::sweep::GUARD_VERIFIED
                );
            }
            if std::env::var_os("CSR2_PRUNE_STATS").is_some() {
                eprintln!(
                    "launch table: bounded / raced {:?}",
                    csr2_core::sweep::PRES_CUT_STATS
                );
                eprintln!(
                    "tied maps: sets / blocks / walk ns / set-build ns {:?}",
                    csr2_core::tuneproof::TIED_BUILDS
                );
                eprintln!(
                    "tied: attempts {} dropped {}",
                    csr2_core::sweep::TIED_STATS[0].load(std::sync::atomic::Ordering::Relaxed),
                    csr2_core::sweep::TIED_STATS[1].load(std::sync::atomic::Ordering::Relaxed)
                );
                let v: Vec<u64> = csr2_core::sweep::PRUNE_STATS
                    .iter()
                    .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
                    .collect();
                eprintln!(
                    "prune: checks {} dropped {} sweep candidates plain {} bounded {} verified {}",
                    v[0],
                    v[1],
                    v[2],
                    v[3],
                    csr2_core::race_cache::PRUNE_VERIFIED
                        .load(std::sync::atomic::Ordering::Relaxed)
                );
            }
        }
    }
    let _prune_stats = PruneStats;
    csr2_core::trace::start(); // CSR2_UTIL_TRACE=<file>: utilization trace (diagnostics)
    let Ok(cli) = parse() else { return usage() };
    if let Some(path) = cli.finish_file.clone() {
        // "finish now": the launcher creates this file; the search then returns its best
        // complete result so far (never cached).  A file is the one signal that works alike on
        // every platform and through a hidden console.
        std::thread::spawn(move || {
            let path = std::path::PathBuf::from(path);
            loop {
                if path.exists() {
                    csr2_core::pool::request_finish();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
    }
    if cli.cpu_info {
        println!(
            "{}",
            serde_json::to_string_pretty(&cpu_info_json()).unwrap()
        );
        return ExitCode::SUCCESS;
    }
    let mode = if std::env::var("CSR2_KERNEL")
        .map(|v| v == "scalar")
        .unwrap_or(false)
    {
        Mode::Scalar
    } else {
        Mode::Lanes
    };
    let (out_dir, meta_dir) = match data_dir(&cli.out_dir, "out")
        .and_then(|out| data_dir(&cli.meta_dir, "metadata").map(|meta| (out, meta)))
    {
        Ok(dirs) => dirs,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(1);
        }
    };
    let repo = match CarDataRepository::new(&out_dir, &meta_dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(1);
        }
    };
    if cli.twins {
        // cars with identical performance: groups sharing every optimizer result
        return match repo.performance_twins() {
            Ok(groups) => {
                let cars: usize = groups.iter().map(Vec::len).sum();
                println!(
                    "{}",
                    json!({"groups": groups, "group_count": groups.len(), "cars": cars})
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        };
    }
    if cli.data_fingerprints {
        // car-scoped result-cache fingerprints (diagnostics: which cars an update touched)
        let text =
            std::fs::read_to_string(Path::new(&out_dir).join("index.json")).unwrap_or_default();
        let idx: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let mut cars: Vec<String> = idx
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        if let Ok(view) = csr2_core::car_fallback::effective_index(
            Path::new(&out_dir),
            csr2_core::metadata::data_mode(Path::new(&meta_dir)),
        ) {
            cars = view.keys().cloned().collect();
        }
        cars.sort();
        let mut out = serde_json::Map::new();
        for car in cars {
            let row = match (repo.data_fingerprint(&car), repo.car_fingerprint(&car)) {
                (Ok(d), Ok(c)) => json!({"data": d, "car": c}),
                (Err(e), _) | (_, Err(e)) => json!({"error": e}),
            };
            out.insert(car, row);
        }
        println!("{}", Value::Object(out));
        return ExitCode::SUCCESS;
    }
    if cli.list_cars || cli.car_info.is_some() || cli.simulate.is_some() {
        let r = if cli.list_cars {
            csr2_core::webinfo::car_list(&repo)
        } else if let Some(raw) = &cli.simulate {
            serde_json::from_str::<Value>(raw)
                .map_err(|e| format!("invalid JSON: {e}"))
                .and_then(|v| csr2_core::stage_numbers::request_in(&v))
                .and_then(|v| csr2_core::optimizer_request::simulate(&repo, &v))
                .map(|mut v| {
                    csr2_core::stage_numbers::result_out(&mut v);
                    v
                })
        } else {
            serde_json::from_str::<Value>(cli.car_info.as_deref().unwrap())
                .map_err(|e| format!("invalid JSON: {e}"))
                .and_then(|v| csr2_core::webinfo::car_info(&repo, &v))
                .map(|mut v| {
                    csr2_core::stage_numbers::car_info_out(&mut v);
                    v
                })
        };
        return match r {
            Ok(v) => {
                println!("{v}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        };
    }
    let cache = if cli.no_cache || std::env::var_os("CSR2_NO_CACHE").is_some() {
        ResultCache::disabled()
    } else {
        match cli
            .cache_dir
            .clone()
            .or_else(|| std::env::var("CSR2_CACHE_DIR").ok())
            .map(Ok)
            .unwrap_or_else(|| {
                csr2_core::project_paths::discover()
                    .map(|d| d.join("cache").to_string_lossy().into_owned())
            }) {
            // the shared relay behind it, when the launcher (or the caller) sets CSR2_ONLINE_CACHE
            Ok(dir) => {
                ResultCache::new(dir).with_online(csr2_core::online_cache::Online::from_env())
            }
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(1);
            }
        }
    };
    let threads_for = |req: &Value| -> usize {
        cli.threads
            .or_else(|| {
                req.get("threads")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
            })
            .unwrap_or_else(csr2_core::pool::default_threads)
            .max(1)
    };
    let mut observer = CliObserver {
        progress: cli.progress,
        space: None,
    };
    let run =
        |req: &Value, observer: &mut CliObserver, cache_only: bool| -> Result<Value, String> {
            let mut opts = RequestOptions {
                threads: threads_for(req),
                mode,
                cache: &cache,
                cache_only,
                observer,
                config: cli.config.clone(),
                report: cli.report,
                input_grid: None, // set per input phase by the request (`fps`)
            };
            // requests and results count upgrades (0 = Stock … 6 = S6); the optimizer counts
            // from S1 (`stage_numbers`)
            let internal = csr2_core::stage_numbers::request_in(req)?;
            let mut out = optimize_request_with(&repo, &internal, &mut opts)?;
            csr2_core::stage_numbers::result_out(&mut out);
            Ok(out)
        };

    if cli.precompute {
        // Unconstrained build searches for every car x goal x acquisition, skipping cached ones.
        let cars: Vec<String> = if cli.cars == "all" {
            let text =
                std::fs::read_to_string(Path::new(&out_dir).join("index.json")).unwrap_or_default();
            let idx: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let mut v: Vec<String> = idx
                .as_object()
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default();
            v.sort();
            v
        } else {
            cli.cars.split(',').map(str::to_string).collect()
        };
        let stdout = std::io::stdout();
        for car in &cars {
            for goal in cli.goals.split(',') {
                for acq in cli.acquisitions.split(',') {
                    let req = json!({"id": "pre", "car": car, "goal": goal, "acquisition": acq});
                    let t = Instant::now();
                    let row = match run(&req, &mut observer, false) {
                        Ok(r) => {
                            json!({"car": car, "goal": goal, "acquisition": acq, "value": r["value"],
                                        "build": r["build"], "cached": r.get("cached").cloned().unwrap_or(json!(false)),
                                        "sec": t.elapsed().as_secs_f64()})
                        }
                        Err(e) => json!({"car": car, "goal": goal, "acquisition": acq, "error": e}),
                    };
                    let mut lock = stdout.lock();
                    let _ = writeln!(lock, "{row}");
                    let _ = lock.flush();
                }
            }
        }
        return ExitCode::SUCCESS;
    }

    if let Some(batch) = &cli.batch {
        let reader: Box<dyn BufRead> = if batch == "-" {
            Box::new(std::io::BufReader::new(std::io::stdin()))
        } else {
            match std::fs::File::open(batch) {
                Ok(f) => Box::new(std::io::BufReader::new(f)),
                Err(e) => {
                    eprintln!("error: {batch}: {e}");
                    return ExitCode::from(1);
                }
            }
        };
        let stdout = std::io::stdout();
        let mut failures = 0usize;
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let row = match serde_json::from_str::<Value>(&line) {
                Ok(req) => match run(&req, &mut observer, cli.cache_only) {
                    Ok(r) => json!({"ok": true, "result": strip(r, cli.full)}),
                    Err(e) => {
                        failures += 1;
                        json!({"ok": false, "error": e, "request": req})
                    }
                },
                Err(e) => {
                    failures += 1;
                    json!({"ok": false, "error": format!("invalid request JSON: {e}")})
                }
            };
            let mut lock = stdout.lock();
            let _ = writeln!(lock, "{row}");
            let _ = lock.flush();
        }
        return if failures == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    let Some(mut text) = cli.request.clone() else {
        return usage();
    };
    if text == "-" {
        text.clear();
        if std::io::stdin().read_to_string(&mut text).is_err() {
            eprintln!("error: cannot read request from stdin");
            return ExitCode::from(2);
        }
    }
    let req: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: invalid request JSON: {e}");
            return ExitCode::from(2);
        }
    };
    match run(&req, &mut observer, cli.cache_only) {
        Ok(out) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&strip(out, cli.full)).unwrap()
            );
            ExitCode::SUCCESS
        }
        Err(e) if e == CACHE_MISS => {
            eprintln!("error: {e}");
            ExitCode::from(3)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}
