//! Pre-race (grid) neutral physics: a port of `prerace_physics.step_prerace_physics`, and the
//! candidate enumeration of `pipeline.launch_polish_4seg`.
//!
//! Every Python `f32(...)` rounding is a binary32 operation here. The Python code rounds a double
//! operation on binary32 operands to binary32; for + - * / that equals the binary32 operation,
//! because double has more than 2 * 24 + 2 bits. Comparisons and clamps keep the Python operand
//! order, so NaN and signed-zero behavior match too.

use std::collections::HashSet;

/// Car constants of the pre-race step (each already rounded to binary32 by the caller).
#[derive(Clone, Copy, Debug)]
pub struct PreCar {
    pub idle: f32,
    pub redline: f32,
    pub rev_rate: f32,
    pub rev_limiter_time: f32,
    pub dt: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct PreState {
    pub throttle: f32,
    pub target_rpm: f32,
    pub current_rpm: f32,
    pub last_rpm: f32,
    pub gauge_rpm: f32,
    pub rev_limiter_timer: f32,
    pub has_launched: bool,
    pub has_engaged_clutch_before_launch: bool,
    pub time_engaged_clutch_before_launch: f32,
    pub clutch_launch_boost_applied: bool,
    pub has_disengaged_clutch: bool,
    pub has_engaged_clutch: bool,
    pub clutch_engaged_time: f32,
    pub race_frame_num: u32,
    pub gear: i32,
    pub clutch: f32,
    pub milestone_timer: f32,
    pub engine_force: f32,
    pub wheelspin: f32,
}

#[inline(always)]
fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    // Python: lo if v < lo else hi if v > hi else v
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

impl PreState {
    /// State written by Engine/GearBox/CarPhysics ResetPhysics.
    pub fn from_reset(car: &PreCar) -> PreState {
        PreState {
            throttle: 0.0,
            target_rpm: car.idle,
            current_rpm: car.idle,
            last_rpm: car.idle,
            gauge_rpm: car.idle,
            rev_limiter_timer: -1.0,
            has_launched: false,
            has_engaged_clutch_before_launch: false,
            time_engaged_clutch_before_launch: 0.0,
            clutch_launch_boost_applied: false,
            has_disengaged_clutch: false,
            has_engaged_clutch: false,
            clutch_engaged_time: 0.0,
            race_frame_num: 0,
            gear: 0,
            clutch: 0.0,
            milestone_timer: 0.0,
            engine_force: 0.0,
            wheelspin: 0.0,
        }
    }

    #[inline(always)]
    fn trigger_neutral_rev_limiter(&mut self, car: &PreCar) {
        if self.gear == 0 && self.current_rpm >= car.redline && self.rev_limiter_timer < 0.0 {
            self.rev_limiter_timer = car.rev_limiter_time * 0.25f32;
        }
    }

    /// One countdown/grid frame under AbleToStart == false (`step_prerace_physics`).
    pub fn step(
        &mut self,
        car: &PreCar,
        throttle: f32,
        clutch_release: bool,
        clutch_engage: bool,
        clutch_enabled: bool,
    ) {
        let dt = car.dt;
        self.throttle = throttle;
        if clutch_release {
            self.has_disengaged_clutch = true;
        }
        if clutch_engage && self.has_disengaged_clutch && !self.has_engaged_clutch {
            self.has_engaged_clutch = true;
        }
        self.last_rpm = self.current_rpm;
        if self.rev_limiter_timer > 0.0 && self.gear == 0 {
            self.throttle = 0.0;
        }
        self.throttle = clamp(self.throttle, 0.0, 1.0);
        self.rev_limiter_timer -= dt;
        let target_raw = car.redline * self.throttle;
        self.target_rpm = clamp(target_raw, car.idle, car.redline);
        self.trigger_neutral_rev_limiter(car);
        self.engine_force = 0.0;
        if self.target_rpm > self.current_rpm {
            let rise = (car.rev_rate * 1.5f32) * dt;
            self.current_rpm += rise;
        } else {
            let span = car.redline - car.idle;
            let mut norm = if span != 0.0 {
                (self.current_rpm - car.idle) / span
            } else {
                0.0
            };
            norm = clamp(norm, 0.6f32, 1.0);
            let decay = ((norm * car.rev_rate) * norm) * dt;
            self.current_rpm -= decay;
        }
        self.current_rpm = clamp(self.current_rpm, car.idle, car.redline);
        self.gauge_rpm = self.current_rpm;
        if self.has_engaged_clutch && self.milestone_timer == 0.0 {
            if self.has_engaged_clutch_before_launch {
                self.time_engaged_clutch_before_launch += dt;
            } else {
                self.has_engaged_clutch_before_launch = true;
                self.clutch_launch_boost_applied = true;
            }
        }
        self.trigger_neutral_rev_limiter(car);
        self.wheelspin = 0.0;
        self.gear = 0;
        self.clutch = 0.0;
        self.milestone_timer = 0.0;
        if clutch_enabled && self.has_engaged_clutch {
            self.clutch_engaged_time -= dt;
        }
        self.race_frame_num = self.race_frame_num.wrapping_add(1);
    }

    /// `native_bridge.pre_tuple`: (rpm, limiter timer, launched, clutch engaged before launch,
    /// held time = f32(max(0.0, time))).
    pub fn pre_tuple(&self) -> PreTuple {
        let t = self.time_engaged_clutch_before_launch;
        // Python max(0.0, t): t only when t > 0.0 (0.0 for -0.0, 0.0 and NaN)
        let held = if t > 0.0 { t } else { 0.0 };
        (
            self.current_rpm,
            self.rev_limiter_timer,
            self.has_launched,
            self.has_engaged_clutch_before_launch,
            held,
        )
    }
}

/// Dedup key of a green state: Python float equality on (rpm, limiter timer) (-0.0 == 0.0).
#[inline(always)]
fn key(s: &PreState) -> (u32, u32) {
    let z = |x: f32| if x == 0.0 { 0u32 } else { x.to_bits() };
    (z(s.current_rpm), z(s.rev_limiter_timer))
}

/// Candidate green states of `launch_polish_4seg`, deduplicated on (rpm, limiter timer), in
/// the Python enumeration order: (pre tuple, (ph, r, k, m, p)).
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn polish_4seg(
    car: &PreCar,
    start: i64,
    per: i64,
    r_lo: i64,
    r_hi: i64,
    k_hi: i64,
    extra: i64,
    launch_frame: i64,
    grid: Option<i32>,
) -> Vec<(PreTuple, [i64; 5])> {
    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    let mut out = Vec::new();
    for ph in 0..per {
        let mut base = PreState::from_reset(car);
        for _ in 0..(start + ph) {
            base.step(car, 1.0, false, false, false);
        }
        for r in r_lo..r_hi {
            let mut s_r = base;
            for _ in 0..r {
                s_r.step(car, 0.0, false, false, false);
            }
            let mut s_k = s_r;
            for k in 1..k_hi {
                s_k.step(car, 1.0, false, false, false);
                let mut s_m = s_k;
                for m in 0..(extra + 1) {
                    if m > 0 {
                        s_m.step(car, 0.0, false, false, false);
                    }
                    let mut s_p = s_m;
                    let np = if m > 0 { extra + 1 } else { 1 };
                    for p in 0..np {
                        if p > 0 {
                            s_p.step(car, 1.0, false, false, false);
                        }
                        let mut prog = [ph, r, k, m, p];
                        if !grid_program(&mut prog, start, per, launch_frame, grid) {
                            continue;
                        }
                        if seen.insert(key(&s_p)) {
                            out.push((s_p.pre_tuple(), prog));
                        }
                    }
                }
            }
        }
    }
    out
}

/// The green state as the race model takes it (`PreState::pre_tuple`): RPM, rev-limiter timer,
/// launched, clutch engaged, throttle held.
pub type PreTuple = (f32, f32, bool, bool, f32);

/// Dedup key of a whole pre tuple: Python tuple equality (floats by ==, so -0.0 == 0.0).
type TupleKey = (u32, u32, bool, bool, u32);

#[inline(always)]
fn tuple_key(t: &PreTuple) -> TupleKey {
    let z = |x: f32| if x == 0.0 { 0u32 } else { x.to_bits() };
    (z(t.0), z(t.1), t.2, t.3, z(t.4))
}

/// `launch_search.launch_table`: the unique green states (pre tuples) of every launch program
/// (hold full throttle, release at cycle_start + phase for `release` ticks, press again for
/// `reapply` ticks), first program wins, in the Python enumeration order.
#[allow(clippy::type_complexity)]
pub fn launch_table(
    car: &PreCar,
    cycle_start: i64,
    period: i64,
    rmax: i64,
    kmax: i64,
    grid: Option<i32>,
) -> Vec<(PreTuple, [i64; 3])> {
    let mut seen: HashSet<TupleKey> = HashSet::new();
    let mut out = Vec::new();
    for ph in 0..period {
        let rel = cycle_start + ph;
        let mut st = PreState::from_reset(car);
        for _ in 0..rel {
            st.step(car, 1.0, false, false, false); // throttle held from frame 0
        }
        for r in 1..=rmax {
            st.step(car, 0.0, false, false, false); // released from frame rel
            let mut st2 = st;
            for k in 1..=kmax {
                st2.step(car, 1.0, false, false, false); // pressed again from frame rel + r
                let t = st2.pre_tuple();
                let mut prog = [ph, r, k];
                if !grid_program(&mut prog, cycle_start, period, 0, grid) {
                    continue;
                }
                if seen.insert(tuple_key(&t)) {
                    out.push((t, prog));
                }
            }
        }
    }
    out
}

/// One human launch program (2026-10-16) and the green state it reaches.
#[derive(Clone, Debug)]
pub struct LaunchCandidate {
    pub pre: PreTuple,
    /// `[phase, release, reapply]` or `[phase, release, reapply, release2, reapply2]` (the
    /// launch program form): phase < 0 presses from idle
    pub program: Vec<i64>,
    /// the engine reaches the redline (the limiter) on the way
    pub reaches_redline: bool,
}

/// `LaunchCandidate::rank`: throttle actions, first release to green, redline needed, last press.
pub type LaunchRank = (u8, i64, bool, i64, Vec<i64>);

impl LaunchCandidate {
    /// Order of preference between programs that give the same race: fewer throttle actions
    /// first, then the latest first release (throttle held as long as possible, the engine left
    /// to rev down into the launch RPM), then a path that never needs the redline (straight up
    /// from idle), then the shortest last press before green, then the program itself.
    /// `launch_frame`: the launch the program is used with (`kernel::split_launch`); a manual
    /// launch after green may need a press on green (`post_green_actions`).
    pub fn rank(&self, launch_frame: i64) -> LaunchRank {
        let p = &self.program;
        let actions = 1
            + p[1..].iter().filter(|&&n| n > 0).count() as u8
            + post_green_actions(launch_frame, launch_ends_pressed(p));
        let release_to_green = if p[1] > 0 { p[1..].iter().sum() } else { 0 };
        let last = p[1..].iter().rev().find(|&&n| n > 0).copied().unwrap_or(0);
        (
            actions,
            release_to_green,
            self.reaches_redline,
            last,
            p.clone(),
        )
    }
}

/// Every launch program from idle with up to five throttle segments whose green RPM lies in
/// `rpm` (2026-10-16), one per green state (the most preferred, `LaunchCandidate::rank`), sorted
/// by preference: press the throttle for `a` frames (1 to one full limiter cycle past
/// `cycle_start`; fewer than `cycle_start` never needs the limiter cycle), then hold it through
/// green, or release it for `r` (1..=rmax) frames and press it again for `k` (0..=kmax) frames,
/// and optionally release it once more for `m` and press for `p` (0..=extra) frames.  A program
/// that ends released counts a press on green where the button still matters there
/// (`post_green_actions`).
#[allow(clippy::too_many_arguments)]
pub fn launch_candidates(
    car: &PreCar,
    cycle_start: i64,
    period: i64,
    rmax: i64,
    kmax: i64,
    extra: i64,
    rpm: std::ops::RangeInclusive<f32>,
    launch_frame: i64,
    grid: Option<i32>,
) -> Vec<LaunchCandidate> {
    // the most preferred candidate per green state, with its rank
    let mut best: std::collections::HashMap<TupleKey, (LaunchRank, LaunchCandidate)> =
        std::collections::HashMap::new();
    // (the program is allocated only for a state inside the window)
    let mut offer = |st: &PreState, program: &[i64], hit: bool| {
        if !rpm.contains(&st.current_rpm) {
            return;
        }
        let mut program = program.to_vec();
        if !grid_program(&mut program, cycle_start, period, launch_frame, grid) {
            return;
        }
        let c = LaunchCandidate {
            pre: st.pre_tuple(),
            program,
            reaches_redline: hit,
        };
        let rank = c.rank(launch_frame);
        match best.entry(tuple_key(&c.pre)) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                if rank < e.get().0 {
                    e.insert((rank, c));
                }
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert((rank, c));
            }
        }
    };
    // Branch pruning (2026-10-17): only green states inside `rpm` are kept, so a branch whose
    // states provably all lie outside it is not stepped.  Bounds (from `step`, each with a margin
    // far above any float32 rounding): a pressed frame raises the RPM by at most `rise`
    // (rev_rate * 1.5 * dt, capped at the redline), a released frame lowers it by at most `fall`
    // (rev_rate * dt, floored at idle).  Pressing only lowers the RPM while the limiter cuts:
    // with no cut running it climbs to the redline and, after a new cut, falls from there.
    // Identical result to the full enumeration (tests).
    let (lo, hi) = (*rpm.start() as f64, *rpm.end() as f64);
    let rise = ((car.rev_rate * 1.5f32) * car.dt) as f64 * 1.001;
    let fall = (car.rev_rate * car.dt) as f64 * 1.001;
    let (idle, red) = (car.idle as f64, car.redline as f64);
    const SLACK: f64 = 2.0;
    let e = extra as f64;
    // highest RPM within `n` frames from `x`
    let up = |x: f32, n: i64| (x as f64 + n as f64 * rise).min(red) + SLACK;
    // lowest RPM over `n` pressed frames from `s`
    let low_press = |s: &PreState, n: i64| {
        let x = s.current_rpm as f64;
        let l = if s.rev_limiter_timer > 0.0 {
            x - n as f64 * fall
        } else {
            x.min(red - n as f64 * fall)
        };
        l.max(idle) - SLACK
    };
    // lowest RPM of the states after a state at `x` (cut running: `cut`): up to `extra` releases,
    // then up to `extra` presses
    let low_desc = |x: f64, cut: bool| {
        let l = if cut {
            x - 2.0 * e * fall
        } else {
            (x - e * fall).min(red - 2.0 * e * fall)
        };
        l.max(idle) - SLACK
    };
    let mut st = PreState::from_reset(car);
    let mut hit = false;
    for a in 1..(cycle_start + period) {
        st.step(car, 1.0, false, false, false);
        hit |= st.current_rpm >= car.redline;
        let ph = a - cycle_start;
        offer(&st, &[ph, 0, 0], hit);
        let mut s_r = st;
        for r in 1..=rmax {
            s_r.step(car, 0.0, false, false, false);
            offer(&s_r, &[ph, r, 0], hit);
            // releasing longer only lowers the RPM: once even every later press cannot reach
            // the window, no later release can
            if up(s_r.current_rpm, kmax + extra) < lo {
                break;
            }
            // every state below this release lies above the window
            let low_k = low_press(&s_r, kmax);
            if low_k > hi && low_desc(low_k, s_r.rev_limiter_timer > 0.0) > hi {
                continue;
            }
            let mut s_k = s_r;
            let mut hit_k = hit;
            for k in 1..=kmax {
                s_k.step(car, 1.0, false, false, false);
                hit_k |= s_k.current_rpm >= car.redline;
                offer(&s_k, &[ph, r, k], hit_k);
                let cut = s_k.rev_limiter_timer > 0.0;
                // the states below this press, and below every longer press, lie above the window
                let low_k = low_press(&s_k, kmax - k);
                if low_k > hi && low_desc(low_k, cut) > hi {
                    break;
                }
                if low_desc(s_k.current_rpm as f64, cut) > hi || up(s_k.current_rpm, extra) < lo {
                    continue;
                }
                let mut s_m = s_k;
                for m in 1..=extra {
                    s_m.step(car, 0.0, false, false, false);
                    offer(&s_m, &[ph, r, k, m, 0], hit_k);
                    if up(s_m.current_rpm, extra) < lo {
                        break;
                    }
                    // pressing again from above the window stays above it
                    if low_press(&s_m, extra) > hi {
                        continue;
                    }
                    let mut s_p = s_m;
                    let mut hit_p = hit_k;
                    for p in 1..=extra {
                        s_p.step(car, 1.0, false, false, false);
                        hit_p |= s_p.current_rpm >= car.redline;
                        offer(&s_p, &[ph, r, k, m, p], hit_p);
                        if low_press(&s_p, extra - p) > hi {
                            break;
                        }
                    }
                }
            }
        }
    }
    let mut out: Vec<(LaunchRank, LaunchCandidate)> = best.into_values().collect();
    out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    out.into_iter().map(|(_, c)| c).collect()
}

/// Throttle presses after green (2026-10-17): with first gear on green none (the game holds the
/// throttle itself from then on); a manual launch on frame 1 revs in neutral on frames 0 and 1,
/// which the race model takes as held, so a countdown that ends released needs a press on green.
pub fn post_green_actions(launch_frame: i64, ends_pressed: bool) -> u8 {
    u8::from(green_throttle_matters(launch_frame) && !ends_pressed)
}

/// Whether the throttle button is read on the green frame: only before a manual launch on frame 1
/// (the car is still in neutral); once first gear is in, the game holds the throttle itself.
pub fn green_throttle_matters(launch_frame: i64) -> bool {
    launch_frame > 0
}

/// 30 FPS input grid of a launch program (2026-10-30, `kernel::car_grid`): the game polls
/// the buttons once per rendered frame, so a throttle change takes effect on a physics frame of
/// the grid only, counted from green (race frame f with f = phase mod 2; a countdown frame d
/// before green is race frame -d).  `first` is the length of the first press, `rest` the later
/// segments (release, press, ...).  Returns (every change after the first press on the grid, the
/// first press on the grid, the program ends pressed).
fn grid_changes(first: i64, rest: &[i64], phase: i64) -> (bool, bool, bool) {
    let total = first + rest.iter().sum::<i64>();
    let on = |d: i64| (d - phase).rem_euclid(2) == 0;
    let mut pos = first;
    let mut pressed = true;
    let mut inner = true;
    for (i, &n) in rest.iter().enumerate() {
        if n > 0 {
            let level = i % 2 == 1; // rest[0] releases
            if level != pressed {
                inner &= on(total - pos);
                pressed = level;
            }
            pos += n;
        }
    }
    (inner, on(total), pressed)
}

/// A program of the optimizer's enumeration (`program[0]`: the plain phase) made legal on the
/// 30 FPS input grid `grid` (`kernel::car_grid`), or false when no equivalent program is: a first press
/// held into the limiter cycle may start one cycle earlier (same green state) when the cycle has
/// an odd length; before a manual launch a program that ends released needs a press on green
/// (`post_green_actions`), on the grid only with phase 0.  Always true at 60 FPS (`grid` None).
pub fn grid_program(
    program: &mut [i64],
    cycle_start: i64,
    period: i64,
    launch_frame: i64,
    grid: Option<i32>,
) -> bool {
    let Some(phase) = grid else {
        return true;
    };
    let phase = phase as i64;
    let (inner, first_ok, ends_pressed) =
        grid_changes(cycle_start + program[0], &program[1..], phase);
    if !inner || (green_throttle_matters(launch_frame) && !ends_pressed && phase != 0) {
        return false;
    }
    if first_ok {
        return true;
    }
    if program[0] >= 0 && period % 2 == 1 {
        program[0] += period;
        return true;
    }
    false
}

/// Manual launch frames (2026-10-08, corrected 2026-10-09).  0: the clutch let in on the last
/// countdown frame (`UpdateCarRevving` passes the clutch to the car during the countdown): first
/// gear on the green frame, no boost (race timer 0), and no clutch-held time before green, so the
/// launch RPM is untouched — the automatic launch.  1: the clutch let in on the first frame after
/// green, the earliest frame of the launch boost window; first gear follows on frame 2.  Later
/// frames of the window only add delay before the same boost; a let-in on the green frame itself
/// gets no boost and first gear one frame later than 0.
///
/// Manual launch frames (`kernel::split_launch`) a launch program may carry: 0 and 1 at 60 FPS;
/// on the 30 FPS grid (2026-10-30) the launch button let in is read on grid frames only: phase 1
/// keeps 0 (let in on frame -1) and 1, phase 0 has 2 (let in on frame 2, the boost on 2 and first
/// gear on 3).  An automatic launch (no button) is always 0.
pub fn launch_frames(manual: bool, grid: Option<i32>) -> &'static [i64] {
    match (manual, grid) {
        (false, _) => &[0],
        (true, None | Some(1)) => &[0, 1],
        (true, Some(_)) => &[EARLY_LET_IN, 2],
    }
}

/// Launch frame code of a manual launch let in on frame -2 (30 FPS phase 0, 2026-10-30): the
/// launch button read before frame -4 presses the clutch, the read before -2 lets it in on -2,
/// and the car launches on green with first gear on frame 0 and no boost, like launch frame 0.
/// The clutch is then engaged before launch and held for frame -1 (`PreState::step`), which
/// lowers the launch RPM by that held time (`kernel::step` on launch).  The race model takes it
/// as launch frame 0 with that green state (`launch_pre`).
pub const EARLY_LET_IN: i64 = -1;

/// The green state and the race model's launch frame (`Pre::launch_frame`) of a launch program
/// with launch frame `lk` whose throttle program reaches `pre` (clutch never touched): only
/// `EARLY_LET_IN` changes the state (clutch engaged on -2, held `dt` through -1) and launches on
/// green.  Exactly what `PreState::step` gives with the clutch flags on frames -4 to -1 (tests).
pub fn launch_pre(pre: PreTuple, lk: i64, dt: f32) -> (PreTuple, i64) {
    if lk == EARLY_LET_IN {
        let (rpm, timer, launched, _, _) = pre;
        ((rpm, timer, launched, true, dt), 0)
    } else {
        (pre, lk)
    }
}

/// Legality of a launch program (2026-10-16), shared by the optimizer and the tweak view:
/// `[phase, release, reapply]` or `[phase, release, reapply, release2, reapply2]`, the first entry
/// carrying the manual launch frame (`kernel::split_launch`, 0 or 1).  The first throttle segment
/// lasts `cycle_start + phase` >= 1 frames, the others 0..=1800.  Before a manual launch on frame 1
/// the race model reads the throttle as held on the neutral frames: a program that ends released
/// is pressed again on the green frame there (`post_green_actions`; the report lists that press).  The launch button and the throttle are
/// separate inputs the game polls together once per rendered frame, so the order of the last
/// throttle action and the launch press is free.
pub fn launch_program_error(launch: &[i64], cycle_start: i64, grid: Option<i32>) -> Option<String> {
    if launch.len() != 3 && launch.len() != 5 {
        return Some("launch requires three or five segments".into());
    }
    let (lk, phase) = crate::kernel::split_launch(launch[0]);
    match grid {
        None if !(0..=1).contains(&lk) => {
            return Some(
                "the launch frame must be 0 (first gear on green) or 1 (manual launch)".into(),
            );
        }
        Some(_) if !launch_frames(crate::kernel::manual_launch(), grid).contains(&lk) => {
            return Some(format!(
                "at 30 FPS with input phase {} the launch frame must be one of {:?}",
                grid.unwrap(),
                launch_frames(crate::kernel::manual_launch(), grid)
            ));
        }
        _ => {}
    }
    if cycle_start + phase < 1 {
        return Some(format!(
            "the first throttle press needs at least one frame (phase >= {})",
            1 - cycle_start
        ));
    }
    if launch[1..].iter().any(|&x| !(0..=1800).contains(&x)) {
        return Some("launch segments must be 0..1800 frames".into());
    }
    if let Some(p) = grid {
        let (inner, first_ok, ends_pressed) =
            grid_changes(cycle_start + phase, &launch[1..], p as i64);
        if !inner || !first_ok {
            return Some(format!(
                "at 30 FPS with input phase {p} every throttle change must lie an {} number of \
                 frames before green",
                if p == 0 { "even" } else { "odd" }
            ));
        }
        if green_throttle_matters(lk) && !ends_pressed && p != 0 {
            return Some(
                "at 30 FPS with input phase 1 a manual launch needs the throttle pressed at green"
                    .into(),
            );
        }
    }
    None
}

/// Whether the countdown part of a launch program ends with the throttle pressed (segments
/// alternate press / release from the first press).
pub fn launch_ends_pressed(launch: &[i64]) -> bool {
    launch
        .iter()
        .enumerate()
        .rev()
        .find(|&(i, &n)| i == 0 || n > 0)
        .is_some_and(|(i, _)| i % 2 == 0)
}

/// The `LaunchCandidate` of a launch program without a manual launch frame (None if illegal).
pub fn launch_candidate(
    car: &PreCar,
    cycle_start: i64,
    program: &[i64],
    grid: Option<i32>,
) -> Option<LaunchCandidate> {
    if launch_program_error(program, cycle_start, grid).is_some()
        || crate::kernel::split_launch(program[0]).0 != 0
    {
        return None;
    }
    let mut st = PreState::from_reset(car);
    let mut hit = false;
    for (i, &n) in program.iter().enumerate() {
        let (throttle, n) = if i == 0 {
            (1.0f32, cycle_start + n)
        } else {
            (if i % 2 == 0 { 1.0 } else { 0.0 }, n)
        };
        for _ in 0..n {
            st.step(car, throttle, false, false, false);
            hit |= st.current_rpm >= car.redline;
        }
    }
    Some(LaunchCandidate {
        pre: st.pre_tuple(),
        program: program.to_vec(),
        reaches_redline: hit,
    })
}

#[cfg(test)]
mod launch_program_tests {
    use super::*;

    /// `launch_pre` for the early let-in equals the countdown stepped with the clutch pressed on
    /// frames -4, -3 and let in on -2, -1 (the throttle program unchanged).
    #[test]
    fn early_let_in_matches_clutch_stepping() {
        let car = PreCar {
            idle: 900.0,
            redline: 7200.0,
            rev_rate: 9000.0,
            rev_limiter_time: 0.4,
            dt: 1.0 / 60.0,
        };
        for (n, release, press) in [(50, 0, 0), (70, 12, 5), (30, 4, 0)] {
            let mut plain = PreState::from_reset(&car);
            let mut clutch = plain;
            let frames: Vec<f32> = (0..n)
                .map(|_| 1.0)
                .chain((0..release).map(|_| 0.0))
                .chain((0..press).map(|_| 1.0))
                .collect();
            let total = frames.len();
            for (i, &t) in frames.iter().enumerate() {
                plain.step(&car, t, false, false, false);
                let d = total - i; // frames before green
                clutch.step(&car, t, (3..=4).contains(&d), d <= 2, false);
            }
            let (pre, lf) = launch_pre(plain.pre_tuple(), EARLY_LET_IN, car.dt);
            assert_eq!(lf, 0);
            let c = clutch.pre_tuple();
            assert_eq!(
                (
                    pre.0.to_bits(),
                    pre.1.to_bits(),
                    pre.2,
                    pre.3,
                    pre.4.to_bits()
                ),
                (c.0.to_bits(), c.1.to_bits(), c.2, c.3, c.4.to_bits())
            );
        }
    }

    /// The enumeration before the 2026-10-17 branch pruning (equality reference).
    #[allow(clippy::too_many_arguments)]
    fn launch_candidates_reference(
        car: &PreCar,
        cycle_start: i64,
        period: i64,
        rmax: i64,
        kmax: i64,
        extra: i64,
        rpm: std::ops::RangeInclusive<f32>,
        launch_frame: i64,
    ) -> Vec<LaunchCandidate> {
        let mut best: std::collections::HashMap<(u32, u32, bool, bool, u32), LaunchCandidate> =
            std::collections::HashMap::new();
        let mut offer = |st: &PreState, program: Vec<i64>, hit: bool| {
            if !rpm.contains(&st.current_rpm) {
                return;
            }
            let c = LaunchCandidate {
                pre: st.pre_tuple(),
                program,
                reaches_redline: hit,
            };
            let key = tuple_key(&c.pre);
            match best.get(&key) {
                Some(old) if old.rank(launch_frame) <= c.rank(launch_frame) => {}
                _ => {
                    best.insert(key, c);
                }
            }
        };
        let mut st = PreState::from_reset(car);
        let mut hit = false;
        for a in 1..(cycle_start + period) {
            st.step(car, 1.0, false, false, false);
            hit |= st.current_rpm >= car.redline;
            let ph = a - cycle_start;
            offer(&st, vec![ph, 0, 0], hit);
            let mut s_r = st;
            for r in 1..=rmax {
                s_r.step(car, 0.0, false, false, false);
                offer(&s_r, vec![ph, r, 0], hit);
                let mut s_k = s_r;
                let mut hit_k = hit;
                for k in 1..=kmax {
                    s_k.step(car, 1.0, false, false, false);
                    hit_k |= s_k.current_rpm >= car.redline;
                    offer(&s_k, vec![ph, r, k], hit_k);
                    let mut s_m = s_k;
                    for m in 1..=extra {
                        s_m.step(car, 0.0, false, false, false);
                        offer(&s_m, vec![ph, r, k, m, 0], hit_k);
                        let mut s_p = s_m;
                        let mut hit_p = hit_k;
                        for p in 1..=extra {
                            s_p.step(car, 1.0, false, false, false);
                            hit_p |= s_p.current_rpm >= car.redline;
                            offer(&s_p, vec![ph, r, k, m, p], hit_p);
                        }
                    }
                }
            }
        }
        let mut out: Vec<LaunchCandidate> = best.into_values().collect();
        out.sort_by_key(|c| c.rank(launch_frame));
        out
    }

    fn car() -> PreCar {
        PreCar {
            idle: 1000.0,
            redline: 7000.0,
            rev_rate: 9000.0,
            rev_limiter_time: 0.4,
            dt: (1.0f64 / 60.0) as f32,
        }
    }

    fn same(a: &[LaunchCandidate], b: &[LaunchCandidate]) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| {
                tuple_key(&x.pre) == tuple_key(&y.pre)
                    && x.program == y.program
                    && x.reaches_redline == y.reaches_redline
            })
    }

    /// The pruned enumeration returns exactly the full enumeration's candidates (2026-10-17):
    /// cars from slow to fast revving, windows at idle, mid range, near and at the redline.
    #[test]
    fn pruned_candidates_equal_the_full_enumeration() {
        for (idle, red, rate, lim) in [
            (1000.0f32, 7000.0f32, 9000.0f32, 0.4f32),
            (950.0, 6500.0, 10150.0, 0.3),
            (1300.0, 11000.0, 7650.0, 0.5),
            (1000.0, 15000.0, 7150.0, 0.4),
        ] {
            let pc = PreCar {
                idle,
                redline: red,
                rev_rate: rate,
                rev_limiter_time: lim,
                dt: (1.0f64 / 60.0) as f32,
            };
            let start = ((red - idle) / (rate * 1.5 / 60.0)).ceil() as i64 + 2;
            let (per, rmax, kmax, extra) = (4, 60, 20, 6);
            for target in [
                idle + 3.0,
                idle + 400.0,
                (idle + red) / 2.0,
                red - 300.0,
                red - 1.0,
                red,
            ] {
                for lf in [0, 1] {
                    let w = target - 1.0..=target + 1.0;
                    let full = launch_candidates_reference(
                        &pc,
                        start,
                        per,
                        rmax,
                        kmax,
                        extra,
                        w.clone(),
                        lf,
                    );
                    let fast = launch_candidates(&pc, start, per, rmax, kmax, extra, w, lf, None);
                    assert!(same(&full, &fast), "car {red} target {target} launch {lf}");
                }
            }
        }
    }

    /// Real cars (checkout data), the optimizer's own bounds and windows around many RPMs.
    #[test]
    #[ignore]
    fn pruned_candidates_equal_the_full_enumeration_on_real_cars() {
        let root = crate::project_paths::discover().unwrap();
        let repo = crate::car_repository::CarDataRepository::new(
            root.join("data/out"),
            root.join("data/metadata"),
        )
        .unwrap();
        let idx: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("data/out/index.json")).unwrap())
                .unwrap();
        let mut cars: Vec<&String> = idx.as_object().unwrap().keys().collect();
        cars.sort();
        let (mut t_full, mut t_fast, mut n) = (0.0, 0.0, 0);
        for car in cars.iter().step_by(cars.len() / 10) {
            let Ok(ctx) = repo.search_context(
                car,
                0,
                402.336,
                None,
                None,
                false,
                true,
                None,
                crate::optimizer_context::TuneScope::from(true),
                None,
                None,
                1800,
                60.0,
                None,
            ) else {
                continue;
            };
            let rs = &ctx.optimizer.race_setup;
            let (start, per) = rs.launch_family();
            let (rmax, kmax) = rs.launch_bounds(240, 60);
            let pc = rs.pre_car;
            for frac in [0.05f32, 0.3, 0.55, 0.8, 0.97, 1.0] {
                let target = pc.idle + frac * (pc.redline - pc.idle);
                let w = target - 1.0..=target + 1.0;
                let t = std::time::Instant::now();
                let full =
                    launch_candidates_reference(&pc, start, per, rmax, kmax, 12, w.clone(), 0);
                t_full += t.elapsed().as_secs_f64();
                let t = std::time::Instant::now();
                let fast = launch_candidates(&pc, start, per, rmax, kmax, 12, w, 0, None);
                t_fast += t.elapsed().as_secs_f64();
                assert!(same(&full, &fast), "{car} at {target}");
                n += 1;
            }
        }
        println!("{n} windows identical; full {t_full:.2} s, pruned {t_fast:.2} s");
    }

    #[test]
    fn launch_codes_round_trip_with_idle_phases() {
        for k in 0..=1 {
            for phase in [-80, -1, 0, 3, 120] {
                let c = crate::kernel::join_launch(k, phase);
                assert_eq!(crate::kernel::split_launch(c), (k, phase));
            }
        }
        // programs written before 2026-10-16 (phase >= 0) decode as before
        assert_eq!(crate::kernel::split_launch(1004), (1, 4));
    }

    #[test]
    fn legality_requires_a_first_press_and_a_valid_launch_frame() {
        let start = 20;
        assert_eq!(launch_program_error(&[0, 30, 5], start, None), None);
        assert_eq!(launch_program_error(&[-12, 0, 0], start, None), None); // held from idle to green
        assert_eq!(launch_program_error(&[1000 - 5, 9, 2], start, None), None); // manual, from idle
        assert!(launch_program_error(&[-20, 3, 1], start, None).is_some()); // no first press
        // released before green: legal, pressed again on the green frame
        assert_eq!(launch_program_error(&[0, 30, 0], start, None), None);
        assert!(!launch_ends_pressed(&[0, 30, 0]));
        assert!(!launch_ends_pressed(&[0, 30, 5, 4, 0]));
        assert!(launch_ends_pressed(&[0, 30, 5, 0, 0]));
        assert!(launch_ends_pressed(&[-3, 0, 0]));
        assert!(launch_program_error(&[2000, 3, 1], start, None).is_some()); // launch frame 2
        // presses after green: only a launch on frame 1 that ends released needs one
        assert_eq!(post_green_actions(0, false), 0);
        assert_eq!(post_green_actions(1, true), 0);
        assert_eq!(post_green_actions(1, false), 1);
        assert!(launch_program_error(&[0, 3], start, None).is_some());
    }

    #[test]
    fn candidates_cover_the_limiter_table_and_prefer_simple_paths() {
        let pc = car();
        let (start, per, rmax, kmax) = (20, 4, 40, 12);
        let cands = launch_candidates(&pc, start, per, rmax, kmax, 0, 0.0..=f32::MAX, 0, None);
        // sorted by preference, one per green state
        assert!(cands.windows(2).all(|w| w[0].rank(0) <= w[1].rank(0)));
        let keys: HashSet<_> = cands.iter().map(|c| tuple_key(&c.pre)).collect();
        assert_eq!(keys.len(), cands.len());
        // every state of the limiter table is reachable (same state, maybe another program)
        for (t, _) in launch_table(&pc, start, per, rmax, kmax, None) {
            assert!(keys.contains(&tuple_key(&t)));
        }
        // each candidate's program reproduces its state
        for c in cands.iter().step_by(97) {
            let again = launch_candidate(&pc, start, &c.program, None).unwrap();
            assert_eq!(tuple_key(&again.pre), tuple_key(&c.pre));
            assert_eq!(again.reaches_redline, c.reaches_redline);
        }
        // the first candidates are single presses from idle that stay below the redline
        assert_eq!(cands[0].program[1], 0);
        assert!(!cands[0].reaches_redline);
        // five-action programs within an RPM window, each reproducing its state
        let target = cands[cands.len() / 2].pre.0;
        let near = launch_candidates(
            &pc,
            start,
            per,
            rmax,
            kmax,
            6,
            target - 2.0..=target + 2.0,
            0,
            None,
        );
        assert!(near.iter().any(|c| c.program.len() == 5));
        for c in &near {
            assert!((c.pre.0 - target).abs() <= 2.0);
            let again = launch_candidate(&pc, start, &c.program, None).unwrap();
            assert_eq!(tuple_key(&again.pre), tuple_key(&c.pre));
        }
    }
}
