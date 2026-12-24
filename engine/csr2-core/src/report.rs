//! Result report (2026-10-01ay, Web UI): the delivered solution replayed frame by frame.
//!
//! Diagnostics only — the report never feeds back into a search.  It contains
//!
//! * `launch`: the pre-race throttle program as actions with frame numbers relative to green
//!   (frame 0 = green) and the engine RPM at each action, plus the RPM at green;
//! * `shifts` / `nitrous`: every gear change and the NOS activation of the delivered run, with the
//!   input frame, time since green, gear, engine RPM and speed (kph and mph) when the input lands;
//! * `race`: milestones of the delivered run (0-100 / 0-200 kph, 0-60 / 0-100 mph, 1/4 and 1/2 mile
//!   time and trap speed — whatever the goal distance reaches);
//! * `dyno`: the same milestones for the game's automatic dyno at the delivered tune (half mile);
//! * `tune`: the tune as shown in the game (final drive, NOS slider and effect, tyre pressure).
//!
//! The race replay is checked against the delivered value (`replay_ok`).

use serde_json::{Map, Value, json};

use crate::kernel::{self, Car, Controls, MAX_SHIFTS, Pre, State, Tune};
use crate::search_context::SearchContext;

const HALF_MILE: f64 = 804.6500244140625;
/// The game's km/h figures (2026-10-10, `TuningScreenTestRunResults::Show`,
/// `TuningScreenRollingRoadResults::Show`, `Speedo::Update`): km/h speeds are the mph speed times
/// `PhysicsConstants.MPH_TO_KMH`, and the km/h sprint times are the mph ones scaled:
/// 0-100 km/h = 0-60 mph x `ZERO_TO_HUNDRED_KMH_SCALAR`, 0-200 km/h = 0-100 mph x
/// `ZERO_TO_TWO_HUNDRED_KMH_SCALAR` (float32 literals of the build).
const MPH_TO_KMH: f32 = f32::from_bits(0x3FCDFEDA); // 1.60934
const ZERO_TO_100_KMH: f32 = f32::from_bits(0x3F848F2B); // 1.0356191
const ZERO_TO_200_KMH: f32 = f32::from_bits(0x3F9F1249); // 1.2427455

fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}
fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
/// A float as the game prints it with 3 decimals (Unity's Mono `float.ToString("0.000")`):
/// first cut to 7 significant digits, then rounded half away from zero to 3 decimals, so
/// 443.62148 shows as 443.622.
pub(crate) fn game3(x: f32) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x as f64;
    }
    let s = format!("{:.6e}", x.abs()); // d.dddddde±X: 7 significant digits
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let n: i64 = mant
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0);
    // value = n * 10^(exp - 6); in thousandths: n * 10^(exp - 3)
    let shift = exp - 3;
    let q = if shift >= 0 {
        n * 10i64.pow(shift.min(12) as u32)
    } else if shift < -12 {
        0
    } else {
        let d = 10i64.pow((-shift) as u32);
        n / d + i64::from(2 * (n % d) >= d)
    };
    let v = q as f64 / 1000.0;
    if x < 0.0 { -v } else { v }
}
fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

#[derive(Default)]
struct Recorder {
    /// the player's race (press frames are reported); false for the game's automatic dyno
    player: bool,
    events: Vec<Value>,
    qm_v: Option<f32>,
    hm_v: Option<f32>,
    frames: i32,
}

/// Frames between pressing and the physics frame that applies the press (2026-10-09, from the
/// game code): `RaceController::Update` polls the buttons once per rendered frame into a latched
/// input state, and the next physics step (`LocalCompetitor::UpdateRaceFixedUpdate`) consumes it.
/// At 60 fps a press read on frame k - 1 acts on physics frame k.  `frame` / `time` in the report
/// are the physics frame; `input_frame` / `input_time` the frame to press on.  RPM and speed in
/// the events are the values at the end of `input_frame` (what the screen shows when pressing).
pub const INPUT_LEAD: i32 = 1;
/// The clutch (manual launch) takes one read more (2026-10-09): `PollInputs` turns one press of
/// the launch button into "pressed" on that read and "let in" on the next, and the launch
/// (`launch_frame`) is the physics frame that sees the let-in.  So the press is read two frames
/// before `launch_frame`; first gear follows on `launch_frame + 1`.  During the countdown the
/// game passes the clutch to the car too (`UpdateGridFixedUpdate` -> `UpdateCarRevving`): a
/// let-in on the last countdown frame (press on -3) gives first gear on green without boost.
pub const CLUTCH_INPUT_LEAD: i32 = 2;

/// `CLUTCH_INPUT_LEAD` at the frame rate of the request (2026-10-30): on the 30 FPS input grid
/// (`grid`, `kernel::car_grid`) the read after the press comes two physics frames later, so the
/// press is read three frames before `launch_frame`.  Other inputs keep `INPUT_LEAD`: the read
/// before the rendered frame acts on its first physics step.
pub fn clutch_input_lead(grid: Option<i32>) -> i32 {
    CLUTCH_INPUT_LEAD + i32::from(grid.is_some())
}

impl Recorder {
    fn after(&mut self, car: &Car, prev: &State, st: &State, fi: i32) {
        let dt = car.dt_d;
        let speed = |v: f32| {
            let mph = v * car.mph;
            (
                ((mph * MPH_TO_KMH) as f64).round() as i64,
                (mph as f64).round() as i64,
            )
        };
        let press = |e: &mut Value| {
            if let Some(o) = e.as_object_mut() {
                o.insert("input_frame".into(), json!(fi - INPUT_LEAD));
                o.insert(
                    "input_time".into(),
                    json!(r3((fi - INPUT_LEAD) as f64 * dt)),
                );
            }
        };
        if st.gear > prev.gear && prev.gear >= 1 {
            let (kph, mph) = speed(prev.v);
            let mut e = json!({
                "action": "shift", "frame": fi, "time": r3(fi as f64 * dt),
                "from_gear": prev.gear, "to_gear": st.gear,
                "rpm": (prev.rpm as f64).round() as i64, "kph": kph, "mph": mph,
            });
            if self.player {
                press(&mut e);
            }
            self.events.push(e);
        }
        if !prev.nitrous_armed && st.nitrous_armed {
            let (kph, mph) = speed(prev.v);
            let mut e = json!({
                "action": "nitrous", "frame": fi, "time": r3(fi as f64 * dt), "gear": prev.gear,
                "rpm": (prev.rpm as f64).round() as i64, "kph": kph, "mph": mph,
            });
            if self.player {
                press(&mut e);
            }
            self.events.push(e);
        }
        if !prev.qm_rec && st.qm_rec {
            self.qm_v = Some(st.v);
        }
        if !prev.hm_rec && st.hm_rec {
            self.hm_v = Some(st.v);
        }
        self.frames = fi + 1;
    }

    fn milestones(&self, car: &Car, st: &State) -> Value {
        // as the game's tuning screens print them (`String.Format`, see `game3`)
        let t = |x: Option<f32>| x.map_or(Value::Null, |v| json!(game3(v)));
        let kph =
            |v: Option<f32>| v.map_or(Value::Null, |v| json!(game3(v * car.mph * MPH_TO_KMH)));
        let mph = |v: Option<f32>| v.map_or(Value::Null, |v| json!(game3(v * car.mph)));
        let t060 = (st.sm_idx >= 1).then_some(st.t060);
        let t0100 = (st.sm_idx >= 2).then_some(st.t0100);
        // milestones the run did not reach (past its finish) are left out
        let mut m = json!({
            "t_0_100_kph": t(t060.map(|x| x * ZERO_TO_100_KMH)),
            "t_0_200_kph": t(t0100.map(|x| x * ZERO_TO_200_KMH)),
            "t_0_60_mph": t(t060),
            "t_0_100_mph": t(t0100),
            "quarter_time": t(st.qm_rec.then_some(st.qm_time)),
            "quarter_kph": kph(self.qm_v),
            "quarter_mph": mph(self.qm_v),
            "half_time": t(st.hm_rec.then_some(st.hm_time)),
            "half_kph": kph(self.hm_v),
            "half_mph": mph(self.hm_v),
            "frames": self.frames,
        });
        if let Some(o) = m.as_object_mut() {
            o.retain(|_, v| !v.is_null());
        }
        m
    }
}

/// Replay the delivered race (fixed controls) and record events + milestones.
fn trace_race(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    ctl: &Controls,
    dist: f64,
    maxt: f64,
) -> (State, Recorder) {
    let mut st = State::init(car, tn, pre);
    let mut rec = Recorder {
        player: true,
        ..Recorder::default()
    };
    let mut sidx = 0usize;
    while st.running(car, dist, maxt) {
        let prev = st;
        let fi = st.frame_index;
        kernel::step(&mut st, car, tn, ctl, &mut sidx);
        rec.after(car, &prev, &st, fi);
    }
    st.finished = true;
    (st, rec)
}

/// `sweep::dyno` (the game's automatic dyno driver) with event + milestone recording.
fn trace_dyno(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    table: &[f32],
    nos_mph: f32,
    dist: f64,
    maxt: f64,
) -> (State, Recorder) {
    let mut car = car.clone();
    car.nos_gate = f32::NEG_INFINITY;
    car.shift_guard = 0; // the game's own driver, not a record attempt
    car.goal_sm = 0; // the full dyno run whatever the goal
    let nt = table.len().min(kernel::MAX_GEARS);
    let mut st = State::init(&car, tn, pre);
    let mut rec = Recorder::default();
    let mut nos_done = false;
    let mut ctl = Controls {
        nshifts: 0,
        shifts: [0; MAX_SHIFTS],
        nos_frame: -1,
        frame_count: 1 << 30,
    };
    while st.running(&car, dist, maxt) {
        let fi = st.frame_index;
        let spd = st.v * car.mph;
        let up = st.gear >= 1
            && st.gear < car.ngears
            && st.clutch >= 1.0f32
            && ((st.gear - 1) as usize) < nt
            && spd > table[(st.gear - 1) as usize];
        ctl.nshifts = usize::from(up);
        ctl.shifts[0] = fi;
        ctl.nos_frame = if !nos_done && spd > nos_mph { fi } else { -1 };
        let prev = st;
        let mut sidx = 0usize;
        kernel::step(&mut st, &car, tn, &ctl, &mut sidx);
        if !prev.nitrous_armed && st.nitrous_armed {
            nos_done = true;
        }
        rec.after(&car, &prev, &st, fi);
    }
    st.finished = true;
    (st, rec)
}

/// Pre-race launch program as actions relative to green, with engine RPM at each action.
fn launch_actions(ctx: &SearchContext, launch: &[i64]) -> Result<(Value, Pre), String> {
    let rs = &ctx.optimizer.race_setup;
    let (start, period) = rs.launch_family();
    let (lk, _) = launch.first().map_or((0, 0), |&c| kernel::split_launch(c));
    let mut launch = launch.to_vec();
    if let Some(c) = launch.first_mut() {
        *c = kernel::split_launch(*c).1;
    }
    let segs: Vec<(f32, i64)> = match launch.as_slice() {
        [phase, release, reapply] => vec![(1.0, start + phase), (0.0, *release), (1.0, *reapply)],
        [phase, release, reapply, release2, reapply2] => vec![
            (1.0, start + phase),
            (0.0, *release),
            (1.0, *reapply),
            (0.0, *release2),
            (1.0, *reapply2),
        ],
        _ => return Err("launch must have three or five segments".into()),
    };
    let total: i64 = segs.iter().map(|s| s.1.max(0)).sum();
    let mut st = rs.reset_state();
    let mut actions = Vec::new();
    let mut frame = -total;
    let mut last_throttle: Option<f32> = None;
    let mut reaches_redline = false;
    for (throttle, count) in segs {
        let count = count.max(0);
        if count == 0 {
            continue;
        }
        if last_throttle != Some(throttle) {
            actions.push(json!({
                "action": if throttle > 0.0 { "throttle_on" } else { "throttle_off" },
                "frame": frame,
                "input_frame": frame - INPUT_LEAD as i64,
                "rpm": (st.current_rpm as f64).round() as i64,
            }));
            last_throttle = Some(throttle);
        }
        for _ in 0..count {
            st.step(&rs.pre_car, throttle, false, false, false);
            reaches_redline |= st.current_rpm >= rs.pre_car.redline;
        }
        frame += count;
    }
    // After green (2026-10-17, from the game code): when first gear goes in the game sets the
    // throttle to full itself (`Engine::OrderedFixedUpdate` on launch: `Throttle = 1`, engine
    // force and wheelspin computed again) and holds it in gear (`UpdateRaceFixedUpdate`), so with
    // first gear on green the button no longer matters from green on and a program may end
    // released.  A manual launch on frame 1 revs in neutral on frames 0 and 1, which read the
    // button and which the race model takes as held: a program that ends released is pressed
    // again on green.
    let green_throttle_matters = crate::prerace::green_throttle_matters(lk);
    let press_on_green = crate::prerace::post_green_actions(lk, last_throttle != Some(0.0)) > 0;
    if press_on_green {
        actions.push(json!({
            "action": "throttle_on",
            "frame": 0,
            "input_frame": -(INPUT_LEAD as i64),
            "rpm": (st.current_rpm as f64).round() as i64,
            "after_green": true,
        }));
    }
    // (an early let-in engages the clutch before green: `prerace::launch_pre`)
    let ((rpm, rev_timer, launched, engaged, held), lf) =
        crate::prerace::launch_pre(st.pre_tuple(), lk, rs.pre_car.dt);
    let pre = Pre {
        rpm,
        rev_timer,
        launched,
        engaged,
        held,
        launch_frame: lf as i32,
    };
    let green_rpm = (st.current_rpm as f64).round() as i64;
    // 2026-10-16: a first press shorter than the limiter cycle start comes straight from idle
    let from_idle = launch[0] < 0;
    // the first press may move by whole cycles; on the 30 FPS input grid by whole cycles that
    // keep it on the grid (an even number of frames)
    let shift_period = if kernel::car_grid(&rs.car).is_some() && period % 2 == 1 {
        2 * period
    } else {
        period
    };
    Ok((
        json!({
            "program": launch,
            "actions": actions,
            "throttle_at_green": press_on_green || last_throttle.is_some_and(|t| t > 0.0),
            "press_on_green": press_on_green,
            "green_throttle_matters": green_throttle_matters,
            "green_rpm": green_rpm,
            "pre_race_frames": total,
            // the first press may move by whole cycles; on the 30 FPS input grid by whole cycles
            // that keep it on the grid (an even number of frames)
            "limiter_period": shift_period,
            "from_idle": from_idle,
            "reaches_redline": reaches_redline,
            "note": if from_idle {
                "frame 0 = green; the engine idles before the first throttle_on, which comes exactly on its frame".to_string()
            } else {
                format!(
                    "frame 0 = green; the first throttle_on may also start earlier by any multiple of {shift_period} frame(s) (rev limiter cycle)"
                )
            },
        }),
        pre,
    ))
}

/// In-game tune display.  Nitrous slider r: duration change (0.5 - r) * 100 %, power change the
/// opposite; tyre pressure and nitrous as slider position 0..100.
fn tune_display(ctx: &SearchContext, tune: [f64; 3], tn: &Tune) -> Value {
    let axes = &ctx.optimizer.axes;
    let (base_hp, base_time) = ctx.optimizer.base_nitrous();
    let time_pct = (0.5 - tune[1]) * 100.0;
    json!({
        "final_drive": r2(tune[0]),
        "final_drive_tunable": axes[0].len() > 1,
        "nitrous_slider": (tune[1] * 100.0).round() as i64,
        "nitrous_tunable": axes[1].len() > 1,
        "nitrous_power_pct": r1(-time_pct),
        "nitrous_duration_pct": r1(time_pct),
        "nitrous_hp": r1(tn.nos_hp as f64),
        "nitrous_seconds": r2(tn.nos_start as f64),
        "nitrous_base_hp": r1(base_hp),
        "nitrous_base_seconds": r2(base_time),
        "tyre_pressure_slider": (tune[2] * 100.0).round() as i64,
        // in-game display: acceleration / grip split of the slider; the raw value is the save-game value
        "tyre_acceleration": (tune[2] * 100.0).round() as i64,
        "tyre_grip": 100 - (tune[2] * 100.0).round() as i64,
        "tyre_pressure_value": r2(tune[2]),
        "nitrous_value": r2(tune[1]),
        "tyre_pressure_tunable": axes[2].len() > 1,
    })
}

/// Full report of one delivered solution on its build context.
/// Match the kernel's float32 clutch accumulation, including its engagement epsilon.
fn clutch_frames(car: &Car, delay: f32) -> i32 {
    let mut clutch = 0.0f32;
    for frames in 1..=1800 {
        clutch = (clutch + car.dt / delay).min(1.0).max(0.0);
        if clutch + car.eps_clutch >= 1.0 {
            return frames;
        }
    }
    1801
}

pub fn shift_limits(ctx: &SearchContext, launch: &[i64]) -> Value {
    let car = &ctx.optimizer.race_setup.car;
    // (an early let-in launches on green: `prerace::EARLY_LET_IN`)
    let launch_frame = kernel::split_launch(launch[0]).0.max(0);
    let first_gear = launch_frame as i32 + i32::from(launch_frame > 0);
    // On the 30 FPS input grid (`kernel::car_grid`) inputs land on every other frame: the
    // first shift the clutch allows rounds up to the grid, the gap up to whole rendered frames.
    let g = kernel::car_grid(car);
    let step = kernel::grid_step(g);
    let first = kernel::grid_ceil(g, first_gear + clutch_frames(car, car.cd_first));
    let gap = (clutch_frames(car, car.cd_other) + step - 1) / step * step;
    json!({"gears":car.ngears,
        "first_shift_min":first - INPUT_LEAD,
        "shift_gap":gap, "max_frame":kernel::grid_floor(g, 1798 + INPUT_LEAD) - INPUT_LEAD,
        "input_step":step})
}

/// End-of-frame samples: the values visible when pressing a button on that frame.
/// Kept separate from optimizer reports so normal results do not carry large traces.
pub fn simulation_trace(
    ctx: &SearchContext,
    tune: [f64; 3],
    launch: &[i64],
    control: &crate::control_search::Control,
) -> Result<Value, String> {
    let rs = &ctx.optimizer.race_setup;
    let tn = Tune::from_values(
        rs.car.ngears,
        &rs.tune_setup.constants(tune[0], tune[1], tune[2])?,
    )?;
    let (_, pre) = launch_actions(ctx, launch)?;
    let shifts: Vec<i32> = control[..control.len() - 1]
        .iter()
        .flatten()
        .copied()
        .collect();
    let ctl = Controls::new(&shifts, *control.last().unwrap(), ctx.policy.frame_count)?;
    let mut car = rs.car.clone();
    car.goal_sm = kernel::goal_sm(ctx.policy.metric);
    let mut st = State::init(&car, &tn, &pre);
    let mut idx = 0;
    let mut samples = Vec::new();
    while st.running(&car, ctx.policy.distance, ctx.policy.max_time) {
        let frame = st.frame_index;
        kernel::step(&mut st, &car, &tn, &ctl, &mut idx);
        samples.push(json!({"frame":frame,"rpm":st.rpm,"kph":st.v*car.mph*MPH_TO_KMH,"mph":st.v*car.mph,"gear":st.gear}));
    }
    Ok(json!(samples))
}

pub fn solution_report(
    ctx: &SearchContext,
    tune: [f64; 3],
    launch: &[i64],
    control: &crate::control_search::Control,
    value: f64,
) -> Result<Value, String> {
    let opt = &ctx.optimizer;
    let rs = &opt.race_setup;
    let pol = &ctx.policy;
    let tn = Tune::from_values(
        rs.car.ngears,
        &rs.tune_setup.constants(tune[0], tune[1], tune[2])?,
    )?;
    let (launch_v, pre) = launch_actions(ctx, launch)?;
    if control.is_empty() || control[..control.len() - 1].iter().any(Option::is_none) {
        return Err("controls require shifts and optional NOS slot".into());
    }
    let shifts: Vec<i32> = control[..control.len() - 1]
        .iter()
        .map(|x| x.unwrap())
        .collect();
    let ctl = Controls::new(&shifts, control[control.len() - 1], pol.frame_count)?;
    // a sprint goal's race ends with the goal speed (`Car::goal_sm`): the plan is the inputs
    // up to there, later ones cannot change the goal's time
    let mut gcar = rs.car.clone();
    gcar.goal_sm = kernel::goal_sm(pol.metric);
    let (st, rec) = trace_race(&gcar, &tn, &pre, &ctl, pol.distance, pol.max_time);
    let sprint_end = (gcar.goal_sm > 0).then_some(st.frame_index);
    // The first half second after green: with no wheelspin on the launch frame the clutch pulls
    // the engine down to the wheel speed at once ("needle drop"); with wheelspin the rpm holds.
    let launch_trace = {
        let mut s2 = State::init(&rs.car, &tn, &pre);
        let mut sidx = 0usize;
        let mut rows = Vec::new();
        let mut spin0 = 0.0f32;
        let mut rpm_min = f32::INFINITY;
        while s2.running(&rs.car, pol.distance, pol.max_time) && s2.frame_index < 30 {
            let fi = s2.frame_index;
            kernel::step(&mut s2, &rs.car, &tn, &ctl, &mut sidx);
            if fi == 0 {
                spin0 = s2.wheelspin;
            }
            rpm_min = rpm_min.min(s2.rpm);
            if fi % 2 == 1 {
                rows.push(json!({
                    "frame": fi + 1, "rpm": (s2.rpm as f64).round() as i64, "gear": s2.gear,
                    "mph": r1((s2.v * rs.car.mph) as f64),
                }));
            }
        }
        json!({
            "needle_drop": !(spin0 > 0.0),
            "wheelspin_at_launch": r3(spin0 as f64),
            "rpm_min_first_half_second": (rpm_min as f64).round() as i64,
            "frames": rows,
        })
    };
    let replay = st.metric_value(pol.metric).unwrap_or(f64::INFINITY);
    let replay_ok = replay.to_bits() == value.to_bits();

    let mut shift_rows = Vec::new();
    let mut nos_row = Value::Null;
    // (the list a row is in says what it is: no "action" key in `shifts` / `nitrous`)
    for e in rec.events.iter() {
        let mut row = e.clone();
        let nos = e["action"] == "nitrous";
        if let Some(o) = row.as_object_mut() {
            o.remove("action");
        }
        if nos {
            nos_row = row;
        } else {
            shift_rows.push(row);
        }
    }
    // (sprint goal: inputs from the goal frame on are not part of the plan)
    let in_plan = |f: i32| sprint_end.is_none_or(|end| f < end);
    let nos_input = control[control.len() - 1].filter(|&f| in_plan(f));
    // inputs that change nothing (clutch still engaging, top gear, or past the finish)
    let effective: Vec<i64> = shift_rows
        .iter()
        .filter_map(|e| e["frame"].as_i64())
        .collect();
    let ignored: Vec<i32> = ctl
        .shifts()
        .iter()
        .copied()
        .filter(|f| in_plan(*f) && !effective.contains(&(*f as i64)))
        .collect();
    let mut race = rec.milestones(&rs.car, &st);
    if let Some(o) = race.as_object_mut()
        && sprint_end.is_none()
    {
        o.insert("distance_m".into(), json!(r2(pol.distance)));
    }

    let (dcar, dtn, dpre, table) = opt.dyno_inputs(tune[0], tune[1], tune[2])?;
    let (dst, drec) = trace_dyno(&dcar, &dtn, &dpre, &table, 60.0, HALF_MILE, 60.0);
    let mut dyno = drec.milestones(&dcar, &dst);
    if let Some(o) = dyno.as_object_mut() {
        o.insert("events".into(), Value::Array(drec.events.clone()));
        o.insert("launch_rpm".into(), json!((dpre.rpm as f64).round() as i64));
    }

    let mut out = Map::new();
    let mut launch_v = launch_v;
    if let Some(o) = launch_v.as_object_mut() {
        // automatic launch: first gear on the green frame; manual launch: the clutch is let in
        // (launch button) on `launch_frame`, which fires the 0.1 s launch nitrous boost, and
        // first gear follows on the next frame
        let lf = pre.launch_frame;
        o.insert(
            "mode".into(),
            json!(if kernel::manual_launch() {
                "manual"
            } else {
                "auto"
            }),
        );
        o.insert("launch_frame".into(), json!(lf));
        o.insert("launch_boost".into(), json!(lf > 0));
        o.insert(
            "first_gear_frame".into(),
            json!(if lf > 0 { lf + 1 } else { 0 }),
        );
        // the frame the clutch is let in: after green (`launch_frame`), or for first gear on
        // green the last countdown frame (-1), or with an early let-in (30 FPS phase 0,
        // `prerace::EARLY_LET_IN`) frame -2, the clutch then held in for frame -1, which lowers
        // the launch RPM
        let lk = launch.first().map_or(0, |&c| kernel::split_launch(c).0);
        let let_in = if lf > 0 {
            Some(lf)
        } else if lk == crate::prerace::EARLY_LET_IN {
            Some(-2)
        } else if kernel::manual_launch() {
            Some(-1)
        } else {
            None
        };
        if let Some(f) = let_in {
            o.insert("clutch_let_in_frame".into(), json!(f));
            o.insert(
                "launch_input_frame".into(),
                json!(f - clutch_input_lead(kernel::car_grid(&rs.car))),
            );
        }
    }
    out.insert("launch".into(), launch_v);
    out.insert("shifts".into(), Value::Array(shift_rows));
    out.insert("nitrous".into(), nos_row);
    out.insert("ignored_shift_inputs".into(), json!(ignored));
    out.insert("launch_trace".into(), launch_trace);
    out.insert(
        "nitrous_input_frame".into(),
        // the press frame of the scheduled nitrous input (shown when it had no effect)
        nos_input.map_or(Value::Null, |f| json!(f - INPUT_LEAD)),
    );
    out.insert("nitrous_gate_s".into(), json!(r3(rs.car.nos_gate as f64)));
    out.insert("race".into(), race);
    out.insert("dyno".into(), dyno);
    out.insert("tune".into(), tune_display(ctx, tune, &tn));
    out.insert("frame_seconds".into(), json!(rs.car.dt_d));
    out.insert("input_lead_frames".into(), json!(INPUT_LEAD));
    match kernel::car_grid(&rs.car) {
        None => out.insert("fps".into(), json!(60)),
        Some(p) => {
            out.insert("input_phase".into(), json!(p));
            out.insert("fps".into(), json!(30))
        }
    };
    out.insert("replay_ok".into(), json!(replay_ok));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod display_tests {
    use super::game3;

    /// The game prints times and speeds with `{0:0.000}`: rounded, not truncated.
    #[test]
    fn game3_rounds_like_the_game() {
        assert_eq!(game3(7.86566), 7.866);
        assert_eq!(game3(6.501462), 6.501);
        assert_eq!(game3(6.4996), 6.5);
        assert_eq!(game3(443.621_5), 443.622);
        assert_eq!(game3(-295.28134), -295.281);
    }
}
