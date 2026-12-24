//! Exact scalar race kernel: a line-by-line port of `csr2_sparse_core.h` (the native port of
//! `Sim.run`'s sparse live-player path).
//!
//! Every binary32 operation is performed in the same order as the C kernel and the Python
//! reference.  Rust guarantees IEEE-754 binary32 arithmetic on every target: no implicit
//! fused multiply-add, no excess precision, no fast-math.  `PYMAX`/`PYMIN` reproduce Python's
//! `max()`/`min()` tie and NaN semantics where the reference uses the builtins.
//!
//! Scope (as asserted by the Python wrapper): sparse optimizer inputs, live player, clutch
//! disabled, clean constants, single precision.  The line certifier's "nospin" shortcut is not
//! part of this engine (it stays in the C tune proof).

pub const MAX_GEARS: usize = 12;
pub const MAX_SHIFTS: usize = 32;

#[inline(always)]
pub fn pymax(a: f32, b: f32) -> f32 {
    if b > a { b } else { a }
}

#[inline(always)]
pub fn pymin(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// Uniformly sampled curve on [0, 1].  Fields are crate-private: a curve is only built through
/// [`Curve::new`], which enforces 2 <= n <= 2^24 + 1 (so n - 1 is exact in binary32, which the
/// lane kernel's index computation relies on, and every index stays in bounds).
#[derive(Clone, Debug)]
pub struct Curve {
    pub(crate) n: i32,
    /// 1.0f / (float)(n - 1)
    pub(crate) step: f32,
    pub(crate) v: Vec<f32>,
    /// (v[i], v[min(i + 1, n - 1)]) interleaved: the left and right sample of each segment, so
    /// one 64-bit gather loads both (lane kernel; 2026-09-30ar, formerly a separate `next` table).
    pub(crate) pairs: Vec<f32>,
}

/// Largest supported curve: n - 1 must be exactly representable in binary32.
pub const MAX_CURVE_SAMPLES: usize = (1 << 24) + 1;

impl Curve {
    pub fn new(values: Vec<f32>) -> Result<Curve, String> {
        if values.len() < 2 || values.len() > MAX_CURVE_SAMPLES {
            return Err(format!(
                "curves need 2..={} samples (got {})",
                MAX_CURVE_SAMPLES,
                values.len()
            ));
        }
        let n = values.len() as i32;
        let last = values.len() - 1;
        let pairs = (0..values.len())
            .flat_map(|i| [values[i], values[(i + 1).min(last)]])
            .collect();
        Ok(Curve {
            n,
            step: 1.0f32 / ((n - 1) as f32),
            v: values,
            pairs,
        })
    }

    pub fn len(&self) -> usize {
        self.v.len()
    }

    /// The samples (read-only).
    pub fn samples(&self) -> &[f32] {
        &self.v
    }

    /// 1.0f / (float)(n - 1)
    pub fn step(&self) -> f32 {
        self.step
    }

    pub fn is_empty(&self) -> bool {
        self.v.is_empty()
    }
}

/// floor(x) as the C kernel's sample index before clamping: NaN -> 0, |floor(x)| beyond
/// +-2147483520 -> INT32_MIN/2 or INT32_MAX/2, else (int)floorf(x).
#[inline(always)]
pub fn floor_index(x: f32) -> i32 {
    if x.is_nan() {
        0
    } else if x < -2147483520.0f32 {
        i32::MIN / 2
    } else if x > 2147483520.0f32 {
        i32::MAX / 2
    } else {
        // Exact floor for |x| < 2^31: truncate, then step down for negative non-integers.
        let t = x as i32;
        if (t as f32) > x { t - 1 } else { t }
    }
}

#[inline(always)]
pub fn curve_u(c: &Curve, u: f32) -> f32 {
    let x = u / c.step;
    let mut i = floor_index(x);
    if i < 0 {
        i = 0;
    }
    if i > c.n - 1 {
        i = c.n - 1;
    }
    let mut j = i + 1;
    if j > c.n - 1 {
        j = c.n - 1;
    }
    let base = c.step * (i as f32);
    let f = (u - base) / c.step;
    let left = (1.0f32 - f) * c.v[i as usize];
    let right = f * c.v[j as usize];
    left + right
}

/// evaluate_rpm: (rpm - idle) / span clamped to [0, 1] (+0 for signed zero).
#[inline(always)]
pub fn curve_rpm(c: &Curve, rpm: f32, idle: f32, span: f32) -> f32 {
    let mut u = rpm - idle;
    u /= span;
    if u <= 0.0f32 {
        u = 0.0f32;
    } else if u > 1.0f32 {
        u = 1.0f32;
    }
    curve_u(c, u)
}

#[inline(always)]
pub fn curve_affine(c: &Curve, x: f32, lo: f32, span: f32) -> f32 {
    let mut u = x - lo;
    u /= span;
    curve_u(c, u)
}

/// Immutable car/build constants.
#[derive(Clone, Debug)]
pub struct Car {
    pub ngears: i32,
    pub r: f32,
    pub pi_f32: f32,
    pub redline: f32,
    pub idle: f32,
    pub engine_span: f32,
    pub force_span: f32,
    pub rev_rate: f32,
    pub rev_limiter_time: f32,
    pub cd_first: f32,
    pub cd_other: f32,
    pub peak_hp: f32,
    pub tplm: f32,
    pub dampening: f32,
    pub misfire: f32,
    pub limp: f32,
    pub ft: f32,
    pub hp2tq: f32,
    pub mph: f32,
    pub dt: f32,
    pub inv150: f32,
    pub efric_max: f32,
    pub spin_max: f32,
    pub eps_clutch: f32,
    pub nos_gate: f32,
    pub quarter: f32,
    pub half: f32,
    pub mile: f32,
    /// Python DT (double) for the loop clock.
    pub dt_d: f64,
    pub torque: Curve,
    pub spin: Option<Curve>,
    pub spin_min: f32,
    pub spin_span: f32,
    pub grip: Option<Curve>,
    pub grip_lo: f32,
    pub grip_span: f32,
    /// multiplayerIdleRPMOffset
    pub mult_after_launch_hold_offset: f32,
    /// Shift margin (2026-10-07), 0 = off: with a shift still to come, the driver changes up
    /// at the latest `shift_guard` + 1 frames before the frame on which the engine would sit on
    /// the redline with the wheels gripping (see `guard_plan`).
    pub shift_guard: i32,
    /// Input frames (2026-10-30, `OptimizerContext::set_input_grid`): -1 = every frame (60 FPS); 0 / 1 = only
    /// frames of that parity (30 FPS rendering: one input poll per two physics frames).  The
    /// physics never reads it; the shift margin places its shift on an input frame.
    pub input_phase: i8,
    /// Sprint goal (2026-10-10): the race ends on the frame the car passes the speed milestone
    /// of the goal (1: 60 mph, 2: 100 mph; see `goal_sm`); 0: it runs to the distance.  Nothing
    /// after that frame can change the goal's time, so the frames are not simulated.
    pub goal_sm: u8,
    /// Track condition (6.8.0 "weather", see `TRACK_CONDITIONS.md`); None = a dry race, the
    /// race of every version before 6.8.0 bit for bit.
    pub weather: Option<Weather>,
}

/// Track condition of a race in the form the kernel needs (2026-10-14).  6.8.0 adds
/// `CarPhysics::CalculateTrackDebuffForceModifier`: `IntegrateEuler` scales the net force F of
/// every frame to `F - m * F`, with `m = 0` before `Engine.HasLaunched` and afterwards a value
/// that only changes between the initial phase (`SpeedMilestoneTimer.mTimer < dur`) and the
/// persistent phase for every condition this model accepts (see
/// `track_conditions::TrackDebuff::weather`).  `Wheels::UpdateWheelSpin` reads the launch rpm
/// of the fake wheelspin graph divided by `launch_div` (`optimalLaunchRPMMultiplier`, 1.0 when
/// the condition does not set one).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weather {
    /// `initialDebuffDuration` (s of race clock)
    pub dur: f32,
    /// force modifier in the initial phase / afterwards (each already clamped to [0, 1])
    pub m_init: f32,
    pub m_pers: f32,
    /// divisor of `Engine.LaunchRPM` in the fake wheelspin graph
    pub launch_div: f32,
}

static WEATHER: std::sync::RwLock<Option<Weather>> = std::sync::RwLock::new(None);
static WEATHER_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Track condition of the request this process is working on (cars built afterwards carry it).
pub fn set_weather(w: Option<Weather>) {
    *WEATHER.write().unwrap_or_else(|e| e.into_inner()) = w;
    WEATHER_ON.store(w.is_some(), std::sync::atomic::Ordering::Relaxed);
}
pub fn weather() -> Option<Weather> {
    *WEATHER.read().unwrap_or_else(|e| e.into_inner())
}
/// A track condition is set: the bounds and proofs built for the dry race do not apply.
#[inline]
pub fn weather_active() -> bool {
    WEATHER_ON.load(std::sync::atomic::Ordering::Relaxed)
}

/// `Car::goal_sm` of a goal metric: the speed milestone that ends a sprint goal's race.
pub fn goal_sm(metric: i32) -> u8 {
    match metric {
        M_060 => 1,
        M_0100 => 2,
        _ => 0,
    }
}

/// `CarPhysics::HandleInputs` launch-boost window (s) and duration (single player, s).
pub const LAUNCH_BOOST_WINDOW: f32 = 0.2;
pub const LAUNCH_BOOST_TIME: f32 = 0.1;
static MANUAL_LAUNCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Launch mode of the request this process is working on (cars built afterwards carry it).
pub fn set_manual_launch(on: bool) {
    MANUAL_LAUNCH.store(on, std::sync::atomic::Ordering::Relaxed);
}
pub fn manual_launch() -> bool {
    MANUAL_LAUNCH.load(std::sync::atomic::Ordering::Relaxed)
}

/// Input grid (2026-10-30).  CSR2 renders races at 30 FPS (FeatureKillswitches
/// `DefaultTargetFrameRate` 30) while physics runs at 60 Hz.  `RaceController::Update` reads the
/// buttons once per rendered frame (`InputManager::Reset` only after a physics step ran, then
/// `PollInputs`), and the two physics steps that follow both see that read: the race step reads
/// the shift and NOS presses and clears them (`LocalCompetitor::UpdateRaceFixedUpdate`), so they
/// act on the first of the two steps; the throttle and the launch button stay set for both.
/// So a press can act only on every other physics frame.  Which frames (the phase: green on the
/// first or the second step of its rendered frame) depends on the race type: always phase 1 in a
/// casual race, either in a competitive one (`optimizer_request::race_input_phases`).  `None` =
/// every frame (60 FPS, the model before 2026-10-30).
///
/// The grid is per search, not per process (2026-10-31: the two phases of a request run at the
/// same time): the car of a search carries it (`Car::input_phase`, `car_grid`), and code without
/// a car takes it as a parameter.
/// Whether frame `f` takes an input under the grid `phase` (`None`: every frame).
#[inline(always)]
pub fn on_grid(phase: Option<i32>, f: i32) -> bool {
    phase.is_none_or(|p| (f - p).rem_euclid(2) == 0)
}
/// `CSR2_GRID_VERIFY=1` (diagnostics, 2026-10-30): every control raced must lie on the car's
/// input grid (`verify_grid`, at the scalar and lane race entries).
pub fn grid_verify() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_GRID_VERIFY").is_some());
    *ON
}
/// Panics unless every input of `c` lies on the input grid of `car` (`grid_verify`).
pub fn verify_grid(car: &Car, c: &Controls) {
    let g = car_grid(car);
    // (frames past the input horizon never act: "hold the gear to the line" markers)
    let ok = |f: i32| f >= c.frame_count || on_grid(g, f);
    assert!(
        c.shifts().iter().all(|&f| ok(f)) && (c.nos_frame < 0 || ok(c.nos_frame)),
        "control off the input grid {g:?}: {:?} nos {}",
        c.shifts(),
        c.nos_frame
    );
}
/// Frames between input frames (1 or 2).
pub fn grid_step(phase: Option<i32>) -> i32 {
    if phase.is_some() { 2 } else { 1 }
}
/// The input frame at or before `f`.
pub fn grid_floor(phase: Option<i32>, f: i32) -> i32 {
    if on_grid(phase, f) { f } else { f - 1 }
}
/// The input frame at or after `f`.
pub fn grid_ceil(phase: Option<i32>, f: i32) -> i32 {
    if on_grid(phase, f) { f } else { f + 1 }
}
/// A seed input frame (an automatic shift, a heuristic) moved onto the request's grid: the
/// input frame at or before `f`, and at least the first input frame from 1 on (inputs start
/// after green).  Identity at 60 FPS.
pub fn snap_input_frame(g: Option<i32>, f: i32) -> i32 {
    grid_floor(g, f).max(grid_ceil(g, 1))
}

/// The grid of a car (`Car::input_phase`).
#[inline(always)]
pub fn car_grid(car: &Car) -> Option<i32> {
    (car.input_phase >= 0).then_some(car.input_phase as i32)
}
/// The frame on which the shift margin leaves the gear, from the redline frame `r`: `r -
/// margin - 1`, not before `first`; on the grid, the input frame at or before it (or the first
/// one from `first` on, when that is later).
#[inline]
pub fn guard_leave_frame(car: &Car, r: i32, first: i32) -> i32 {
    let l = (r - car.shift_guard - 1).max(first);
    match car_grid(car) {
        None => l,
        g => {
            let f = grid_floor(g, r - car.shift_guard - 1);
            if f >= first { f } else { grid_ceil(g, first) }
        }
    }
}

pub const SHIFT_GUARD_MAX: i32 = 30;
static SHIFT_GUARD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static GUARD_DIST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x7f80_0000);
static GUARD_MAXT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0x7ff0_0000_0000_0000);
/// Shift margin of the request this process is working on (cars built afterwards carry it).
pub fn set_shift_guard(frames: i32) {
    SHIFT_GUARD.store(
        frames.clamp(0, SHIFT_GUARD_MAX),
        std::sync::atomic::Ordering::Relaxed,
    );
}
pub fn shift_guard() -> i32 {
    SHIFT_GUARD.load(std::sync::atomic::Ordering::Relaxed)
}
/// Race end of that request (`State::running`): a redline the car would only reach after the
/// race forces nothing.
pub fn set_guard_race(distance: f64, max_time: f64) {
    // (dist as f64) < distance  <=>  dist < lim, with lim the least binary32 >= distance
    let f = distance as f32;
    let lim = if (f as f64) < distance {
        f.next_up()
    } else {
        f
    };
    GUARD_DIST.store(lim.to_bits(), std::sync::atomic::Ordering::Relaxed);
    GUARD_MAXT.store(max_time.to_bits(), std::sync::atomic::Ordering::Relaxed);
}
fn guard_race() -> (f32, f64) {
    (
        f32::from_bits(GUARD_DIST.load(std::sync::atomic::Ordering::Relaxed)),
        f64::from_bits(GUARD_MAXT.load(std::sync::atomic::Ordering::Relaxed)),
    )
}

/// Frames a car may sit on the limiter up to the line for "hold the gear" to be weighed against
/// the early shift.
const GUARD_RIDE_FRAMES: i32 = 45;

/// `step` modes for the shift margin (`guard` argument of `step_impl`): off, act on existing
/// plans only (the lanes: they find the redline themselves), or plan every gear on entry by
/// looking ahead through the given frame (`i32::MAX`: as far as it takes).
pub const GUARD_OFF: i32 = i32::MIN;
pub const GUARD_LAZY: i32 = -1;

/// Diagnostics (CSR2_GUARD_STATS): look-aheads [open, bounded] and [calls, frames] of each.
pub static GUARD_STATS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];
struct GuardStat((), bool);

/// Outcome of the redline look-ahead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GuardPlan {
    /// the engine sits on the redline, wheels gripping, at the start of frame `r`; `at - 1` is the
    /// last frame for leaving the gear (never before the look-ahead's first frame); `stay`: the
    /// gear is held to the line instead
    Found { r: i32, at: i32, stay: bool },
    /// the race ends (or the throttle window, past which nothing is shifted) before that
    Clear,
    /// nothing up to the horizon
    Unknown,
}

/// Is `s` (start of a frame) the redline event of the shift margin?
#[inline(always)]
pub fn guard_red(s_rpm: f32, s_wheelspin: f32, car: &Car) -> bool {
    s_rpm >= car.redline && !(s_wheelspin > 0.0f32)
}

/// Shift-margin look-ahead from `s` (start of frame `s.frame_index`, in a gear that can be left):
/// follow the car with no further input to the first frame `R` that starts on the redline with
/// the wheels gripping; `L = max(R - margin - 1, s.frame_index)`.
/// `stay`: the line is within reach of `R` (`GUARD_RIDE_FRAMES`) and is crossed no later by
/// holding the gear than by changing up on `L` (no input after either).
/// A function of the state alone, and the same from every state of the input-free stretch that
/// lies at or before `L` - so races sharing a prefix share the plan, and it may be made late.
#[cold]
#[inline(never)]
pub fn guard_plan(s: &State, car: &Car, tn: &Tune, frame_count: i32, horizon: i32) -> GuardPlan {
    const RING: usize = 32;
    let (d, maxt) = guard_race();
    let n = car.shift_guard;
    let quiet = Controls {
        nshifts: 0,
        shifts: [0; MAX_SHIFTS],
        nos_frame: -1,
        frame_count,
    };
    let mut ring = [*s; RING];
    let mut c = *s;
    let first = s.frame_index;
    let _stat = GuardStat((), horizon == i32::MAX);
    let mut sidx = 0usize;
    loop {
        if !(c.t < maxt) || c.dist >= d || c.frame_index > frame_count.saturating_add(n + 1) {
            return GuardPlan::Clear;
        }
        if c.frame_index > horizon {
            return GuardPlan::Unknown;
        }
        if guard_red(c.rpm, c.wheelspin, car) {
            break;
        }
        ring[(c.frame_index as usize) % RING] = c;
        step_impl(&mut c, car, tn, &quiet, &mut sidx, None, GUARD_OFF);
    }
    let r = c.frame_index;
    let k = if _stat.1 { 0 } else { 2 };
    GUARD_STATS[k].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    GUARD_STATS[k + 1].fetch_add((r - first) as u64, std::sync::atomic::Ordering::Relaxed);
    let l = guard_leave_frame(car, r, first);
    let at_l = if l == r { c } else { ring[(l as usize) % RING] };
    guard_decide(&at_l, &c, car, tn, frame_count)
}

/// The plan of a stretch whose redline frame is known: `at_l` and `at_r` are its states at the
/// start of frame `L` and of the redline frame `R` (see `guard_plan`).
pub fn guard_decide(
    at_l: &State,
    at_r: &State,
    car: &Car,
    tn: &Tune,
    frame_count: i32,
) -> GuardPlan {
    let (d, maxt) = guard_race();
    let n = car.shift_guard;
    let (l, r) = (at_l.frame_index, at_r.frame_index);
    let quiet = Controls {
        nshifts: 0,
        shifts: [0; MAX_SHIFTS],
        nos_frame: -1,
        frame_count,
    };
    let mut c = *at_r;
    let mut sidx = 0usize;
    // time at the line when holding the gear ...
    let line_time = |c: &State| c.milestone_timer - (c.dist - d) / c.v.max(1.0e-6f32);
    let mut hold = None;
    // (weighed only with the line within reach: `GUARD_RIDE_FRAMES` at 5/4 of the speed at R)
    let reach = (GUARD_RIDE_FRAMES as f32 * car.dt) * (c.v * 1.25f32);
    let tries = if d - c.dist <= reach {
        GUARD_RIDE_FRAMES + 1
    } else {
        0
    };
    for _ in 0..tries {
        if c.dist >= d {
            hold = Some(line_time(&c));
            break;
        }
        if !(c.t < maxt) {
            break;
        }
        step_impl(&mut c, car, tn, &quiet, &mut sidx, None, GUARD_OFF);
    }
    let Some(hold) = hold else {
        return GuardPlan::Found {
            r,
            at: l + 1,
            stay: false,
        };
    };
    // ... and when changing up on L
    let mut c = *at_l;
    let mut up = quiet;
    up.nshifts = 1;
    up.shifts[0] = l;
    let mut sidx = 0usize;
    let mut shifted = f32::INFINITY;
    for _ in 0..(n + 2 * GUARD_RIDE_FRAMES + 2) {
        if c.dist >= d {
            shifted = line_time(&c);
            break;
        }
        step_impl(&mut c, car, tn, &up, &mut sidx, None, GUARD_OFF);
    }
    GuardPlan::Found {
        r,
        at: l + 1,
        stay: hold <= shifted,
    }
}

pub const N_CAR_SCALARS: usize = 31;

impl Car {
    /// Build from the 31 scalars of `native_bridge._engine_scalars` (as doubles, converted to
    /// binary32 exactly like the C `engine_init_impl`) and the curve samples.
    pub fn from_scalars(
        d: &[f64],
        torque: Vec<f32>,
        spin: Option<Vec<f32>>,
        grip: Option<Vec<f32>>,
    ) -> Result<Car, String> {
        if d.len() != N_CAR_SCALARS {
            return Err(format!("expected {} scalars", N_CAR_SCALARS));
        }
        let f = |k: usize| d[k] as f32;
        let ngears = d[0] as i32;
        if ngears < 1 || ngears as usize > MAX_GEARS {
            return Err("bad gear count".into());
        }
        if torque.len() < 2
            || spin.as_ref().is_some_and(|s| s.len() < 2)
            || grip.as_ref().is_some_and(|g| g.len() < 2)
        {
            return Err("curves need >=2 samples".into());
        }
        // the loop clock must advance (a non-positive or NaN DT would never finish a race)
        if !(d[28] > 0.0) {
            return Err("DT must be positive".into());
        }
        let torque = Curve::new(torque)?;
        let spin = match spin {
            Some(v) => Some(Curve::new(v)?),
            None => None,
        };
        let grip = match grip {
            Some(v) => Some(Curve::new(v)?),
            None => None,
        };
        Ok(Car {
            ngears,
            r: f(1),
            pi_f32: f(2),
            redline: f(3),
            idle: f(4),
            engine_span: f(5),
            force_span: f(6),
            rev_rate: f(7),
            rev_limiter_time: f(8),
            cd_first: f(9),
            cd_other: f(10),
            peak_hp: f(11),
            tplm: f(12),
            dampening: f(13),
            misfire: f(14),
            limp: f(15),
            ft: f(16),
            hp2tq: f(17),
            mph: f(18),
            dt: f(19),
            inv150: f(20),
            efric_max: f(21),
            spin_max: f(22),
            eps_clutch: f(23),
            nos_gate: f(24),
            quarter: f(25),
            half: f(26),
            mile: f(27),
            dt_d: d[28],
            spin_min: f(29),
            spin_span: f(30),
            torque,
            spin,
            grip,
            grip_lo: 0.0,
            grip_span: 0.0,
            mult_after_launch_hold_offset: 0.0,
            shift_guard: 0,
            input_phase: -1,
            goal_sm: 0,
            weather: None,
        })
    }

    #[inline(always)]
    pub fn has_spin(&self) -> bool {
        self.spin.is_some()
    }

    /// Torque-curve sample used for engine force and drive (force span).
    #[inline(always)]
    pub fn torque_force(&self, rpm: f32) -> f32 {
        curve_rpm(&self.torque, rpm, self.idle, self.force_span)
    }
}

/// FD x TP x NR dependent constants (the `tune_constants` tuple).
#[derive(Clone, Copy, Debug, Default)]
pub struct Tune {
    /// [0] = neutral 0, [g] = combined ratio of gear g
    pub combined: [f32; MAX_GEARS + 1],
    pub first_gear_max_mph: f32,
    pub mass_normal: f32,
    pub k_drag: f32,
    pub rolling: f32,
    pub grip_n: f32,
    pub grip_nos: f32,
    pub nos_start: f32,
    pub nos_hp: f32,
    pub mass_nos: f32,
}

impl Tune {
    /// Tune tuple layout: (ngears combined ratios..., first_gear_max_mph, mass_normal, k_drag,
    /// rolling, grip_n, grip_nos, nos_start, nos_hp, mass_nos), converted to binary32.
    pub fn from_values(ngears: i32, v: &[f64]) -> Result<Tune, String> {
        let g = ngears as usize;
        if v.len() != g + 9 {
            return Err(format!("tune tuple needs {} values", g + 9));
        }
        let mut t = Tune::default();
        t.combined[0] = 0.0;
        for (c, &x) in t.combined[1..=g].iter_mut().zip(&v[..g]) {
            *c = x as f32;
        }
        let f = |k: usize| v[g + k] as f32;
        t.first_gear_max_mph = f(0);
        t.mass_normal = f(1);
        t.k_drag = f(2);
        t.rolling = f(3);
        t.grip_n = f(4);
        t.grip_nos = f(5);
        t.nos_start = f(6);
        t.nos_hp = f(7);
        t.mass_nos = f(8);
        Ok(t)
    }
}

/// Green (pre-race) state: (current_rpm, rev_limiter_timer, has_launched,
/// has_engaged_clutch_before_launch, time_engaged_clutch_before_launch).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pre {
    pub rpm: f32,
    pub rev_timer: f32,
    pub launched: bool,
    pub engaged: bool,
    pub held: f32,
    /// Launch (2026-10-08, corrected 2026-10-09): 0 = automatic launch, first gear on the green
    /// frame.  > 0 = manual launch (clutch races): the race frame on which the game reads the
    /// clutch let in (`CarPhysics::HandleInputs`: `HasEngagedClutch`); within 0 < race timer
    /// < 0.2 s that fires the clutch-launch nitrous boost (`Engine::ApplyNitrousBoostOnLaunch
    /// (0.1)`), and first gear follows one frame later (`LocalCompetitor::UpdateRaceFixedUpdate`
    /// asks for it once it sees the launch; `GearBox::GearShiftUp` refuses before).  The clutch
    /// press is only read from the green frame on, so the earliest manual launch is frame 1.
    pub launch_frame: i32,
}

/// Launch programs and pre-race keys carry a manual launch frame `k` as `phase + k * LAUNCH_CODE`
/// and `launched + 2 * k` (2026-10-08); automatic launches (k = 0) are unchanged.
pub const LAUNCH_CODE: i64 = 1000;

/// A program's first entry split into (manual launch frame, phase).  The phase is the length of
/// the first throttle segment relative to the limiter cycle start (`RaceSetup::launch_family`):
/// >= 0 holds into the limiter cycle, < 0 (2026-10-16) presses from idle for fewer frames, so the
/// > phase lies in [-LAUNCH_CODE / 2, LAUNCH_CODE / 2) and the frame is recovered by rounding.
pub fn split_launch(code: i64) -> (i64, i64) {
    let k = (code + LAUNCH_CODE / 2).div_euclid(LAUNCH_CODE);
    (k, code - k * LAUNCH_CODE)
}

/// Inverse of `split_launch`.
pub fn join_launch(launch_frame: i64, phase: i64) -> i64 {
    phase + launch_frame * LAUNCH_CODE
}

/// Sparse controls: sorted unique shift frames, optional NOS frame, input horizon.
#[derive(Clone, Copy, Debug)]
pub struct Controls {
    pub nshifts: usize,
    pub shifts: [i32; MAX_SHIFTS],
    /// < 0 = none
    pub nos_frame: i32,
    pub frame_count: i32,
}

impl Controls {
    /// Sort + unique (frozenset semantics), like `csr2_parse_controls`.
    pub fn new(
        shifts: &[i32],
        nos_frame: Option<i32>,
        frame_count: i32,
    ) -> Result<Controls, String> {
        if shifts.len() > MAX_SHIFTS {
            return Err("too many shifts".into());
        }
        let mut c = Controls {
            nshifts: 0,
            shifts: [0; MAX_SHIFTS],
            nos_frame: nos_frame.unwrap_or(-1),
            frame_count,
        };
        c.shifts[..shifts.len()].copy_from_slice(shifts);
        c.shifts[..shifts.len()].sort_unstable();
        for i in 0..shifts.len() {
            if c.nshifts == 0 || c.shifts[i] != c.shifts[c.nshifts - 1] {
                c.shifts[c.nshifts] = c.shifts[i];
                c.nshifts += 1;
            }
        }
        c.shifts[c.nshifts..].fill(0);
        Ok(c)
    }

    pub fn shifts(&self) -> &[i32] {
        &self.shifts[..self.nshifts]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub rpm: f32,
    pub clutch: f32,
    pub clutch_delay: f32,
    pub held_before_launch: f32,
    pub rev_limiter_timer: f32,
    pub v: f32,
    pub dist: f32,
    pub milestone_timer: f32,
    pub wheelspin: f32,
    pub engine_force_prev: f32,
    pub mass: f32,
    pub nitrous_left: f32,
    pub engine_launch_rpm: f32,
    pub qm_time: f32,
    pub hm_time: f32,
    pub mile_time: f32,
    pub t: f64,
    pub gear: i32,
    pub frame_index: i32,
    pub has_launched: bool,
    pub has_engaged_clutch_before_launch: bool,
    pub launch_boost_active: bool,
    pub nitrous_armed: bool,
    pub has_used_nitrous: bool,
    pub nitrous_using: bool,
    pub fake_graph_on: bool,
    pub qm_rec: bool,
    pub hm_rec: bool,
    pub mile_rec: bool,
    pub finished: bool,
    /// 0-60 / 0-100 mph threshold times and the speed at the quarter / half crossing.
    pub t060: f32,
    pub t0100: f32,
    pub spd_qm: f32,
    pub spd_hm: f32,
    pub sm_idx: u8,
    /// Shift margin (`Car::shift_guard` > 0 only): last frame for leaving this gear + 1, 0 = none
    pub guard_at: i32,
    /// ... and the gear is held to the line instead (see `guard_plan`)
    pub guard_stay: bool,
    /// schedule inputs used up by margin shifts
    pub sched_used: i32,
    /// frame of the launch (`Pre::launch_frame`)
    pub launch_frame: i32,
    /// first frame of the current input-free stretch (after the last gear change / NOS arming)
    pub guard_from: i32,
    /// `guard_at` / `guard_stay` are the plan of that stretch (else: not looked ahead yet)
    pub guard_planned: bool,
}

/// Goal metric codes (Python: suite_runner.GOAL_METRIC).  Speed traps are maximised, so they
/// are returned negated: every optimizer minimises the metric.
pub const M_QM: i32 = 0;
pub const M_HM: i32 = 1;
pub const M_MILE: i32 = 2;
pub const M_060: i32 = 3;
pub const M_0100: i32 = 4;
pub const M_TRAP_QM: i32 = 5;
pub const M_TRAP_HM: i32 = 6;
/// sim.NEG_MPS_PER_MPH, bits 0xBEE4FAF6
pub const NEG_MPS_PER_MPH: f32 = -0.447_227_18_f32;

impl State {
    /// Initialise from the exact green/pre-race mapping.
    pub fn init(car: &Car, tn: &Tune, pre: &Pre) -> State {
        let mut rpm = pre.rpm;
        rpm = pymin(car.redline, rpm);
        rpm = pymax(car.idle, rpm);
        State {
            rpm,
            gear: 0,
            clutch: 0.0,
            clutch_delay: car.cd_first,
            has_launched: pre.launched,
            has_engaged_clutch_before_launch: pre.engaged,
            held_before_launch: pre.held,
            launch_frame: pre.launch_frame,
            rev_limiter_timer: pre.rev_timer,
            mass: tn.mass_normal,
            nitrous_left: tn.nos_start,
            fake_graph_on: true,
            ..State::default()
        }
    }

    /// Value of a goal metric after a run, or None if the goal was not reached.
    pub fn metric_value(&self, metric: i32) -> Option<f64> {
        match metric {
            M_QM => self.qm_rec.then_some(self.qm_time as f64),
            M_MILE => self.mile_rec.then_some(self.mile_time as f64),
            M_060 => (self.sm_idx >= 1).then_some(self.t060 as f64),
            M_0100 => (self.sm_idx >= 2).then_some(self.t0100 as f64),
            M_TRAP_QM => self.qm_rec.then(|| -(self.spd_qm as f64)),
            M_TRAP_HM => self.hm_rec.then(|| -(self.spd_hm as f64)),
            _ => self.hm_rec.then_some(self.hm_time as f64),
        }
    }

    /// Largest frame index a race may reach without the i32 frame counter wrapping (the
    /// reference compares frame numbers; a wrap would re-trigger inputs).
    pub fn frames_fit(car: &Car, start_frame: i32, max_time: f64) -> bool {
        max_time.is_nan() || (max_time / car.dt_d) + (start_frame as f64) + 2.0 < (i32::MAX as f64)
    }

    /// Loop condition of a race: within the time limit, short of the distance, and (sprint
    /// goal, `Car::goal_sm`) short of the goal speed.
    #[inline(always)]
    pub fn running(&self, car: &Car, distance: f64, max_time: f64) -> bool {
        self.t < max_time
            && (self.dist as f64) < distance
            && (car.goal_sm == 0 || self.sm_idx < car.goal_sm)
    }
}

/// Values a caller already holds that `step` would otherwise recompute (2026-10-06).  Each is a
/// pure function of the stated input, computed by the very expression `step` uses, and is used
/// only when that input is bit-identical; otherwise `step` computes the value itself.  A hinted
/// step therefore returns exactly the state of the plain one.
#[derive(Clone, Copy)]
pub struct StepHint {
    /// bits of the `engine_launch_rpm` that `gate_zero` and `spin_add` were computed for
    pub elr_bits: u32,
    /// fake-graph gate == 0 at that launch rpm
    pub gate_zero: bool,
    /// `curve_u(spin, (engine_launch_rpm - spin_min) / spin_span)` at that launch rpm
    pub spin_add: f32,
    /// `curve_affine(grip, +0.0, grip_lo, grip_span)` (used when wheelspin is exactly +0.0)
    pub grip_at_zero: f32,
}

/// Advance exactly one frame.  `sidx` is a monotonic cursor into `ctl.shifts`.
#[inline(always)]
pub fn step(s: &mut State, car: &Car, tn: &Tune, ctl: &Controls, sidx: &mut usize) {
    step_impl(s, car, tn, ctl, sidx, None, guard_mode(car))
}

/// `step` with caller-held values (see [`StepHint`]); bit-identical to `step`.
#[inline(always)]
pub fn step_hinted(
    s: &mut State,
    car: &Car,
    tn: &Tune,
    ctl: &Controls,
    sidx: &mut usize,
    hint: &StepHint,
) {
    step_impl(s, car, tn, ctl, sidx, Some(hint), guard_mode(car))
}

/// `step_hinted` in an explicit shift-margin mode (the lanes).
#[inline(always)]
pub fn step_hinted_guard(
    s: &mut State,
    car: &Car,
    tn: &Tune,
    ctl: &Controls,
    sidx: &mut usize,
    hint: Option<&StepHint>,
    guard: i32,
) {
    step_impl(s, car, tn, ctl, sidx, hint, guard)
}

#[inline(always)]
fn guard_mode(car: &Car) -> i32 {
    if car.shift_guard > 0 {
        i32::MAX
    } else {
        GUARD_OFF
    }
}

#[inline(always)]
fn step_impl(
    s: &mut State,
    car: &Car,
    tn: &Tune,
    ctl: &Controls,
    sidx: &mut usize,
    hint: Option<&StepHint>,
    guard: i32,
) {
    let guard_h = guard;
    let guard = guard != GUARD_OFF;
    let qzero = 0.0f32;
    let qone = 1.0f32;
    let misfire = car.misfire;
    let fi = s.frame_index;
    let in_range = fi < ctl.frame_count;
    let mut throttle = if !in_range {
        qzero
    } else if s.gear <= 1 || s.clutch >= qone {
        // neutral (throttle_held asserted True), first gear, or the clutch fully in
        qone
    } else {
        qzero
    };

    if guard_h == i32::MAX && !s.guard_planned && s.gear >= 1 && s.gear < car.ngears {
        // a state handed over without a plan (it is clear through this frame + margin + 1)
        guard_set(s, guard_plan(s, car, tn, ctl.frame_count, i32::MAX));
    }
    if guard && (s.sched_used as usize) > *sidx {
        *sidx = s.sched_used as usize; // inputs an early (margin) shift has already used up
    }
    while *sidx < ctl.nshifts && ctl.shifts[*sidx] < fi {
        *sidx += 1;
    }
    let mut scheduled_up = in_range && *sidx < ctl.nshifts && ctl.shifts[*sidx] == fi;
    // Shift margin: from frame L on the gear's shift is made at once if one is still to come
    // (it takes the next input of the schedule), or not at all when the gear is held to the line.
    let mut forced_up = false;
    if guard && s.guard_at > 0 && fi >= s.guard_at - 1 && on_grid(car_grid(car), fi) {
        if s.guard_stay {
            if fi > s.guard_at - 1 {
                scheduled_up = false;
            }
        } else if in_range && *sidx < ctl.nshifts {
            forced_up = !scheduled_up;
        } else {
            s.guard_at = 0;
        }
    }
    let nos_was = s.nitrous_armed;
    let gear_was = s.gear;
    // Launch: automatic, first gear on the green frame; or manual: the clutch is let in on
    // `s.launch_frame` (within the boost window this fires the launch nitrous boost, as
    // HandleInputs does) and first gear follows on the next frame.
    let manual_lf = s.launch_frame > 0;
    let launch_now = in_range && s.gear < 1 && fi >= s.launch_frame + manual_lf as i32;
    if in_range
        && manual_lf
        && s.gear < 1
        && fi == s.launch_frame
        && s.milestone_timer > 0.0f32
        && s.milestone_timer < LAUNCH_BOOST_WINDOW
    {
        s.nitrous_left = LAUNCH_BOOST_TIME;
        s.launch_boost_active = true;
    }
    let gear_up_input = scheduled_up || forced_up || launch_now;
    let nitrous_input_raw =
        in_range && ctl.nos_frame >= 0 && fi == ctl.nos_frame && s.milestone_timer >= car.nos_gate;

    let can_attempt_up =
        gear_up_input && s.gear < car.ngears && (s.gear == 0 || s.clutch >= 1.0f32);
    if can_attempt_up {
        if forced_up {
            *sidx += 1;
            s.sched_used = *sidx as i32;
        }
        let old_gear = s.gear;
        s.gear += 1;
        s.clutch = 0.0;
        s.clutch_delay = if old_gear == 0 {
            car.cd_first
        } else {
            car.cd_other
        };
        let gf_now = if s.nitrous_using {
            tn.grip_nos
        } else {
            tn.grip_n
        };
        let mut tq_s = curve_rpm(&car.torque, s.rpm, car.idle, car.engine_span);
        if s.nitrous_using && s.nitrous_left > qzero {
            let mut n = tn.nos_hp * car.hp2tq;
            n /= s.rpm;
            tq_s += n;
        }
        let shift_ratio = tn.combined[s.gear as usize];
        let num = s.v * 60.0f32;
        let den = (car.r + car.r) * car.pi_f32;
        let shift_wheel_rpm = num / den;
        let shift_over = (shift_wheel_rpm * shift_ratio) - car.redline;
        let shift_accel;
        if shift_over > 0.0f32 {
            let mut norm = shift_over + -50.0f32;
            norm /= 500.0f32;
            let mut frac = norm;
            if frac > 1.0f32 {
                frac = 1.0;
            }
            if norm < 0.0f32 {
                frac = 0.0;
            }
            shift_accel = (frac * car.peak_hp) * -0.5f32;
        } else {
            let mut nu = tq_s * shift_ratio;
            nu *= car.ft;
            let de = car.r * s.mass;
            shift_accel = (nu / de) * throttle;
        }
        let ef_s = (shift_accel * s.mass) * misfire;
        let spin;
        if gf_now > 0.0f32 && ef_s > gf_now {
            let mut sp = (ef_s / gf_now) + -1.0f32;
            sp = pymin(car.spin_max, sp);
            sp = pymax(0.0, sp);
            spin = sp;
        } else {
            spin = 0.0;
        }
        s.wheelspin = spin;
    }
    let combined = tn.combined[s.gear as usize];
    if s.rev_limiter_timer > qzero && s.gear == 0 {
        throttle = qzero;
    }
    s.rev_limiter_timer -= car.dt;

    let nitrous_input = nitrous_input_raw;
    if nitrous_input {
        s.has_used_nitrous = true;
    }
    s.nitrous_using = false;
    if s.nitrous_left > qzero {
        let mut boost_still_running = false;
        if s.launch_boost_active {
            s.nitrous_left -= car.dt;
            if s.nitrous_left > qzero {
                boost_still_running = true;
            } else {
                s.launch_boost_active = false;
                if !s.nitrous_armed {
                    s.nitrous_left = tn.nos_start;
                }
            }
            s.nitrous_using = true;
        }
        if nitrous_input {
            if !s.nitrous_armed {
                s.nitrous_armed = true;
                if boost_still_running {
                    s.nitrous_left = tn.nos_start;
                    s.launch_boost_active = false;
                }
            }
            s.nitrous_left -= car.dt;
            s.nitrous_using = true;
        } else if !s.launch_boost_active && s.nitrous_armed {
            s.nitrous_left -= car.dt;
            s.nitrous_using = true;
        }
    }
    let ntq_on = s.nitrous_using && s.nitrous_left > qzero;
    let mass = if s.nitrous_using {
        tn.mass_nos
    } else {
        tn.mass_normal
    };
    s.mass = mass;

    // implied_pre = fgearedrpm32(v, r, PI, combined)
    let diameter = car.r + car.r;
    let gnum = s.v * 60.0f32;
    let gden = diameter * car.pi_f32;
    let implied_pre = (gnum / gden) * combined;
    let over_pre = implied_pre - car.redline;
    let mut engine_force;
    let mut rpm = s.rpm;
    if over_pre > 0.0f32 {
        let mut norm = over_pre + -50.0f32;
        norm /= 500.0f32;
        let mut frac = norm;
        if frac > 1.0f32 {
            frac = 1.0;
        }
        if norm < 0.0f32 {
            frac = 0.0;
        }
        let acc = (frac * car.peak_hp) * -0.5f32;
        engine_force = (acc * mass) * misfire;
    } else {
        let mut torque = car.torque_force(rpm);
        if ntq_on && rpm > 1.0f32 {
            let mut n = tn.nos_hp * car.hp2tq;
            n /= rpm;
            torque += n;
        }
        let mut nu = torque * combined;
        nu *= car.ft;
        let de = car.r * mass;
        let acc = (nu / de) * throttle;
        engine_force = (acc * mass) * misfire;
    }
    if s.gear == 0 && rpm >= car.redline && s.rev_limiter_timer < qzero {
        s.rev_limiter_timer = car.rev_limiter_time * 0.25f32;
    }
    let geared = implied_pre;
    if s.gear == 0 {
        let mut target = car.redline * throttle;
        target = pymin(car.redline, target);
        target = pymax(car.idle, target);
        if target > rpm {
            rpm += (car.rev_rate * 1.5f32) * car.dt;
        } else {
            let span = car.redline - car.idle;
            let mut norm = if span != 0.0f32 {
                (rpm - car.idle) / span
            } else {
                qzero
            };
            norm = pymin(qone, norm);
            norm = pymax(0.6f32, norm);
            let decay = ((norm * car.rev_rate) * norm) * car.dt;
            rpm -= decay;
        }
        rpm = pymin(car.redline, rpm);
        rpm = pymax(car.idle, rpm);
    } else {
        if !s.has_launched {
            s.has_launched = true;
            if s.has_engaged_clutch_before_launch {
                if s.held_before_launch <= qone {
                    let scaled = (1.0f32 - s.held_before_launch) * rpm;
                    rpm = pymax(scaled, car.idle);
                } else {
                    rpm = car.idle + car.mult_after_launch_hold_offset;
                }
            }
            throttle = qone;
            let over_init = geared - car.redline;
            let accel_init;
            if over_init > 0.0f32 {
                let mut norm = over_init + -50.0f32;
                norm /= 500.0f32;
                let mut frac = norm;
                if frac > 1.0f32 {
                    frac = 1.0;
                }
                if norm < 0.0f32 {
                    frac = 0.0;
                }
                accel_init = (frac * car.peak_hp) * -0.5f32;
            } else {
                let mut tq = car.torque_force(rpm);
                if ntq_on && rpm > 1.0f32 {
                    let mut n = tn.nos_hp * car.hp2tq;
                    n /= rpm;
                    tq += n;
                }
                let mut nu = tq * combined;
                nu *= car.ft;
                let de = car.r * mass;
                let a = (nu / de) * 1.0f32;
                accel_init = a * throttle;
            }
            engine_force = (accel_init * mass) * misfire;
            let gf_init = if s.nitrous_using {
                tn.grip_nos
            } else {
                tn.grip_n
            };
            let mut init_spin = if gf_init > 0.0f32 {
                (engine_force / gf_init) + -1.0f32
            } else {
                qzero
            };
            init_spin = pymin(car.spin_max, init_spin);
            s.wheelspin = pymax(0.0, init_spin);
            // 6.8.0: the fake wheelspin graph reads LaunchRPM / optimalLaunchRPMMultiplier
            s.engine_launch_rpm = match &car.weather {
                Some(w) => rpm / w.launch_div,
                None => rpm,
            };
        }
        if s.wheelspin > 0.0f32 && geared < rpm {
            rpm += s.wheelspin + 1.0f32;
        } else {
            let delta = rpm - geared;
            let half_delta = delta * 0.5f32;
            let blend = geared + half_delta;
            let mut k = s.clutch;
            if k <= 0.0f32 {
                k = 0.0;
            } else if k > 1.0f32 {
                k = 1.0;
            }
            let gp = blend * k;
            let one_minus = 1.0f32 - k;
            let fp = rpm * one_minus;
            let mut out = gp + fp;
            if out < car.idle {
                out = car.idle;
            }
            if out > car.redline {
                out = car.redline;
            }
            rpm = out;
        }
    }
    s.rpm = rpm;
    s.engine_force_prev = engine_force;

    if s.gear != 0 && s.clutch < 1.0f32 {
        let st = car.dt / s.clutch_delay;
        let mut cl = s.clutch + st;
        cl = pymin(qone, cl);
        cl = pymax(0.0, cl);
        if (cl + car.eps_clutch) >= qone {
            cl = qone;
        }
        s.clutch = cl;
    }
    let gf = if s.nitrous_using {
        tn.grip_nos
    } else {
        tn.grip_n
    };
    let mut base_spin = if gf > 0.0f32 {
        (engine_force / gf) + -1.0f32
    } else {
        0.0
    };
    if let Some(spin) = &car.spin {
        // the caller's gate / offset for this exact launch rpm, if it holds them
        let held = hint.filter(|h| h.elr_bits == s.engine_launch_rpm.to_bits());
        if s.gear != 0 && s.fake_graph_on {
            let gate_zero = match held {
                Some(h) => h.gate_zero,
                None => {
                    let gate = if car.engine_span == 0.0f32 {
                        curve_u(spin, qzero)
                    } else {
                        curve_affine(spin, s.engine_launch_rpm, car.idle, car.engine_span)
                    };
                    gate == 0.0f32
                }
            };
            if gate_zero {
                s.fake_graph_on = false;
            }
        }
        if s.fake_graph_on
            && (s.gear == 1 || (s.gear >= 2 && (s.v * car.mph) < tn.first_gear_max_mph))
        {
            let add = match held {
                Some(h) => h.spin_add,
                None => {
                    let u = (s.engine_launch_rpm - car.spin_min) / car.spin_span;
                    curve_u(spin, u)
                }
            };
            base_spin += add;
        }
    }
    base_spin = pymin(car.spin_max, base_spin);
    s.wheelspin = pymax(0.0, base_spin);
    if s.gear == 0 && rpm >= car.redline && s.rev_limiter_timer < qzero {
        s.rev_limiter_timer = car.rev_limiter_time * 0.25f32;
    }

    let mut drive;
    if over_pre > 0.0f32 {
        let mut norm = over_pre + -50.0f32;
        norm /= 500.0f32;
        let mut frac = norm;
        if frac > 1.0f32 {
            frac = 1.0;
        }
        if norm < 0.0f32 {
            frac = 0.0;
        }
        let acc = (frac * car.peak_hp) * -0.5f32;
        drive = acc * mass;
        drive *= misfire;
        drive *= s.clutch;
        drive *= car.tplm;
        drive *= car.limp;
        drive *= car.dampening;
    } else {
        let mut torque = car.torque_force(rpm);
        if ntq_on && rpm > 1.0f32 {
            let mut n = tn.nos_hp * car.hp2tq;
            n /= rpm;
            torque += n;
        }
        let mut nu = torque * combined;
        nu *= car.ft;
        let de = car.r * mass;
        let acc = (nu / de) * throttle;
        drive = acc * mass;
        drive *= misfire;
        drive *= s.clutch;
        drive *= car.tplm;
        drive *= car.limp;
        drive *= car.dampening;
    }
    let v = s.v;
    let drag = (tn.k_drag * v) * v;
    let roll = if (v as f64) >= 0.1 { tn.rolling } else { 0.0 };
    let mut ex = v * car.inv150;
    if ex < 0.0f32 {
        ex = 0.0;
    }
    if ex > 1.0f32 {
        ex = 1.0;
    }
    let efric = ex * car.efric_max;
    let gfrac = match &car.grip {
        None => 1.0f32,
        Some(g) => {
            if car.grip_span == 0.0f32 {
                curve_u(g, 0.0)
            } else {
                match hint {
                    // wheelspin is exactly +0.0: the caller's sample at +0.0
                    Some(h) if s.wheelspin.to_bits() == 0 => h.grip_at_zero,
                    _ => curve_affine(g, s.wheelspin, car.grip_lo, car.grip_span),
                }
            }
        }
    };
    let limit = gf * gfrac;
    let dmin = pymin(drive, limit); // min(drive, limit)
    drive = pymax(-limit, dmin); // max(-limit, ...)
    let mut net = drive - drag;
    net -= roll;
    net -= efric;
    if let Some(w) = &car.weather {
        // CarPhysics::IntegrateEuler (6.8.0): F - CalculateTrackDebuffForceModifier(dt) * F
        let m = if !s.has_launched {
            0.0f32
        } else if s.milestone_timer < w.dur {
            w.m_init
        } else {
            w.m_pers
        };
        net = net - m * net;
    }
    let mut dv = net * car.dt;
    dv /= mass;
    let mut nv = v + dv;
    if nv < 0.0f32 {
        nv = 0.0;
    }
    let nd = s.dist + nv * car.dt;
    s.v = nv;
    s.dist = nd;
    s.t += car.dt_d;
    s.milestone_timer += car.dt;
    if !s.qm_rec && nd > car.quarter && nv > 0.0f32 {
        s.qm_time = s.milestone_timer - ((nd - car.quarter) / nv);
        s.qm_rec = true;
        s.spd_qm = nv * car.mph;
    }
    if !s.hm_rec && nd > car.half && nv > 0.0f32 {
        s.hm_time = s.milestone_timer - ((nd - car.half) / nv);
        s.hm_rec = true;
        s.spd_hm = nv * car.mph;
    }
    if !s.mile_rec && nd > car.mile && nv > 0.0f32 {
        s.mile_time = s.milestone_timer - ((nd - car.mile) / nv);
        s.mile_rec = true;
    }
    // sim.advance_speed_milestone: one threshold per frame, float32 in this exact order:
    // accel = (v - v_prev) / dt; over = v + threshold * NEG_MPS_PER_MPH; t = timer - over / accel
    if s.sm_idx < 2 {
        let th = if s.sm_idx != 0 { 100.0f32 } else { 60.0f32 };
        let spd_mph = nv * car.mph;
        if spd_mph >= th {
            let accel = (nv - v) / car.dt;
            let over = nv + th * NEG_MPS_PER_MPH;
            let tm = s.milestone_timer - over / accel;
            if s.sm_idx != 0 {
                s.t0100 = tm;
            } else {
                s.t060 = tm;
            }
            s.sm_idx += 1;
        }
    }
    s.frame_index = fi + 1;
    if guard && (s.gear != gear_was || s.nitrous_armed != nos_was) {
        // a new input-free stretch: its plan is made now, or left to whoever finds the redline
        s.guard_from = fi + 1;
        if s.gear >= 1 && s.gear < car.ngears {
            let plan = if guard_h > fi {
                guard_plan(s, car, tn, ctl.frame_count, guard_h)
            } else {
                GuardPlan::Unknown
            };
            guard_set(s, plan);
        } else {
            guard_set(s, GuardPlan::Clear);
        }
    }
}

/// Store a look-ahead outcome in the state.
#[inline(always)]
pub fn guard_set(s: &mut State, plan: GuardPlan) {
    (s.guard_at, s.guard_stay, s.guard_planned) = match plan {
        GuardPlan::Found { at, stay, .. } => (at, stay, true),
        GuardPlan::Clear => (0, false, true),
        GuardPlan::Unknown => (0, false, false),
    };
}

/// Run until the loop condition fails or `frame_index` reaches `stop_frame` (if >= 0).
/// Returns the number of frames stepped.
pub fn run(
    s: &mut State,
    car: &Car,
    tn: &Tune,
    ctl: &Controls,
    distance: f64,
    max_time: f64,
    stop_frame: i32,
) -> i64 {
    if grid_verify() {
        verify_grid(car, ctl);
    }
    let mut sidx = 0usize;
    let mut n = 0i64;
    while s.running(car, distance, max_time) {
        if stop_frame >= 0 && s.frame_index >= stop_frame {
            return n;
        }
        step(s, car, tn, ctl, &mut sidx);
        n += 1;
    }
    s.finished = true;
    n
}

/// Shift margin: the shift inputs of `ctl` as the car makes them in this race - an input used up
/// by an early (margin) shift moves to that shift's frame, an input not made because the gear is
/// held to the line moves past the race (the end of the throttle window).  Same order as
/// `ctl.shifts()`; `None` when nothing moves or the frames would no longer be distinct.
pub fn effective_shifts(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    ctl: &Controls,
    distance: f64,
    max_time: f64,
) -> Option<Vec<i32>> {
    if car.shift_guard <= 0 {
        return None;
    }
    let mut out = ctl.shifts().to_vec();
    let n = out.len();
    if n == 0 {
        return None;
    }
    let mut st = State::init(car, tn, pre);
    let mut sidx = 0usize;
    let mut parked = 0;
    while st.running(car, distance, max_time) {
        let prev = st;
        let fi = st.frame_index;
        step(&mut st, car, tn, ctl, &mut sidx);
        if st.sched_used > prev.sched_used {
            out[st.sched_used as usize - 1] = fi;
        } else if prev.guard_stay && prev.guard_at > 0 && fi > prev.guard_at - 1 {
            let mut j = (prev.sched_used as usize).min(n);
            while j < n && ctl.shifts[j] < fi {
                j += 1;
            }
            if j < n && ctl.shifts[j] == fi {
                // a shift held to the line is parked on the last input frames of the horizon,
                // which the race never reaches (on the car's input grid at 30 FPS)
                parked += 1;
                let g = car_grid(car);
                out[j] = grid_floor(g, ctl.frame_count - 1) - grid_step(g) * (parked - 1);
            }
        }
    }
    let mut sorted = out.clone();
    sorted.sort_unstable();
    if out.as_slice() == ctl.shifts() || sorted.windows(2).any(|w| w[0] == w[1]) || sorted[0] <= 0 {
        return None;
    }
    Some(out)
}

/// Bitwise equality of the race-defining data (2026-09-30av: guards that a mid-race bound
/// describes exactly a race cache's race, without formatting).
impl Curve {
    pub fn bits_eq(&self, o: &Curve) -> bool {
        self.n == o.n
            && self.step.to_bits() == o.step.to_bits()
            && self.v.len() == o.v.len()
            && self
                .v
                .iter()
                .zip(&o.v)
                .all(|(a, b)| a.to_bits() == b.to_bits())
    }
}

impl Car {
    pub fn bits_eq(&self, o: &Car) -> bool {
        let f = |a: f32, b: f32| a.to_bits() == b.to_bits();
        let oc = |a: &Option<Curve>, b: &Option<Curve>| match (a, b) {
            (None, None) => true,
            (Some(x), Some(y)) => x.bits_eq(y),
            _ => false,
        };
        self.ngears == o.ngears
            && f(self.r, o.r)
            && f(self.pi_f32, o.pi_f32)
            && f(self.redline, o.redline)
            && f(self.idle, o.idle)
            && f(self.engine_span, o.engine_span)
            && f(self.force_span, o.force_span)
            && f(self.rev_rate, o.rev_rate)
            && f(self.rev_limiter_time, o.rev_limiter_time)
            && f(self.cd_first, o.cd_first)
            && f(self.cd_other, o.cd_other)
            && f(self.peak_hp, o.peak_hp)
            && f(self.tplm, o.tplm)
            && f(self.dampening, o.dampening)
            && f(self.misfire, o.misfire)
            && f(self.limp, o.limp)
            && f(self.ft, o.ft)
            && f(self.hp2tq, o.hp2tq)
            && f(self.mph, o.mph)
            && f(self.dt, o.dt)
            && f(self.inv150, o.inv150)
            && f(self.efric_max, o.efric_max)
            && f(self.spin_max, o.spin_max)
            && f(self.eps_clutch, o.eps_clutch)
            && f(self.nos_gate, o.nos_gate)
            && self.input_phase == o.input_phase
            && f(self.quarter, o.quarter)
            && f(self.half, o.half)
            && f(self.mile, o.mile)
            && self.dt_d.to_bits() == o.dt_d.to_bits()
            && self.torque.bits_eq(&o.torque)
            && oc(&self.spin, &o.spin)
            && f(self.spin_min, o.spin_min)
            && f(self.spin_span, o.spin_span)
            && oc(&self.grip, &o.grip)
            && f(self.grip_lo, o.grip_lo)
            && f(self.grip_span, o.grip_span)
            && f(
                self.mult_after_launch_hold_offset,
                o.mult_after_launch_hold_offset,
            )
            && self.shift_guard == o.shift_guard
            && self.goal_sm == o.goal_sm
            && match (&self.weather, &o.weather) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    f(a.dur, b.dur)
                        && f(a.m_init, b.m_init)
                        && f(a.m_pers, b.m_pers)
                        && f(a.launch_div, b.launch_div)
                }
                _ => false,
            }
    }
}

impl Tune {
    pub fn bits_eq(&self, o: &Tune) -> bool {
        let f = |a: f32, b: f32| a.to_bits() == b.to_bits();
        self.combined
            .iter()
            .zip(&o.combined)
            .all(|(a, b)| f(*a, *b))
            && f(self.first_gear_max_mph, o.first_gear_max_mph)
            && f(self.mass_normal, o.mass_normal)
            && f(self.k_drag, o.k_drag)
            && f(self.rolling, o.rolling)
            && f(self.grip_n, o.grip_n)
            && f(self.grip_nos, o.grip_nos)
            && f(self.nos_start, o.nos_start)
            && f(self.nos_hp, o.nos_hp)
            && f(self.mass_nos, o.mass_nos)
    }
}

impl Pre {
    pub fn bits_eq(&self, o: &Pre) -> bool {
        self.rpm.to_bits() == o.rpm.to_bits()
            && self.rev_timer.to_bits() == o.rev_timer.to_bits()
            && self.launched == o.launched
            && self.engaged == o.engaged
            && self.held.to_bits() == o.held.to_bits()
            && self.launch_frame == o.launch_frame
    }
}
