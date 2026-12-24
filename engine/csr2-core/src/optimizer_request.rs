//! Native optimizer request entrypoint (2026-09-29ai): one user JSON request -> result JSON.
//!
//! This is the Rust counterpart of `optimize.py`'s `optimize(request)` for both modes:
//!
//! * **build search** (no `"stages"`): native build-domain resolution + native build-search owner;
//! * **fixed build** (`"stages"` given): Scenario-equivalent validation of the explicit stages and
//!   `fusion_prefix`, displayed-PP limit check, native cold optimizer, displayed PP/EVO.
//!
//! The output mirrors the Python result dictionary field for field (values are exact replays of
//! the reported build/tune/launch/controls).
//!
//! 2026-09-29ak: native persistent result cache (`result_cache`). Build searches and fixed builds
//! are cached under a canonical request; a constrained search reuses the cached unconstrained
//! result when it satisfies the limits (Python `_unconstrained_hit`). **Every hit is re-replayed
//! exactly before it is returned**; a mismatch removes the entry and recomputes. Progress lines and
//! incumbent updates stream through a `BuildSearchObserver`.

use std::collections::HashMap;
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::build_domain::{
    BuildRestrictions, DEFAULT_FRAME_COUNT, DEFAULT_MAX_TIME, ResolvedBuildDomain, py_int,
};
use crate::build_search::{
    BuildKey, BuildSearchConfig, BuildSearchObserver, BuildSearchResult, BuildSearchSpace,
    SilentObserver,
};
use crate::car_repository::CarDataRepository;
use crate::control_search::Control;
use crate::fusion::{CATEGORY_COUNT, category_code, category_name};
use crate::optimizer_context::{AXIS_NAMES, TuneLimits};
use crate::result_cache::{ResultCache, SHARED_CAR, for_car, key_payload};
use crate::sweep::Mode;

/// Exact user replay. This entrypoint deliberately never calls a search routine.
/// Run in a separate CLI process, since launch mode is process-local kernel state.
pub fn simulate(repo: &CarDataRepository, request: &Value) -> Result<Value, String> {
    let mut state = json!({});
    for k in ["car", "goal", "ec_level", "acquisition", "restoration"] {
        if let Some(v) = request.get(k) {
            state[k] = v.clone();
        }
    }
    let manual = request["launch_mode"].as_str().unwrap_or("auto");
    if !["auto", "manual"].contains(&manual) {
        return Err("invalid launch mode".into());
    }
    crate::kernel::set_manual_launch(manual == "manual");
    crate::kernel::set_shift_guard(0);
    let weather = crate::track_conditions::from_request(
        request,
        Some(repo.meta_dir()),
        request["car"].as_str().unwrap_or(""),
    )?;
    crate::kernel::set_weather(weather.as_ref().map(|w| w.2));
    // 30 FPS (default) replays on the input grid of `input_phase` (2026-10-30)
    let fps = parse_fps(request.get("fps"))?;
    let phase = match request.get("input_phase") {
        None | Some(Value::Null) => INPUT_PHASES[0],
        Some(v) => v
            .as_i64()
            .filter(|p| (0..=1).contains(p))
            .ok_or("input_phase must be 0 or 1")? as i32,
    };
    let grid = (fps == 30).then_some(phase);
    // an input frame acts on the next physics frame (`report::INPUT_LEAD`)
    let on_grid = |input: i64| crate::kernel::on_grid(grid, input as i32 + 1);
    let grid_error = |what: &str| {
        format!(
            "at 30 FPS with input phase {phase} {what} must be on {} input frames",
            if phase == 0 { "odd" } else { "even" }
        )
    };
    let mut domain = repo.resolve_build_domain(&BuildRestrictions::from_json(&state)?)?;
    domain.input_grid = grid;
    let defaults = std::array::from_fn(|c| *domain.stage_options[c].iter().max().unwrap());
    let stages = explicit_stages(
        request.get("stages").unwrap_or(&stages_json(&defaults)),
        &domain.stage_options,
        domain.is_ev,
    )?;
    let (profile, slots) = repo.state_slots(&domain.crdb, domain.ec_level, domain.acquisition)?;
    let mut loadout = HashMap::new();
    if let Some(fusions) = request.get("fusions") {
        for entry in fusions
            .as_array()
            .ok_or("fusions must be a list of [category, stage, slot]")?
        {
            let a = entry
                .as_array()
                .filter(|a| a.len() == 3)
                .ok_or("invalid fusion slot")?;
            let c = a[0]
                .as_str()
                .and_then(category_code)
                .ok_or("invalid fusion category")?;
            let s = a[1].as_u64().ok_or("invalid fusion stage")? as usize;
            let i = a[2].as_u64().ok_or("invalid fusion index")? as usize;
            let grade = slots
                .iter()
                .find(|(k, _)| *k == (c, s))
                .and_then(|(_, g)| g.get(i))
                .ok_or("unknown fusion slot")?;
            if s as i64 > stages[c as usize] as i64 {
                return Err("fusion on unfitted upgrade".into());
            }
            if loadout.insert((c, s, i), *grade).is_some() {
                return Err("duplicate fusion slot".into());
            }
        }
        // fusions fill a stage's slots in order: slot i needs slot i-1 fused
        if loadout
            .keys()
            .any(|&(c, s, i)| i > 0 && !loadout.contains_key(&(c, s, i - 1)))
        {
            return Err(
                "fusion slots fill in order: a fused slot needs the slot before it fused".into(),
            );
        }
    } else {
        for ((c, s), grades) in &slots {
            if *s as i32 <= stages[*c as usize] {
                for (i, g) in grades.iter().enumerate() {
                    loadout.insert((*c, *s, i), *g);
                }
            }
        }
    }
    let ctx = repo.search_context(
        &domain.crdb,
        domain.goal.metric,
        domain.goal.run_distance,
        Some(stages),
        Some(profile as i32),
        true,
        true,
        Some(&loadout),
        domain.tune_scope(),
        None,
        None,
        DEFAULT_FRAME_COUNT,
        DEFAULT_MAX_TIME,
        domain.input_grid,
    )?;
    let mut tune = ctx.neutral_tune();
    if let Some(v) = request.get("tune") {
        let a = v
            .as_array()
            .filter(|a| a.len() == 3)
            .ok_or("tune requires three values")?;
        for i in 0..3 {
            let x = a[i].as_f64().ok_or("invalid tune value")?;
            if ctx.optimizer.axes[i].len() == 1 {
                tune[i] = ctx.optimizer.axes[i][0];
                continue;
            }
            tune[i] = *ctx.optimizer.axes[i]
                .iter()
                .find(|y| (**y - x).abs() < 0.00001)
                .ok_or("tune is locked or outside its legal steps")?;
        }
    }
    let (pres, programs) = ctx.launch_table();
    let mut reachable: Vec<(f64, Vec<i64>)> = pres
        .iter()
        .zip(programs)
        .map(|(p, l)| (p[0], l.to_vec()))
        .collect();
    // one program per launch RPM, the most human one (`prerace::LaunchCandidate::rank`)
    let (start, _) = ctx.optimizer.race_setup.launch_family();
    let pre_car = ctx.optimizer.race_setup.pre_car;
    let rank =
        |p: &[i64]| crate::prerace::launch_candidate(&pre_car, start, p, grid).map(|c| c.rank(0));
    reachable.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| rank(&a.1).cmp(&rank(&b.1)))
            .then(a.1.cmp(&b.1))
    });
    reachable.dedup_by(|a, b| a.0 == b.0);
    let launch = if let Some(v) = request.get("launch") {
        let p: Vec<i64> = v
            .as_array()
            .ok_or("launch requires three or five segments")?
            .iter()
            .map(|x| x.as_i64().ok_or("invalid launch segment".to_string()))
            .collect::<Result<_, _>>()?;
        // the same legality as the optimizer's programs (`prerace::launch_program_error`)
        let (start, _) = ctx.optimizer.race_setup.launch_family();
        if let Some(e) = crate::prerace::launch_program_error(&p, start, grid) {
            return Err(e);
        }
        if manual == "auto" && crate::kernel::split_launch(p[0]).0 != 0 {
            return Err("automatic launch must start on green".into());
        }
        p
    } else {
        let (_, _, pre, _) = ctx.optimizer.dyno_inputs(tune[0], tune[1], tune[2])?;
        reachable
            .iter()
            .min_by(|a, b| {
                (a.0 - pre.rpm as f64)
                    .abs()
                    .total_cmp(&(b.0 - pre.rpm as f64).abs())
            })
            .ok_or("no reachable launch states")?
            .1
            .clone()
    };
    let limits = crate::report::shift_limits(&ctx, &launch);
    let mut normalized = request.clone();
    if let Some(v) = request.get("gear_frames") {
        let mut gears = v.as_array().ok_or("gear_frames must be a list")?.clone();
        let clamp = request["clamp_gear_frames"].as_bool().unwrap_or(false);
        let count = ctx.optimizer.race_setup.car.ngears as usize - 1;
        if clamp {
            gears.resize(count, json!(-1));
        }
        if gears.len() != count {
            return Err("gear_frames requires one entry per upshift".into());
        }
        let mut active = Vec::new();
        let mut adjusted = Vec::new();
        let mut unused = false;
        let mut earliest = limits["first_shift_min"].as_i64().unwrap();
        for frame in gears {
            let mut f = frame.as_i64().ok_or("gear frame must be an integer")?;
            let max_frame = limits["max_frame"].as_i64().unwrap();
            if clamp {
                f = if f == -1 || unused || earliest > max_frame {
                    -1
                } else {
                    let f = f.max(earliest).min(max_frame);
                    // onto the input grid: the next rendered frame's read
                    if on_grid(f) { f } else { f + 1 }
                };
            }
            adjusted.push(f);
            if f == -1 {
                unused = true;
                continue;
            }
            if unused {
                return Err("a gear cannot be used after an unused gear".into());
            }
            if f < earliest || f > max_frame {
                return Err(format!(
                    "gear shift must be between {earliest} and {max_frame}, or -1 for unused"
                ));
            }
            if !on_grid(f) {
                return Err(grid_error("gear shifts"));
            }
            active.push(f);
            earliest = f + limits["shift_gap"].as_i64().unwrap();
        }
        normalized["shift_frames"] = json!(active);
        normalized["gear_frames"] = json!(adjusted);
    }
    let mut nos_adjusted = false;
    let control = if let Some(v) = normalized.get("shift_frames") {
        let frames = v.as_array().ok_or("shift_frames must be a list")?;
        if frames.len() > crate::kernel::MAX_SHIFTS {
            return Err("too many shift inputs".into());
        }
        let mut c = Vec::new();
        let mut previous = -1;
        for f in frames {
            let f = f
                .as_i64()
                .filter(|f| (0..1799).contains(f))
                .ok_or("shift input must be an integer from 0 to 1798")? as i32;
            if f <= previous {
                return Err("shift frames must be increasing and distinct".into());
            }
            if !on_grid(f as i64) {
                return Err(grid_error("shift inputs"));
            }
            previous = f;
            c.push(Some(f + 1));
        }
        let nos = match request.get("nitrous_frame") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let mut f = v
                    .as_i64()
                    .filter(|f| (0..1799).contains(f))
                    .ok_or("invalid nitrous input frame")?;
                if !on_grid(f) {
                    if !request["clamp_gear_frames"].as_bool().unwrap_or(false) || f >= 1798 {
                        return Err(grid_error("the nitrous input"));
                    }
                    // onto the input grid: the next rendered frame's read
                    f += 1;
                    nos_adjusted = true;
                }
                Some(f as i32 + 1)
            }
        };
        c.push(nos);
        c
    } else {
        let (_, shifts, nos) =
            ctx.optimizer
                .goal_dyno_value(tune[0], tune[1], tune[2], domain.goal.run_distance)?;
        // on the input grid at 30 FPS: each input on the next rendered frame's read
        let mut shifts: Vec<i32> = shifts
            .into_iter()
            .map(|f| crate::kernel::grid_ceil(grid, f))
            .collect();
        shifts.dedup();
        let mut c: Control = shifts.into_iter().map(Some).collect();
        c.push(nos.map(|f| crate::kernel::grid_ceil(grid, f)));
        c
    };
    let value = ctx.replay_solution(tune, &launch, control.clone())?;
    let report = crate::report::solution_report(&ctx, tune, &launch, &control, value)?;
    let trace = crate::report::simulation_trace(&ctx, tune, &launch, &control)?;
    let mut gear_frames = vec![-1i64; ctx.optimizer.race_setup.car.ngears as usize - 1];
    if let Some(v) = normalized.get("gear_frames") {
        gear_frames = v
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_i64().unwrap())
            .collect();
    } else if let Some(shifts) = report["shifts"].as_array() {
        for shift in shifts {
            gear_frames[shift["to_gear"].as_u64().unwrap() as usize - 2] =
                shift["input_frame"].as_i64().unwrap();
        }
    }
    state["gear_frames"] = json!(gear_frames);
    let rating = ctx.displayed_rating(tune)?;
    let mut fusions: Vec<_> = loadout.keys().copied().collect();
    fusions.sort();
    state["stages"] = stages_json(&stages);
    state["fusions"] = json!(
        fusions
            .iter()
            .map(|(c, s, i)| json!([category_name(*c), s, i]))
            .collect::<Vec<_>>()
    );
    state["tune"] = json!(tune);
    state["launch"] = json!(launch);
    state["launch_mode"] = json!(manual);
    state["fps"] = json!(fps);
    if fps == 30 {
        state["input_phase"] = json!(phase);
    }
    state["shift_frames"] = json!(
        control[..control.len() - 1]
            .iter()
            .map(|f| f.unwrap() - 1)
            .collect::<Vec<_>>()
    );
    state["nitrous_frame"] = json!(control.last().unwrap().map(|f| f - 1));
    if let Some((r, variance, w)) = &weather {
        state["track_condition"] = crate::track_conditions::describe(r, *variance, w);
    }
    Ok(
        json!({"setup":state, "value":value, "finished":value.is_finite(),
        "display": if domain.goal.maximise {-value} else {value}, "unit":domain.goal.unit,
        "pp":rating.as_ref().map(|r|r.pp), "evo":rating.as_ref().map(|r|r.evo),
        "axes":ctx.optimizer.axes, "reachable_launches":reachable.iter().map(|(rpm,p)|json!({"rpm":rpm,"program":p})).collect::<Vec<_>>(),
        "report":report, "trace":trace, "shift_limits":limits, "shift_frames_adjusted":request.get("gear_frames").is_some() && request.get("gear_frames") != normalized.get("gear_frames"),
        "nitrous_frame_adjusted":nos_adjusted}),
    )
}

/// Python `round(x, 2)` (correctly rounded decimal, ties-to-even on the exact binary value).
pub fn py_round2(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.2}").parse::<f64>().unwrap_or(x)
}

/// `optimize._truncate3`: three decimals, truncated (no longer used for the headline, which
/// follows the game's rounding).
pub fn truncate3(v: f64) -> f64 {
    (v * 1000.0 + 1e-9).floor() / 1000.0
}

fn control_json(c: &Control) -> Value {
    Value::Array(
        c.iter()
            .map(|x| x.map_or(Value::Null, |v| json!(v)))
            .collect(),
    )
}

fn stages_json(stages: &[i32; CATEGORY_COUNT]) -> Value {
    let mut m = Map::new();
    for (c, &s) in stages.iter().enumerate() {
        m.insert(category_name(c as u8).to_string(), json!(s));
    }
    Value::Object(m)
}

fn tune_status(certified: bool) -> &'static str {
    if certified {
        "tune proven optimal under the delivered launch + controls"
    } else {
        "tune best found"
    }
}

/// `optimize.optimize` post-processing shared by both modes.
fn finish(mut out: Map<String, Value>, domain: &ResolvedBuildDomain, t0: Instant) -> Value {
    let value = out.get("value").and_then(Value::as_f64).unwrap_or(f64::NAN);
    let g = domain.goal;
    out.insert("goal".into(), json!(g.key));
    // `value` is the minimised metric (a speed trap negated); `display` the user-facing number
    let result = if g.maximise { -value } else { value };
    out.insert("result_unit".into(), json!(g.unit));
    // the game prints race times and speeds with `{0:0.000}` (rounded, not truncated:
    // `RaceTime::Update`, `UIAnimatedTextValue::LateUpdate` on the result screen,
    // `RaceRewardScreen::SetStatsText`), so the headline is shown the same way
    out.insert("display".into(), json!(crate::report::game3(result as f32)));
    out.insert(
        "sec".into(),
        json!((t0.elapsed().as_secs_f64() * 10.0).round() / 10.0),
    );
    if crate::pool::finished_early() {
        // "finish now": a complete, replayable result, but the search behind it was cut short
        out.insert("finished_early".into(), json!(true));
        let status = out
            .get("proof_status")
            .and_then(Value::as_str)
            .unwrap_or("best found");
        out.insert(
            "proof_status".into(),
            json!(format!(
                "{status}; stopped early on request: the remaining search was skipped"
            )),
        );
    }
    Value::Object(out)
}

fn search_output(
    domain: &ResolvedBuildDomain,
    space: &BuildSearchSpace,
    r: &BuildSearchResult,
    request: &Value,
    t0: Instant,
) -> Value {
    let mut out = Map::new();
    out.insert("car".into(), json!(domain.crdb));
    out.insert("build".into(), json!(space.describe(&r.build)));
    out.insert("stages".into(), stages_json(&r.build.stages));
    out.insert(
        "fusion_prefix".into(),
        Value::Array(
            r.build
                .prefix
                .iter()
                .map(|&(c, s, p)| json!([category_name(c), s, p]))
                .collect(),
        ),
    );
    out.insert("value".into(), json!(r.solution.value));
    out.insert("tune".into(), json!(r.solution.tune.to_vec()));
    out.insert("launch".into(), json!(r.solution.launch));
    out.insert("controls".into(), control_json(&r.solution.control));
    out.insert(
        "certified_under_final".into(),
        json!(r.solution.certified_under_final),
    );
    out.insert("pp".into(), json!(r.pp));
    out.insert("evo".into(), json!(r.evo));
    out.insert("evo_ok".into(), json!(r.evo_ok));
    out.insert("start_value".into(), json!(r.start_value));
    out.insert("builds_screened".into(), json!(r.builds_screened));
    out.insert("builds_piped".into(), json!(r.builds_piped));
    out.insert(
        "piped".into(),
        Value::Array(
            r.piped
                .iter()
                .map(|p| json!({"build": space.describe(&p.build), "value": p.value}))
                .collect(),
        ),
    );
    out.insert(
        "history".into(),
        Value::Array(
            r.history
                .iter()
                .map(|h| {
                    let mut m = Map::new();
                    m.insert("step".into(), json!(h.step));
                    if let Some(mv) = &h.movement {
                        m.insert("move".into(), json!(mv));
                    }
                    m.insert("build".into(), json!(h.build));
                    m.insert("value".into(), json!(h.value));
                    Value::Object(m)
                })
                .collect(),
        ),
    );
    out.insert("request".into(), request.clone());
    let status = tune_status(r.solution.certified_under_final);
    out.insert("proof_status".into(), json!(format!(
        "best found: {status}; launch + controls by exact local search; build by heuristic build search (no proof over other builds)")));
    out.insert("mode".into(), json!("build search"));
    finish(out, domain, t0)
}

/// Fusion prefix: ((category name, stage index), slot count).
type FusionPrefix = Vec<((String, usize), i64)>;

/// `progression_build.parse_fusion_prefix` for the JSON form {"CAT": [p_S1, p_S2, ...]}.
fn parse_fusion_prefix(v: Option<&Value>) -> Result<Option<FusionPrefix>, String> {
    let Some(v) = v else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    let obj = v
        .as_object()
        .ok_or_else(|| "fusion_prefix must be an object {CATEGORY: [p_S1, ...]}".to_string())?;
    let mut out: Vec<((String, usize), i64)> = Vec::new();
    for (k, list) in obj {
        let items = list
            .as_array()
            .ok_or_else(|| format!("fusion_prefix[{k}] must be a list"))?;
        for (stage, p) in items.iter().enumerate() {
            if p.is_null() {
                continue;
            }
            let p = py_int(p, "fusion_prefix")?;
            let key = (k.clone(), stage);
            match out.iter_mut().find(|(kk, _)| *kk == key) {
                Some(slot) => slot.1 = p,
                None => out.push((key, p)),
            }
        }
    }
    Ok(Some(out))
}

/// Scenario's explicit-stage validation (`suite_runner.Scenario.__init__`).
fn explicit_stages(
    v: &Value,
    opts: &[Vec<i32>; CATEGORY_COUNT],
    is_ev: bool,
) -> Result<[i32; CATEGORY_COUNT], String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "stages must be an object {CATEGORY: stage}".to_string())?;
    let mut want: Vec<(String, i64)> = Vec::new();
    for (k, x) in obj {
        want.push((k.clone(), py_int(x, "stages")?));
    }
    let mut names: Vec<&str> = (0..CATEGORY_COUNT)
        .map(|c| category_name(c as u8))
        .collect();
    let given: std::collections::BTreeSet<&str> = want.iter().map(|(k, _)| k.as_str()).collect();
    let legal: std::collections::BTreeSet<&str> = names.iter().copied().collect();
    if given != legal {
        names.sort_unstable();
        let shown = names
            .iter()
            .map(|n| format!("'{n}'"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "explicit stages must name every category [{shown}]"
        ));
    }
    // the legal stages as requests write them (0 = Stock … 6 = S6, `stage_numbers`)
    let tuple = |v: &Vec<i32>| {
        if v.len() == 1 {
            format!("({},)", v[0] + 1)
        } else {
            format!(
                "({})",
                v.iter()
                    .map(|x| (x + 1).to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    };
    let bad: Vec<(&str, u8)> = want
        .iter()
        .filter_map(|(k, s)| {
            let c = category_code(k)?;
            (!opts[c as usize].iter().any(|&o| o as i64 == *s)).then_some((k.as_str(), c))
        })
        .collect();
    if !bad.is_empty() {
        let names = bad
            .iter()
            .map(|(k, _)| format!("'{k}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let legal = bad
            .iter()
            .map(|(_, c)| tuple(&opts[*c as usize]))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!("illegal stage for [{names}] (legal: [{legal}])"));
    }
    let mut stages = [-1i32; CATEGORY_COUNT];
    for (k, s) in &want {
        stages[category_code(k).unwrap() as usize] = *s as i32;
    }
    if is_ev && stages[6] < 0 && stages[..6].iter().any(|&x| x >= 0) {
        return Err("illegal build: on an EV every upgrade requires Transmission S1 first".into());
    }
    Ok(stages)
}

fn py_opt_int(v: Option<i32>) -> String {
    v.map_or("None".to_string(), |x| x.to_string())
}

fn fixed_build(
    repo: &CarDataRepository,
    request: &Value,
    opts: &mut RequestOptions<'_>,
    t0: Instant,
) -> Result<Value, String> {
    let (threads, mode) = (opts.threads, opts.mode);
    // Scenario ignores fusion constraints for fixed builds; the build-search keys are consumed here.
    let mut stripped = request.clone();
    if let Some(o) = stripped.as_object_mut() {
        o.remove("fusion_required");
        o.remove("fusion_forbidden");
    }
    let restrictions = BuildRestrictions::from_json(&stripped)?;
    let car = repo.car_domain_info(&restrictions.crdb)?;
    let stages_value = request.get("stages").cloned().unwrap_or(Value::Null);
    let mut domain = repo.resolve_build_domain_with(&restrictions, &|opts| {
        explicit_stages(&stages_value, opts, car.is_ev).map(|_| ())
    })?;
    domain.input_grid = opts.input_grid;
    let stages = explicit_stages(&stages_value, &domain.stage_options, domain.is_ev)?;
    let prefix = parse_fusion_prefix(request.get("fusion_prefix"))?;

    // Scenario build kwargs: explicit prefix loadout / E.C. loadout / builder default max fusion.
    let (profile, slots) = repo.state_slots(&domain.crdb, domain.ec_level, domain.acquisition)?;
    let loadout: Option<HashMap<(u8, usize, usize), i32>> = if let Some(prefix) = &prefix {
        for ((cat, stage), p) in prefix {
            let fitted = category_code(cat)
                .filter(|&c| category_name(c) == cat)
                .map_or(-1, |c| stages[c as usize]);
            if *stage as i64 > fitted as i64 && *p > 0 {
                return Err(format!(
                    "fusion prefix on unfitted stage {cat} S{}",
                    stage + 1
                ));
            }
            let n = category_code(cat)
                .filter(|&c| category_name(c) == cat)
                .and_then(|c| slots.iter().find(|(k, _)| *k == (c, *stage)))
                .map_or(0, |(_, g)| g.len());
            if !(0 <= *p && *p <= n as i64) {
                return Err(format!(
                    "fusion prefix {p} outside 0..{n} for {cat} S{}",
                    stage + 1
                ));
            }
        }
        let mut l = HashMap::new();
        for ((c, stage), grades) in &slots {
            if *stage as i32 > stages[*c as usize] {
                continue;
            }
            let p = prefix
                .iter()
                .find(|((k, s), _)| k == category_name(*c) && s == stage)
                .map_or(grades.len(), |(_, p)| *p as usize);
            for (i, &g) in grades.iter().take(p).enumerate() {
                l.insert((*c, *stage, i), g);
            }
        }
        Some(l)
    } else if domain.ec_level != 0 {
        let mut l = HashMap::new();
        for ((c, stage), grades) in &slots {
            for (i, &g) in grades.iter().enumerate() {
                l.insert((*c, *stage, i), g);
            }
        }
        Some(l)
    } else {
        None
    };
    let profile = i32::try_from(profile).map_err(|_| "profile index out of range".to_string())?;

    // Scenario-owned context: PP limit check and displayed rating (Python rating_service()).
    let scenario = repo.search_context(
        &domain.crdb,
        domain.goal.metric,
        domain.goal.run_distance,
        Some(stages),
        Some(profile),
        true,
        true,
        loadout.as_ref(),
        domain.tune_scope(),
        domain.evo_min,
        domain.evo_max,
        DEFAULT_FRAME_COUNT,
        DEFAULT_MAX_TIME,
        domain.input_grid,
    )?;
    if domain.pp_min.is_some() || domain.pp_max.is_some() {
        let pp = scenario.optimizer.displayed_pp()?;
        if domain.pp_min.is_some_and(|lo| pp < lo) || domain.pp_max.is_some_and(|hi| pp > hi) {
            return Err(format!(
                "build PP {pp} outside the requested PP range [{}, {}]",
                py_opt_int(domain.pp_min),
                py_opt_int(domain.pp_max)
            ));
        }
    }
    // Native result cache (Python parity: full_pipeline's "pipeline" cache for this build).
    let canonical = canonical_fixed_request(&domain, &stages, prefix.as_ref());
    let payload = if opts.cache.enabled() {
        Some(key_payload(
            "fixed",
            &repo.performance_fingerprint(&domain.crdb)?,
            SHARED_CAR,
            &canonical,
            domain.input_grid,
        ))
    } else {
        None
    };
    if let Some(payload) = &payload
        && let Some(hit) = opts.cache.get(payload).map(|h| for_car(h, &domain.crdb))
    {
        if replay_matches(repo, &domain, stages, profile, loadout.as_ref(), &hit)? {
            let out = from_cache(hit, None, json!(true), t0);
            return Ok(if opts.report {
                attach_report(repo, &domain, stages, profile, loadout.as_ref(), out)
            } else {
                out
            });
        }
        opts.cache.remove(payload);
    }
    if opts.cache_only {
        return Err(CACHE_MISS.into());
    }
    // bs.full_pipeline(S) -> native_pipeline.optimize_cold(S): a fresh repository-owned context.
    let (run, tune) = repo.optimize_cold(
        &domain.crdb,
        domain.goal.metric,
        domain.goal.run_distance,
        Some(stages),
        Some(profile),
        true,
        true,
        loadout.as_ref(),
        domain.tune_scope(),
        domain.evo_min,
        domain.evo_max,
        DEFAULT_FRAME_COUNT,
        DEFAULT_MAX_TIME,
        domain.input_grid,
        threads,
        mode,
    )?;
    let certified = run.certified_under_final;
    let rating = scenario
        .displayed_rating(tune)?
        .ok_or_else(|| "delivered tune has no displayable garage rating".to_string())?;
    let mut out = Map::new();
    out.insert("car".into(), json!(domain.crdb));
    out.insert("mode".into(), json!("fixed build"));
    out.insert("stages".into(), stages_json(&stages));
    out.insert("value".into(), json!(run.value));
    out.insert("tune".into(), json!(tune.to_vec()));
    out.insert("launch".into(), json!(run.launch));
    out.insert("controls".into(), control_json(&run.control));
    out.insert("pp".into(), json!(rating.pp));
    out.insert("evo".into(), json!(rating.evo));
    out.insert("certified_under_final".into(), json!(certified));
    let status = tune_status(certified);
    out.insert(
        "proof_status".into(),
        json!(format!(
            "best found: {status}; launch + controls by exact local search"
        )),
    );
    let mut result = finish(out, &domain, t0);
    humanize_launch(
        repo,
        &domain,
        stages,
        profile,
        loadout.as_ref(),
        &mut result,
        threads,
        mode,
    )?;
    if let (Some(payload), false) = (&payload, crate::pool::finished_early()) {
        opts.cache.put(payload, &storable(&result));
    }
    Ok(if opts.report {
        attach_report(repo, &domain, stages, profile, loadout.as_ref(), result)
    } else {
        result
    })
}

/// Error text of a `cache_only` request whose answer is not cached (CLI exit code 3).
pub const CACHE_MISS: &str = "cache miss: result not cached (cache-only request)";

/// Execution options of one native optimizer request.
pub struct RequestOptions<'a> {
    pub threads: usize,
    pub mode: Mode,
    pub cache: &'a ResultCache,
    /// Answer only from the cache (exact or unconstrained-reuse hit); never compute.
    pub cache_only: bool,
    /// Progress lines and incumbent updates of a build search.
    pub observer: &'a mut (dyn BuildSearchObserver + Send),
    /// Build-search policy (defaults = `build_search.search` defaults); part of the cache key.
    pub config: BuildSearchConfig,
    /// Attach the `report` object (shift pattern, launch, dyno, in-game tune) to the result.
    pub report: bool,
    /// The 30 FPS input phase to solve (`kernel::car_grid`), None = 60 FPS (2026-10-31; set per
    /// phase by `optimize_request_with`).
    pub input_grid: Option<i32>,
}

/// Attach `report` to a result of this build (computed fresh; never cached).
fn attach_report(
    repo: &CarDataRepository,
    domain: &ResolvedBuildDomain,
    stages: [i32; CATEGORY_COUNT],
    profile: i32,
    loadout: Option<&HashMap<(u8, usize, usize), i32>>,
    out: Value,
) -> Value {
    let mut out = out;
    let report = (|| -> Result<Value, String> {
        let (tune, launch, control, value) =
            cached_solution(&out).ok_or_else(|| "result has no solution".to_string())?;
        let ctx = repo.search_context(
            &domain.crdb,
            domain.goal.metric,
            domain.goal.run_distance,
            Some(stages),
            Some(profile),
            true,
            true,
            loadout,
            domain.tuning_allowed,
            None,
            None,
            DEFAULT_FRAME_COUNT,
            DEFAULT_MAX_TIME,
            domain.input_grid,
        )?;
        crate::report::solution_report(&ctx, tune, &launch, &control, value)
    })();
    if let Some(o) = out.as_object_mut() {
        o.insert(
            "report".into(),
            report.unwrap_or_else(|e| json!({"error": e})),
        );
    }
    out
}

fn attach_search_report(
    repo: &CarDataRepository,
    domain: &ResolvedBuildDomain,
    space: &BuildSearchSpace,
    out: Value,
) -> Value {
    let Some(build) = cached_build(space, &out) else {
        return out;
    };
    let loadout = space.fusion_loadout(&build);
    let Ok(profile) = i32::try_from(domain.profile_index) else {
        return out;
    };
    attach_report(repo, domain, build.stages, profile, Some(&loadout), out)
}

/// Build-search `LIMIT_KEYS` of `build_search.py` (empty values are dropped from the cache key).
pub const LIMIT_KEYS: [&str; 7] = [
    "stage_caps",
    "pp_min",
    "pp_max",
    "evo_min",
    "evo_max",
    "fusion_required",
    "fusion_forbidden",
];

fn empty_limit(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(o) => o.is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// `build_search._canonical_request`: defaults filled in, empty limits dropped.
pub fn canonical_search_request(
    req: &Value,
    r: &BuildRestrictions,
    config: &BuildSearchConfig,
) -> Value {
    let mut m = Map::new();
    m.insert("car".into(), json!(r.crdb));
    m.insert("goal".into(), json!(r.goal));
    m.insert("ec_level".into(), json!(r.ec_level));
    m.insert("acquisition".into(), json!(r.acquisition.name()));
    let restoration = match req.get("restoration") {
        Some(Value::String(s)) if !s.is_empty() => json!(s),
        Some(v) if !v.is_null() && v != &json!(false) && v != &json!(0) => v.clone(),
        _ => json!("restored"),
    };
    m.insert("restoration".into(), restoration);
    m.insert(
        "_search".into(),
        json!({
            "finalists": config.finalists, "margin": config.margin,
            "max_rounds": config.max_rounds, "outer": config.outer,
        }),
    );
    for k in LIMIT_KEYS {
        if let Some(v) = req.get(k)
            && !empty_limit(v)
        {
            m.insert(k.into(), v.clone());
        }
    }
    insert_extra_limits(&mut m, &r.stage_mins, &r.tune_limits);
    Value::Object(m)
}

/// 2026-10-01ay limits (`stage_mins`, `tune_limits`), normalised; absent when they do not restrict,
/// so every pre-existing cache key is unchanged.
pub const EXTRA_LIMIT_KEYS: [&str; 2] = ["stage_mins", "tune_limits"];

fn insert_extra_limits(
    m: &mut Map<String, Value>,
    mins: &[Option<i32>; CATEGORY_COUNT],
    limits: &TuneLimits,
) {
    if mins.iter().any(Option::is_some) {
        let mut o = Map::new();
        for (c, v) in mins.iter().enumerate() {
            if let Some(v) = v {
                o.insert(category_name(c as u8).into(), json!(v));
            }
        }
        m.insert("stage_mins".into(), Value::Object(o));
    }
    if !limits.is_empty() {
        let mut o = Map::new();
        for (a, t) in limits.ticks.iter().enumerate() {
            if let Some((lo, hi)) = t {
                o.insert(AXIS_NAMES[a].into(), json!([lo, hi]));
            }
        }
        m.insert("tune_limits".into(), Value::Object(o));
    }
}

fn has_extra_limits(r: &BuildRestrictions) -> bool {
    r.stage_mins.iter().any(Option::is_some) || !r.tune_limits.is_empty()
}

/// Is `tune` inside the (limited) tune domain of this build?
fn tune_in_scope(
    repo: &CarDataRepository,
    domain: &ResolvedBuildDomain,
    stages: [i32; CATEGORY_COUNT],
    tune: [f64; 3],
) -> Result<bool, String> {
    if domain.tune_limits.is_empty() {
        return Ok(true);
    }
    let ctx = match repo.optimizer_context(
        &domain.crdb,
        Some(stages),
        None,
        false,
        true,
        None,
        domain.tune_scope(),
        None,
        None,
    ) {
        Ok(c) => c,
        Err(_) => return Ok(false),
    };
    Ok((0..3).all(|a| {
        ctx.axes[a]
            .iter()
            .any(|&x| x.to_bits() == tune[a].to_bits())
    }))
}

fn canonical_fixed_request(
    domain: &ResolvedBuildDomain,
    stages: &[i32; CATEGORY_COUNT],
    prefix: Option<&Vec<((String, usize), i64)>>,
) -> Value {
    let mut m = Map::new();
    m.insert("car".into(), json!(domain.crdb));
    m.insert("goal".into(), json!(domain.goal.key));
    m.insert("ec_level".into(), json!(domain.ec_level));
    m.insert("acquisition".into(), json!(domain.acquisition.name()));
    m.insert("restoration".into(), json!(domain.restoration.name()));
    m.insert("stages".into(), stages_json(stages));
    m.insert(
        "fusion_prefix".into(),
        match prefix {
            None => Value::Null,
            Some(p) => {
                let mut rows: Vec<(String, usize, i64)> =
                    p.iter().map(|((c, s), n)| (c.clone(), *s, *n)).collect();
                rows.sort();
                Value::Array(rows.into_iter().map(|(c, s, n)| json!([c, s, n])).collect())
            }
        },
    );
    for (k, v) in [
        ("pp_min", domain.pp_min),
        ("pp_max", domain.pp_max),
        ("evo_min", domain.evo_min),
        ("evo_max", domain.evo_max),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), json!(v));
        }
    }
    // stage minimums cannot change a fixed build's answer (its stages are explicit)
    insert_extra_limits(&mut m, &[None; CATEGORY_COUNT], &domain.tune_limits);
    Value::Object(m)
}

/// Value stored in the cache: the full result without per-call fields.
fn storable(result: &Value) -> Value {
    let mut v = result.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("sec");
        o.remove("cached");
    }
    v
}

/// A cached result as returned to the caller: `cached` flag and fresh `sec`; build searches also
/// report the current request (fixed-build results carry no request field, like optimize.py).
fn from_cache(mut hit: Value, request: Option<&Value>, cached: Value, t0: Instant) -> Value {
    if let Some(o) = hit.as_object_mut() {
        if let Some(request) = request {
            o.insert("request".into(), request.clone());
        }
        o.insert("cached".into(), cached);
        o.insert(
            "sec".into(),
            json!((t0.elapsed().as_secs_f64() * 10.0).round() / 10.0),
        );
    }
    hit
}

fn cached_solution(v: &Value) -> Option<([f64; 3], Vec<i64>, Control, f64)> {
    let t = v.get("tune")?.as_array()?;
    if t.len() != 3 {
        return None;
    }
    let tune = [t[0].as_f64()?, t[1].as_f64()?, t[2].as_f64()?];
    let launch = v
        .get("launch")?
        .as_array()?
        .iter()
        .map(Value::as_i64)
        .collect::<Option<Vec<_>>>()?;
    let mut control = Control::new();
    for x in v.get("controls")?.as_array()? {
        control.push(if x.is_null() {
            None
        } else {
            Some(i32::try_from(x.as_i64()?).ok()?)
        });
    }
    Some((tune, launch, control, v.get("value")?.as_f64()?))
}

/// The delivered launch replaced by its most human equivalent (`SearchContext::humanize_launch`,
/// 2026-10-16): same value bit for bit, simpler throttle path.
#[allow(clippy::too_many_arguments)]
fn humanize_launch(
    repo: &CarDataRepository,
    domain: &ResolvedBuildDomain,
    stages: [i32; CATEGORY_COUNT],
    profile: i32,
    loadout: Option<&HashMap<(u8, usize, usize), i32>>,
    out: &mut Value,
    threads: usize,
    mode: Mode,
) -> Result<(), String> {
    let Some((tune, launch, control, _)) = cached_solution(out) else {
        return Ok(());
    };
    let ctx = repo.search_context(
        &domain.crdb,
        domain.goal.metric,
        domain.goal.run_distance,
        Some(stages),
        Some(profile),
        true,
        true,
        loadout,
        domain.tuning_allowed,
        None,
        None,
        DEFAULT_FRAME_COUNT,
        DEFAULT_MAX_TIME,
        domain.input_grid,
    )?;
    let human = ctx.humanize_launch(tune, &launch, &control, threads, mode)?;
    out["launch"] = json!(human);
    Ok(())
}

/// Exact replay of a cached solution on its build (EVO limits never change a race value, so the
/// replay context carries none; the tune filter is checked separately where limits matter).
fn replay_matches(
    repo: &CarDataRepository,
    domain: &ResolvedBuildDomain,
    stages: [i32; CATEGORY_COUNT],
    profile: i32,
    loadout: Option<&HashMap<(u8, usize, usize), i32>>,
    hit: &Value,
) -> Result<bool, String> {
    let Some((tune, launch, control, value)) = cached_solution(hit) else {
        return Ok(false);
    };
    let ctx = repo.search_context(
        &domain.crdb,
        domain.goal.metric,
        domain.goal.run_distance,
        Some(stages),
        Some(profile),
        true,
        true,
        loadout,
        domain.tuning_allowed,
        None,
        None,
        DEFAULT_FRAME_COUNT,
        DEFAULT_MAX_TIME,
        domain.input_grid,
    )?;
    match ctx.replay_solution(tune, &launch, control) {
        Ok(v) => Ok(v.to_bits() == value.to_bits()),
        Err(_) => Ok(false),
    }
}

/// The cached build of a search result, normalised in `space` (None if illegal there or if the
/// normalised prefix differs from the stored one, exactly like `_unconstrained_hit`).
fn cached_build(space: &BuildSearchSpace, hit: &Value) -> Option<BuildKey> {
    let st = hit.get("stages")?.as_object()?;
    let mut stages = [-1i32; CATEGORY_COUNT];
    for (c, stage) in stages.iter_mut().enumerate() {
        *stage = st.get(category_name(c as u8))?.as_i64()? as i32;
    }
    let mut prefix = HashMap::new();
    let mut listed = Vec::new();
    for row in hit.get("fusion_prefix")?.as_array()? {
        let r = row.as_array()?;
        let c = category_code(r.first()?.as_str()?)?;
        let (s, p) = (r.get(1)?.as_u64()? as usize, r.get(2)?.as_u64()? as usize);
        prefix.insert((c, s), p);
        listed.push((c, s, p));
    }
    listed.sort_by(|a, b| (category_name(a.0), a.1).cmp(&(category_name(b.0), b.1)));
    let build = space.normalise(stages, &prefix)?;
    (build.prefix == listed).then_some(build)
}

fn verify_search_hit(
    repo: &CarDataRepository,
    domain: &ResolvedBuildDomain,
    space: &BuildSearchSpace,
    hit: &Value,
) -> Result<Option<BuildKey>, String> {
    let Some(build) = cached_build(space, hit) else {
        return Ok(None);
    };
    let loadout = space.fusion_loadout(&build);
    let profile = i32::try_from(domain.profile_index)
        .map_err(|_| "profile index out of range".to_string())?;
    Ok(replay_matches(repo, domain, build.stages, profile, Some(&loadout), hit)?.then_some(build))
}

/// `build_search._unconstrained_hit`: a constrained request whose limits the cached UNCONSTRAINED
/// result already satisfies gets that result (feasible here, best found over a superset domain).
#[allow(clippy::too_many_arguments)]
fn unconstrained_hit(
    repo: &CarDataRepository,
    opts: &RequestOptions<'_>,
    req: &Value,
    r: &BuildRestrictions,
    domain: &ResolvedBuildDomain,
    space: &BuildSearchSpace,
    canonical: &Value,
    data: &str,
    car: &str,
) -> Result<Option<Value>, String> {
    if !LIMIT_KEYS
        .iter()
        .any(|k| req.get(*k).is_some_and(|v| !v.is_null()))
        && !has_extra_limits(r)
    {
        return Ok(None);
    }
    let mut free = canonical.clone();
    if let Some(o) = free.as_object_mut() {
        for k in LIMIT_KEYS.iter().chain(EXTRA_LIMIT_KEYS.iter()) {
            o.remove(*k);
        }
    }
    let payload = key_payload("search", data, car, &free, domain.input_grid);
    let Some(hit) = opts.cache.get(&payload).map(|h| for_car(h, &domain.crdb)) else {
        return Ok(None);
    };
    let st = hit.get("stages").and_then(Value::as_object);
    for (c, cap) in &r.stage_caps {
        if let Some(cap) = cap {
            let s = st
                .and_then(|m| m.get(c))
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            if s > *cap {
                return Ok(None);
            }
        }
    }
    for (c, min) in r.stage_mins.iter().enumerate() {
        if let Some(min) = min {
            let s = st
                .and_then(|m| m.get(category_name(c as u8)))
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            if s < *min as i64 {
                return Ok(None);
            }
        }
    }
    let Some(build) = cached_build(space, &hit) else {
        return Ok(None);
    };
    if !domain.tune_limits.is_empty() {
        let Some((tune, _, _, _)) = cached_solution(&hit) else {
            return Ok(None);
        };
        if !tune_in_scope(repo, domain, build.stages, tune)? {
            return Ok(None);
        }
    }
    if domain.pp_min.is_some() || domain.pp_max.is_some() {
        let ctx = repo.optimizer_context(
            &domain.crdb,
            Some(build.stages),
            None,
            false,
            true,
            None,
            domain.tuning_allowed,
            None,
            None,
        )?;
        let pp = ctx.displayed_pp()?;
        if domain.pp_min.is_some_and(|lo| pp < lo) || domain.pp_max.is_some_and(|hi| pp > hi) {
            return Ok(None);
        }
    }
    let loadout = space.fusion_loadout(&build);
    let profile = i32::try_from(domain.profile_index)
        .map_err(|_| "profile index out of range".to_string())?;
    if domain.evo_min.is_some() || domain.evo_max.is_some() {
        let Some((tune, _, _, _)) = cached_solution(&hit) else {
            return Ok(None);
        };
        let ctx = repo.search_context(
            &domain.crdb,
            domain.goal.metric,
            domain.goal.run_distance,
            Some(build.stages),
            Some(profile),
            true,
            true,
            Some(&loadout),
            domain.tuning_allowed,
            domain.evo_min,
            domain.evo_max,
            DEFAULT_FRAME_COUNT,
            DEFAULT_MAX_TIME,
            domain.input_grid,
        )?;
        if !ctx.tune_ok(tune)? {
            return Ok(None);
        }
    }
    if !replay_matches(repo, domain, build.stages, profile, Some(&loadout), &hit)? {
        opts.cache.remove(&payload);
        return Ok(None);
    }
    Ok(Some(hit))
}

fn search_request(
    repo: &CarDataRepository,
    req: &Value,
    opts: &mut RequestOptions<'_>,
    t0: Instant,
) -> Result<Value, String> {
    let restrictions = BuildRestrictions::from_json(req)?;
    let config = opts.config.clone();
    let mut domain = repo.resolve_build_domain(&restrictions)?;
    domain.input_grid = opts.input_grid;
    let space = domain.space()?;
    let canonical = canonical_search_request(req, &restrictions, &config);
    let mut payload = None;
    let mut cold_cache = None;
    if opts.cache.enabled() {
        let data = repo.performance_fingerprint(&domain.crdb)?;
        let car = SHARED_CAR.to_string();
        cold_cache = Some(crate::build_search::ColdCache {
            cache: opts.cache.clone(),
            data: data.clone(),
            car: car.clone(),
        });
        let p = key_payload("search", &data, &car, &canonical, domain.input_grid);
        if let Some(hit) = opts.cache.get(&p).map(|h| for_car(h, &domain.crdb)) {
            if verify_search_hit(repo, &domain, &space, &hit)?.is_some() {
                let out = from_cache(hit, Some(req), json!(true), t0);
                return Ok(if opts.report {
                    attach_search_report(repo, &domain, &space, out)
                } else {
                    out
                });
            }
            opts.cache.remove(&p);
        }
        if let Some(hit) = unconstrained_hit(
            repo,
            opts,
            req,
            &restrictions,
            &domain,
            &space,
            &canonical,
            &data,
            &car,
        )? {
            let out = from_cache(
                hit,
                Some(req),
                json!("unconstrained result satisfies the limits"),
                t0,
            );
            return Ok(if opts.report {
                attach_search_report(repo, &domain, &space, out)
            } else {
                out
            });
        }
        payload = Some(p);
    }
    if opts.cache_only {
        return Err(CACHE_MISS.into());
    }
    let search_request = domain.request(DEFAULT_FRAME_COUNT, DEFAULT_MAX_TIME)?;
    let result = crate::build_search::search_builds_cached(
        repo,
        &search_request,
        &space,
        &config,
        opts.threads,
        opts.mode,
        &mut *opts.observer,
        cold_cache.as_ref(),
    )?;
    let mut out = search_output(&domain, &space, &result, req, t0);
    if let Some(build) = cached_build(&space, &out) {
        let loadout = space.fusion_loadout(&build);
        let profile = i32::try_from(domain.profile_index).map_err(|e| e.to_string())?;
        humanize_launch(
            repo,
            &domain,
            build.stages,
            profile,
            Some(&loadout),
            &mut out,
            opts.threads,
            opts.mode,
        )?;
    }
    if let Some(p) = &payload {
        opts.cache.put(p, &storable(&out));
    }
    Ok(if opts.report {
        attach_search_report(repo, &domain, &space, out)
    } else {
        out
    })
}

/// Run one optimizer request (the `optimize.py` JSON contract) entirely natively, with the native
/// result cache and progress observation.
pub fn optimize_request_with(
    repo: &CarDataRepository,
    request: &Value,
    opts: &mut RequestOptions<'_>,
) -> Result<Value, String> {
    let t0 = Instant::now();
    let mut req = request
        .as_object()
        .cloned()
        .ok_or_else(|| "request must be a JSON object".to_string())?;
    req.entry("id").or_insert_with(|| json!("request"));
    req.remove("threads");
    // Shift margin (2026-10-07): frames an upshift must keep clear of the redline; 0 = off.
    let margin = match req.get("shift_margin") {
        None | Some(Value::Null) => 0,
        Some(v) => v
            .as_i64()
            .filter(|n| (0..=crate::kernel::SHIFT_GUARD_MAX as i64).contains(n))
            .ok_or_else(|| {
                format!(
                    "shift_margin must be a whole number of frames, 0 .. {}",
                    crate::kernel::SHIFT_GUARD_MAX
                )
            })? as i32,
    };
    crate::kernel::set_shift_guard(margin);
    // Launch mode (2026-10-08): "auto" (default) or "manual" (clutch launch).
    let manual = match req.get("launch_mode") {
        None | Some(Value::Null) => false,
        Some(Value::String(m)) if m == "auto" => false,
        Some(Value::String(m)) if m == "manual" => true,
        Some(_) => return Err("launch_mode must be \"auto\" or \"manual\"".into()),
    };
    crate::kernel::set_manual_launch(manual);
    // Track condition (6.8.0, TRACK_CONDITIONS.md): "track_condition", "hypermods",
    // "track_variance"; absent = the dry race.
    let weather = crate::track_conditions::from_request(
        &Value::Object(req.clone()),
        Some(repo.meta_dir()),
        req.get("car").and_then(Value::as_str).unwrap_or(""),
    )?;
    crate::kernel::set_weather(weather.as_ref().map(|w| w.2));
    let fps = parse_fps(req.get("fps"))?;
    let competitive = parse_race_type(req.get("race_type"), manual)?;
    let req = Value::Object(req);
    let run = |opts: &mut RequestOptions<'_>| {
        if req.get("stages").is_some_and(|v| !v.is_null()) {
            fixed_build(repo, &req, opts, t0)
        } else {
            search_request(repo, &req, opts, t0)
        }
    };
    let mut out = if fps == 60 {
        opts.input_grid = None;
        let mut out = run(opts)?;
        if let Some(o) = out.as_object_mut() {
            o.insert("fps".into(), json!(60));
        }
        out
    } else {
        best_input_phase(opts, t0, race_input_phases(competitive), run)?
    };
    if let Some(o) = out.as_object_mut() {
        o.insert(
            "race_type".into(),
            json!(if competitive { "competitive" } else { "casual" }),
        );
    }
    if manual && let Some(o) = out.as_object_mut() {
        o.insert("launch_mode".into(), json!("manual"));
    }
    if let Some((r, variance, w)) = &weather
        && let Some(o) = out.as_object_mut()
    {
        o.insert(
            "track_condition".into(),
            crate::track_conditions::describe(r, *variance, w),
        );
        if let Some(Value::String(s)) = o.get_mut("proof_status") {
            s.push_str(&format!(
                    "; track condition {} (variance {}): exact races of the 6.8.0 condition physics, no dry-race bounds used",
                    r.id,
                    variance.name()
                ));
        }
    }
    if margin > 0
        && let Some(o) = out.as_object_mut()
    {
        o.insert("shift_margin".into(), json!(margin));
        if let Some(Value::String(s)) = o.get_mut("proof_status") {
            s.push_str(&format!(
                    "; shift margin {margin}: every upshift at least {margin} frame(s) before the last frame ahead of the redline"
                ));
        }
    }
    Ok(out)
}

/// Frame rate of a request (2026-10-30): 30 (default, the game's race scenes) or 60 (legacy).
pub fn parse_fps(v: Option<&Value>) -> Result<i64, String> {
    match v {
        None | Some(Value::Null) => Ok(30),
        Some(v) => v
            .as_i64()
            .filter(|f| [30, 60].contains(f))
            .ok_or_else(|| "fps must be 30 or 60".into()),
    }
}

/// Race type of a request (2026-10-31): `"casual"` or `"competitive"`; returns whether it is
/// competitive.  Default: competitive with a manual launch, casual with an automatic one.
pub fn parse_race_type(v: Option<&Value>, manual: bool) -> Result<bool, String> {
    match v {
        None | Some(Value::Null) => Ok(manual),
        Some(Value::String(t)) if t == "casual" => Ok(false),
        Some(Value::String(t)) if t == "competitive" => Ok(true),
        Some(_) => Err("race_type must be \"casual\" or \"competitive\"".into()),
    }
}

/// Input phases in the order they are run (2026-10-30): whether green is the first (1) or the
/// second (0) physics step of its rendered frame.  On a tie the first wins.
pub const INPUT_PHASES: [i32; 2] = [1, 0];

/// The input phase of a casual race (2026-10-31).  The countdown starts on the first physics step
/// after the input read that sees the throttle (`RaceStatePreCountdown.FixedUpdate`), and from
/// there every state and the light countdown run a fixed number of physics steps
/// (`RaceStateWaitForOpponentCountdown` -> `RaceStateDelayCountdown` -> `RaceStateCountdown`,
/// `RaceCentreMessaging` timings from the race scene): green always falls on the same step of its
/// rendered frame.  Only competitive races (leaderboard runs, online races, showdowns) add the
/// random pre-countdown delay (`RaceStateDelayCountdown.IsDelayable`) or a network start, which
/// make both phases possible.  Measured in game: phase 1 in every casual run (LAUNCH_INPUTS.md).
pub const CASUAL_INPUT_PHASE: i32 = 1;

/// The input phases a race type can get: competitive both, casual only `CASUAL_INPUT_PHASE`.
pub fn race_input_phases(competitive: bool) -> &'static [i32] {
    if competitive {
        &INPUT_PHASES
    } else {
        std::slice::from_ref(&CASUAL_INPUT_PHASE)
    }
}

/// Whether the two input phases of a 30 FPS request run side by side, each on a worker pool of
/// its own (default), or one after the other (`CSR2_PHASE_POOLS=sequential`, diagnostics).
/// Results never depend on it: the phases are independent searches.  (One shared pool for both
/// was measured slower than separate pools and is not offered; PERFORMANCE.md.)
fn phases_side_by_side() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CSR2_PHASE_POOLS").as_deref() != Ok("sequential"))
}

/// The request's observer, shared by the phases running side by side: the search space once,
/// log lines tagged with their phase, and an incumbent only when it beats both phases' best.
struct SharedObserver<'b> {
    inner: &'b mut (dyn BuildSearchObserver + Send),
    begun: bool,
    best: f64,
}

struct PhaseObserver<'a, 'b> {
    shared: &'a std::sync::Mutex<SharedObserver<'b>>,
    phase: i32,
}

impl BuildSearchObserver for PhaseObserver<'_, '_> {
    fn begin(&mut self, space: &BuildSearchSpace) -> Result<(), String> {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if s.begun {
            return Ok(());
        }
        s.begun = true;
        s.inner.begin(space)
    }
    fn log(&mut self, line: &str) -> Result<(), String> {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.inner.log(&format!("[input phase {}] {line}", self.phase))
    }
    fn update(
        &mut self,
        build: &crate::build_search::BuildKey,
        solution: &crate::build_search::BuildSolution,
        elapsed_sec: f64,
    ) -> Result<(), String> {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if !(solution.value < s.best) {
            return Ok(());
        }
        s.best = solution.value;
        s.inner.update(build, solution, elapsed_sec)
    }
}

/// A 30 FPS request: the full request once per input phase the race type can get
/// (`race_phases`, `race_input_phases`; `RequestOptions::input_grid`), the better result returned
/// with the other phase's value (competitive; a casual race runs phase 1 only).  The phases run side by side
/// (2026-10-31, `phases_side_by_side`): one search leaves part of the machine idle in its
/// dependent stages, the other fills it (15-25 % less wall time on 16 threads).  "Finish now" stops both; a cache-only request needs both phases
/// cached; an error of either phase is the request's error.
fn best_input_phase(
    opts: &mut RequestOptions<'_>,
    t0: Instant,
    race_phases: &[i32],
    run: impl Fn(&mut RequestOptions<'_>) -> Result<Value, String> + Sync,
) -> Result<Value, String> {
    let value = |o: &Value| {
        o.get("value")
            .and_then(Value::as_f64)
            .unwrap_or(f64::INFINITY)
    };
    let summary = |phase: i32, o: &Value| {
        let mut s = json!({"input_phase": phase, "value": value(o)});
        for k in ["display", "result_unit", "finished_early"] {
            if let Some(v) = o.get(k) {
                s[k] = v.clone();
            }
        }
        s
    };
    // CSR2_INPUT_PHASES=1 or =0 (diagnostics): solve only that phase
    let only: Option<i32> = std::env::var("CSR2_INPUT_PHASES")
        .ok()
        .and_then(|v| v.trim().parse().ok());
    let phases: Vec<i32> = race_phases
        .iter()
        .copied()
        .filter(|p| only.is_none_or(|o| o == *p))
        .collect();
    let (threads, mode, cache, cache_only, report) = (
        opts.threads,
        opts.mode,
        opts.cache,
        opts.cache_only,
        opts.report,
    );
    let config = opts.config.clone();
    let shared = std::sync::Mutex::new(SharedObserver {
        inner: &mut *opts.observer,
        begun: false,
        best: f64::INFINITY,
    });
    let solve = |phase: i32| {
        let mut observer = PhaseObserver {
            shared: &shared,
            phase,
        };
        let mut o = RequestOptions {
            threads,
            mode,
            cache,
            cache_only,
            observer: &mut observer,
            config: config.clone(),
            report,
            input_grid: Some(phase),
        };
        run(&mut o)
    };
    let results: Vec<Result<Value, String>> = match phases.as_slice() {
        [a, b] if phases_side_by_side() => std::thread::scope(|sc| {
            let ha = sc.spawn(|| crate::pool::run_tagged(1, threads, || solve(*a)));
            let rb = crate::pool::run_tagged(2, threads, || solve(*b));
            vec![
                ha.join()
                    .unwrap_or_else(|_| Err("input phase panicked".into())),
                rb,
            ]
        }),
        _ => phases.iter().map(|&p| solve(p)).collect(),
    };
    let mut best: Option<(i32, Value)> = None;
    let mut others: Vec<Value> = Vec::new();
    // in phase order: the lower value wins, a tie the earlier phase
    for (&phase, r) in phases.iter().zip(results) {
        let out = r?;
        if best.as_ref().is_some_and(|(_, b)| value(&out) >= value(b)) {
            others.push(summary(phase, &out));
        } else {
            if let Some((p, b)) = best.take() {
                others.push(summary(p, &b));
            }
            best = Some((phase, out));
        }
    }
    let (phase, mut out) = best.ok_or("no input phase was run")?;
    if let Some(o) = out.as_object_mut() {
        o.insert("fps".into(), json!(30));
        o.insert("input_phase".into(), json!(phase));
        o.insert("other_input_phases".into(), Value::Array(others));
        o.insert(
            "sec".into(),
            json!((t0.elapsed().as_secs_f64() * 10.0).round() / 10.0),
        );
    }
    Ok(out)
}

/// Uncached, silent request (differential tests and embedding without a cache).
pub fn optimize_request(
    repo: &CarDataRepository,
    request: &Value,
    threads: usize,
    mode: Mode,
) -> Result<Value, String> {
    let cache = ResultCache::disabled();
    let mut observer = SilentObserver;
    let mut opts = RequestOptions {
        threads,
        mode,
        cache: &cache,
        cache_only: false,
        observer: &mut observer,
        config: BuildSearchConfig::default(),
        report: false,
        input_grid: None,
    };
    optimize_request_with(repo, request, &mut opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_rounding_and_truncation() {
        assert_eq!(py_round2(2.675), 2.67); // binary 2.67499999...
        assert_eq!(py_round2(0.125), 0.12); // exact tie -> even
        assert_eq!(py_round2(0.375), 0.38);
        assert_eq!(py_round2(4.5), 4.5);
        assert_eq!(truncate3(10.8619999), 10.861);
        assert_eq!(truncate3(10.862), 10.862);
    }

    #[test]
    fn fusion_prefix_json_form() {
        let v = serde_json::json!({"NITROUS": [null, 2, 0]});
        let got = parse_fusion_prefix(Some(&v)).unwrap().unwrap();
        assert_eq!(
            got,
            vec![
                (("NITROUS".to_string(), 1), 2),
                (("NITROUS".to_string(), 2), 0)
            ]
        );
        assert!(parse_fusion_prefix(None).unwrap().is_none());
    }

    fn huracan_ec50_all_upgrades(tp: Option<(i32, i32)>) -> Value {
        let mut request = json!({
            "fps": 60,
            "car": "Lamborghini_HuracanLP6104_2014",
            "goal": "half_mile",
            "acquisition": "gacha",
            "ec_level": 50,
            "restoration": "restored",
            "stages": {
                "ENGINE": 5, "TURBO": 5, "INTAKE": 5, "NITROUS": 5,
                "BODY": 5, "TYRES": 5, "TRANSMISSION": 5
            }
        });
        if let Some((lo, hi)) = tp {
            request
                .as_object_mut()
                .unwrap()
                .insert("tune_limits".into(), json!({"tyre_pressure": [lo, hi]}));
        }
        request
    }

    fn bundled_repo() -> CarDataRepository {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("data");
        CarDataRepository::new(data.join("out"), data.join("metadata")).unwrap()
    }

    /// The Legends Forever cars' milestone schemes ship with their events, not in the
    /// CarMilestoneData block (2026-12-08, `event_milestones`): all 50 levels resolve; the
    /// Corvette and the Skyline reach super rarity at level 50 (reward 36), the Charger's scheme
    /// has no such reward.
    #[test]
    fn event_milestone_schemes_resolve() {
        let repo = bundled_repo();
        for (car, super_rare) in [
            ("Chevrolet_CorvetteC2StingrayLPClassic_1965", true),
            ("Nissan_SKYLINE2000GTRLPClassic_1972", true),
            ("Dodge_ChargerRTLP_1969", false),
        ] {
            let s = repo
                .car_state_progression(car, 50, crate::build_domain::Acquisition::Gacha)
                .unwrap();
            assert_eq!(s.milestone_level, 50, "{car}");
            assert_eq!(s.super_rarity_achieved, super_rare, "{car}");
        }
    }

    #[test]
    fn milestone_super_rarity_is_reported_from_its_level_on() {
        let repo = bundled_repo();
        let list = crate::webinfo::car_list(&repo).unwrap();
        for c in list["cars"].as_array().unwrap() {
            let Some(level) = c["super_rare_ec"].as_i64() else {
                continue;
            };
            let car = c["id"].as_str().unwrap();
            assert_eq!(c["super_rare"], false, "{car}");
            let at = |ec: i64| {
                repo.car_state_progression(car, ec, crate::build_domain::Acquisition::Gacha)
                    .unwrap()
                    .super_rarity_achieved
            };
            assert!(!at(level - 1), "{car} before E.C. {level}");
            assert!(at(level), "{car} at E.C. {level}");
            let info =
                crate::webinfo::car_info(&repo, &json!({"car": car, "ec_level": level})).unwrap();
            assert_eq!(info["super_rare"], true, "{car}");
            assert_eq!(info["super_rare_ec"], level, "{car}");
        }
    }

    #[test]
    fn tweakers_replays_known_cc850_inputs_without_search() {
        let result = simulate(&bundled_repo(), &json!({
            "fps": 60,
            "car":"Koenigsegg_CC850_2023", "goal":"half_mile",
            "stages":{"ENGINE":5,"TURBO":5,"INTAKE":5,"NITROUS":5,"BODY":5,"TYRES":5,"TRANSMISSION":-1},
            "tune":[3.4,1.0,0.54], "launch":[0,57,4],
            "shift_frames":[5,34,54,121,159,202,253,310], "nitrous_frame":70
        })).unwrap();
        assert_eq!(result["value"].as_f64().unwrap(), 8.778655052185059);
        assert_eq!(result["report"]["replay_ok"], true);
    }

    #[test]
    fn tweakers_gear_clutch_boundaries_and_trace() {
        let repo = bundled_repo();
        let base = simulate(
            &repo,
            &json!({"fps":60, "car":"Koenigsegg_CC850_2023","goal":"half_mile"}),
        )
        .unwrap();
        let mut q = base["setup"].clone();
        let first = base["shift_limits"]["first_shift_min"].as_i64().unwrap();
        let gap = base["shift_limits"]["shift_gap"].as_i64().unwrap();
        let n = q["gear_frames"].as_array().unwrap().len();
        q["gear_frames"] = json!((0..n).map(|i| first + i as i64 * gap).collect::<Vec<_>>());
        let r = simulate(&repo, &q).unwrap();
        assert_eq!(r["report"]["shifts"].as_array().unwrap().len(), n);
        assert!(
            r["report"]["ignored_shift_inputs"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let trace = r["trace"].as_array().unwrap();
        for (i, sample) in trace.iter().enumerate() {
            assert_eq!(sample["frame"].as_u64().unwrap(), i as u64);
            assert!(sample["rpm"].as_f64().unwrap().is_finite());
            assert!(sample["kph"].as_f64().unwrap() >= 0.0);
        }
        // Event values refer to the sample visible on the button-press frame.
        for shift in r["report"]["shifts"].as_array().unwrap() {
            let sample = &trace[shift["input_frame"].as_u64().unwrap() as usize];
            assert_eq!(
                sample["rpm"].as_f64().unwrap().round() as i64,
                shift["rpm"].as_i64().unwrap()
            );
        }
        let mut changed_build = base["setup"].clone();
        changed_build["stages"]["TRANSMISSION"] = json!(-1);
        changed_build["fusions"]
            .as_array_mut()
            .unwrap()
            .retain(|f| f[0] != "TRANSMISSION");
        changed_build["clamp_gear_frames"] = json!(true);
        let adjusted = simulate(&repo, &changed_build).unwrap();
        assert_eq!(adjusted["shift_frames_adjusted"], true);
        assert!(
            adjusted["report"]["ignored_shift_inputs"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        q["gear_frames"][1] = json!(first + gap - 1);
        assert!(simulate(&repo, &q).unwrap_err().contains("gear shift"));
        q["gear_frames"] = json!(vec![-1; n]);
        let unused = simulate(&repo, &q).unwrap();
        assert!(unused["report"]["shifts"].as_array().unwrap().is_empty());
        q["gear_frames"][1] = json!(first + gap);
        assert!(simulate(&repo, &q).unwrap_err().contains("unused gear"));
    }

    #[test]
    fn tweakers_individual_fusions_and_nonfinish() {
        let repo = bundled_repo();
        let base = simulate(
            &repo,
            &json!({"fps":60, "car":"Koenigsegg_CC850_2023","goal":"half_mile"}),
        )
        .unwrap();
        let mut q = base["setup"].clone();
        q.as_object_mut().unwrap().remove("gear_frames");
        let fused = q["fusions"].as_array().unwrap().clone();
        let next = |f: &Value| json!([f[0], f[1], f[2].as_u64().unwrap() + 1]);
        // a stage's slot 0 with a fused successor: removing it would leave a gap
        let gap = fused
            .iter()
            .position(|f| f[2] == 0 && fused.contains(&next(f)))
            .unwrap();
        let mut gapped = q.clone();
        gapped["fusions"].as_array_mut().unwrap().remove(gap);
        assert!(simulate(&repo, &gapped).unwrap_err().contains("in order"));
        // removing a stage's last fused slot keeps the prefix legal
        let last = fused
            .iter()
            .position(|f| !fused.contains(&next(f)))
            .unwrap();
        q["fusions"].as_array_mut().unwrap().remove(last);
        let changed = simulate(&repo, &q).unwrap();
        assert_eq!(changed["setup"]["fusions"], q["fusions"]);
        assert_ne!(changed["value"], base["value"]);
        q["shift_frames"] = json!([]);
        q["nitrous_frame"] = Value::Null;
        let stopped = simulate(&repo, &q).unwrap();
        assert_eq!(stopped["finished"], false);
        assert!(stopped["value"].is_null());
        assert_eq!(stopped["report"]["replay_ok"], true);
        q["shift_frames"] = json!([20, 20]);
        assert!(simulate(&repo, &q).unwrap_err().contains("distinct"));
    }

    fn regression_value(repo: &CarDataRepository, tp: Option<(i32, i32)>) -> f64 {
        optimize_request(repo, &huracan_ec50_all_upgrades(tp), 1, Mode::Scalar)
            .unwrap()
            .get("value")
            .and_then(Value::as_f64)
            .unwrap()
    }

    #[test]
    fn cc850_stock_transmission_finds_early_shift_launch_basin() {
        let repo = bundled_repo();
        let request = json!({
            "fps": 60,
            "car": "Koenigsegg_CC850_2023", "goal": "half_mile",
            "launch_mode": "auto",
            "stages": {"ENGINE":5,"TURBO":5,"INTAKE":5,"NITROUS":5,
                       "BODY":5,"TYRES":5,"TRANSMISSION":-1}
        });
        let result = optimize_request(&repo, &request, 4, Mode::Lanes).unwrap();
        let value = result["value"].as_f64().unwrap();
        assert!(
            value < 8.783,
            "missed coupled launch/early-shift basin: {value}"
        );
    }

    #[test]
    fn parallel_tune_refinement_matches_serial_result() {
        let repo = bundled_repo();
        let request = json!({
            "fps": 60,
            "car": "SSC_TuataraGold_2019", "goal": "half_mile",
            "stages": {"ENGINE":5,"TURBO":5,"INTAKE":5,"NITROUS":5,
                       "BODY":5,"TYRES":5,"TRANSMISSION":5},
            "tune_limits": {"final_drive":[2.58,2.66],"nitrous":[96,100],"tyre_pressure":[96,100]}
        });
        let mut serial = optimize_request(&repo, &request, 1, Mode::Lanes).unwrap();
        let mut parallel = optimize_request(&repo, &request, 4, Mode::Lanes).unwrap();
        serial.as_object_mut().unwrap().remove("sec");
        parallel.as_object_mut().unwrap().remove("sec");
        assert_eq!(
            parallel, serial,
            "worker scheduling changed the selected result"
        );
    }

    #[test]
    #[ignore = "expensive bundled-data optimizer regression"]
    fn huracan_fd334_tp_0_50_finds_known_basin() {
        let repo = bundled_repo();
        let mut request = huracan_ec50_all_upgrades(None);
        request.as_object_mut().unwrap().insert(
            "tune_limits".into(),
            json!({"final_drive": [3.34, 3.34], "tyre_pressure": [0, 50]}),
        );
        let value = optimize_request(&repo, &request, 1, Mode::Scalar)
            .unwrap()
            .get("value")
            .and_then(Value::as_f64)
            .unwrap();
        assert!(
            value <= 7.8666,
            "FD 3.34 / TP 0.00..0.50 lost the known basin: {value}"
        );
    }

    #[test]
    #[ignore = "expensive bundled-data optimizer regression"]
    fn huracan_open_fd_does_not_lose_fixed_fd334_solution() {
        let repo = bundled_repo();
        let mut fixed = huracan_ec50_all_upgrades(Some((0, 50)));
        fixed.as_object_mut().unwrap().insert(
            "tune_limits".into(),
            json!({"final_drive": [3.34, 3.34], "tyre_pressure": [0, 50]}),
        );
        let fixed_value = optimize_request(&repo, &fixed, 1, Mode::Scalar)
            .unwrap()
            .get("value")
            .and_then(Value::as_f64)
            .unwrap();
        let open_value = regression_value(&repo, Some((0, 50)));
        assert!(
            open_value <= fixed_value,
            "opening FD lost the fixed-3.34 solution: open={open_value} fixed={fixed_value}"
        );
    }

    #[test]
    #[ignore = "expensive bundled-data optimizer regression"]
    fn huracan_tp_search_is_monotone_across_nested_ranges() {
        let repo = bundled_repo();
        let ranges = [
            None,
            Some((20, 100)),
            Some((30, 100)),
            Some((30, 90)),
            Some((40, 80)),
        ];
        let values: Vec<_> = ranges
            .into_iter()
            .map(|r| regression_value(&repo, r))
            .collect();

        // A wider legal TP range must not lose a solution available in a narrower subset.
        for pair in values.windows(2) {
            assert!(pair[0] <= pair[1], "wider TP range regressed: {:?}", values);
        }
        // Original repro: unrestricted must recover the ~7.8665 basin exposed by TP 0.30..1.00.
        assert!(
            values[0] <= values[2],
            "unrestricted {} > TP 0.30..1.00 {}",
            values[0],
            values[2]
        );
        assert!(
            values[0] <= 7.8666,
            "unrestricted result still misses the known basin: {}",
            values[0]
        );
    }
}
