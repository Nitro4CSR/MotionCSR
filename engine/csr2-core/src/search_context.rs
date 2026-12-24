//! Persistent optimizer/search ownership above `OptimizerContext`.
//!
//! This context is the migration bridge from Python `Scenario` into a wholly native optimizer.
//! It owns the goal policy, exact evaluation counter, the shared cross-stage `RaceStore`, and the
//! immutable launch table used by the production search pipeline.  Search stages therefore no
//! longer need Python to repack Engine/TuneSetup/axes/dyno metadata on every call.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::control_search::Control;
use crate::kernel::{Controls, Pre};
use crate::optimizer_context::{DynoRecord, GarageRating, OptimizerContext};
use crate::pipeline::{
    self, AdaptedResult, DynoSetup, FinalizePassResult, FixedRace, GlobalResult, RaceStore,
    Refine2FinishResult, Refine2RoundsResult,
};
use crate::sweep::{self, Mode};
use crate::tune_search::{Evaluator, Key, SeedResult};
use crate::tuneproof::{Bounder, LineCtx, Survivors};

const EVO_PROOF_BUDGET: usize = 50_000;
// 2026-09-29am: 8 -> 16 frames between cheap-bound checks in leaf races (fewer bound calls; sound
// either way, identical certified results on the 18-certificate benchmark).
const CERT_CHEAP_STRIDE: i32 = 16;
/// Keys of the screened wide ring that are settled (see `wide_neighbor_polish`).
const WIDE_K: usize = 4;
const STRONG_STRIDE: i32 = 0;
const FORCE_SAFETY: f64 = 1.0001;
const MASS_SAFETY: f64 = 0.9999;
const SPEED_REGION_SAFETY: f64 = 1.0001;
const RECT_FORCE_SAFETY: f64 = 1.0002;
const RECT_MIN_SAFETY: f64 = 0.9998;
const HP_TO_TORQUE: f64 = 5252.0;

#[derive(Debug, Clone)]
pub struct CertifiedTuneResult {
    pub value: f64,
    pub key: Key,
    pub seed_evals: usize,
    pub root_survivors: u64,
    pub exact_rows: usize,
}

#[derive(Debug, Clone)]
pub struct OptimizerRunResult {
    pub value: f64,
    pub key: Key,
    pub launch: Vec<i64>,
    pub control: Control,
    pub certified_under_final: bool,
    pub evals: usize,
    pub tune_stage_value: f64,
    pub finalize_iters: usize,
}

/// Exact warm-started build-screen result used by native build search.
#[derive(Debug, Clone)]
pub struct WarmScreenResult {
    pub value: f64,
    pub key: Key,
    pub launch: Vec<i64>,
    pub control: Control,
    pub evals: usize,
}

#[derive(Debug, Clone)]
struct NativeRunState {
    value: f64,
    key: Key,
    launch: Vec<i64>,
    control: Control,
}

/// Builds `RaceBound`s for the race caches of one context (2026-09-29an, ported 2026-09-30au): the certificate's rows
/// for exactly one tune key (same reference-axis construction as `proof_materials`), so the
/// bound's composed tune is the race's tune.
/// Most tunes raced exactly for the final-drive rows the line bound does not apply to
/// (`certified_tune`); beyond it the result carries no certificate.
const EXACT_REST_BUDGET: usize = 250_000;

struct BoundSource {
    optimizer: Arc<OptimizerContext>,
    metric: i32,
    distance: f64,
    max_time: f64,
    policy: Arc<crate::tuneproof::PrunePolicy>,
    /// control-free verdicts already computed: (box, value) -> slower?
    free_memo: Mutex<std::collections::HashMap<(Key, Key, u64), bool>>,
    /// frame maps of the schedule bound, per tune key, for every bound made here
    tied_cache: Arc<crate::tuneproof::TiedCache>,
}

impl crate::race_cache::BoundMaker for BoundSource {
    fn box_slower_than(&self, lo: Key, hi: Key, value: f64) -> bool {
        if !value.is_finite() {
            return false;
        }
        let memo_key = (lo, hi, value.to_bits());
        if let Some(&x) = self.free_memo.lock().unwrap().get(&memo_key) {
            return x;
        }
        // the green state and the controls of the line do not enter the control-free bound
        let verdict = (|| {
            let ctl = Controls::new(&[], None, 1).ok()?;
            let line = box_line(
                &self.optimizer,
                lo,
                hi,
                [0.0; 5],
                ctl,
                self.distance,
                self.max_time,
            )
            .ok()?;
            if line.goal_metric() != self.metric {
                return None;
            }
            let fb = crate::tuneproof::FreeBound::new(line).ok()?;
            Some(fb.exceeds(value))
        })()
        .unwrap_or(false);
        self.free_memo.lock().unwrap().insert(memo_key, verdict);
        verdict
    }

    fn make(
        &self,
        key: Key,
        pre_key: [f64; 5],
        ctl: &Controls,
    ) -> Option<crate::tuneproof::RaceBound> {
        let line = bound_line(
            &self.optimizer,
            key,
            pre_key,
            *ctl,
            self.distance,
            self.max_time,
        )
        .ok()?;
        if line.goal_metric() != self.metric {
            return None;
        }
        let mut b = crate::tuneproof::RaceBound::with_policy(line, self.policy.clone()).ok()?;
        // one car, distance and horizon per source: the tune key identifies the maps
        if key.iter().all(|&k| k < (1 << 21)) {
            let id = ((key[0] as u64) << 42) | ((key[1] as u64) << 21) | key[2] as u64;
            b.share_tied(self.tied_cache.clone(), id);
        }
        Some(b)
    }
}

fn bound_line(
    opt: &OptimizerContext,
    key: Key,
    pre: [f64; 5],
    ctl: Controls,
    distance: f64,
    max_time: f64,
) -> Result<LineCtx, String> {
    box_line(opt, key, key, pre, ctl, distance, max_time)
}

/// The certificate rows of the tune lattice box `lo..=hi` (2026-10-06; `bound_line` is the
/// one-tune case).  Rows are built per axis exactly as in `proof_materials`.
fn box_line(
    opt: &OptimizerContext,
    lo: Key,
    hi: Key,
    pre: [f64; 5],
    ctl: Controls,
    distance: f64,
    max_time: f64,
) -> Result<LineCtx, String> {
    let axes = &opt.axes;
    if axes.iter().any(Vec::is_empty) || (0..3).any(|a| lo[a] > hi[a] || hi[a] >= axes[a].len()) {
        return Err("tune key outside the axes".into());
    }
    let setup = &opt.race_setup.tune_setup;
    let car = &opt.race_setup.car;
    let build = &opt.actual.build;
    let torque_data = build
        .torque
        .as_ref()
        .ok_or_else(|| "no sampled torque curve".to_string())?;
    let torque_values = &torque_data.values;
    let g = build.gear_ratios.len();
    let (fd_ref, nr_ref, tp_ref) = (axes[0][0], axes[1][0], axes[2][0]);
    // FD rows (as proof_materials)
    let mut fd_rows = Vec::with_capacity(hi[0] - lo[0] + 1);
    for &fd in &axes[0][lo[0]..=hi[0]] {
        let c = setup.constants(fd, nr_ref, tp_ref)?;
        if c.len() != g + 9 {
            return Err("unexpected TuneSetup constants length".into());
        }
        let em = c[g + 1] as f32;
        let mut rollbase = em * 9.81f32;
        rollbase *= opt.actual.template.rolling_friction_coefficient as f32;
        let mut fd_row = c[..g].to_vec();
        fd_row.extend([c[g], em as f64, c[g + 2], rollbase as f64, em as f64]);
        fd_rows.push(fd_row);
    }
    // TP rows
    let w3 = opt.weights.get(2).copied().unwrap_or(0.0) as f32;
    let grip_curve_max = car.grip.as_ref().map_or(1.0f64, |gr| {
        gr.samples().iter().fold(1.0f64, |m, &x| m.max(x as f64))
    });
    let mut tp_rows = Vec::with_capacity(hi[2] - lo[2] + 1);
    for &tp in &axes[2][lo[2]..=hi[2]] {
        let c = setup.constants(fd_ref, nr_ref, tp)?;
        if c.len() != g + 9 {
            return Err("unexpected TuneSetup constants length".into());
        }
        let road = (tp as f32) - 0.5f32;
        let mut mult = (-10.0f32 * w3) + 1.0f32;
        mult = mult + mult;
        mult *= road;
        mult += 1.0f32;
        if mult < 0.001f32 {
            mult = 0.001f32;
        }
        tp_rows.push(vec![
            c[g + 4] as f32 as f64,
            c[g + 5] as f32 as f64,
            mult as f64,
        ]);
    }
    // NR rows
    let w5 = opt.weights.get(4).copied().unwrap_or(0.0) as f32;
    let mut nr_rows = Vec::with_capacity(hi[1] - lo[1] + 1);
    for &nr in &axes[1][lo[1]..=hi[1]] {
        let c = setup.constants(fd_ref, nr, tp_ref)?;
        if c.len() != g + 9 {
            return Err("unexpected TuneSetup constants length".into());
        }
        let r = nr as f32;
        let time_pct = (0.5f32 - r) * 100.0f32;
        let power_pct = -time_pct;
        let mut nitfac = w5 * (time_pct / 100.0f32);
        nitfac += 1.0f32;
        let tmax = combined_torque_upper(
            torque_values,
            torque_data.min_x,
            torque_data.max_x,
            build.nitrous_hp,
            power_pct,
        );
        nr_rows.push(vec![
            c[g + 6] as f32 as f64,
            c[g + 7] as f32 as f64,
            nitfac as f64,
            tmax,
        ]);
    }
    let plain_torque = combined_torque_upper(
        torque_values,
        torque_data.min_x,
        torque_data.max_x,
        build.nitrous_hp,
        0.0f32,
    );
    let p = pre_from_key(&pre)?;
    let gaxis = [
        car.grip_lo as f64,
        car.grip_span as f64,
        car.mult_after_launch_hold_offset as f64,
    ];
    LineCtx::new(
        car.clone(),
        gaxis,
        &fd_rows,
        &tp_rows,
        &nr_rows,
        [plain_torque, grip_curve_max],
        p,
        ctl,
        distance,
        max_time,
    )
}

struct ProofMaterials {
    bounder: Bounder,
    line: LineCtx,
}

#[inline]
fn min_value_key(best: (f64, Key), cand: (f64, Key)) -> (f64, Key) {
    if cand.0 < best.0 || (cand.0 == best.0 && cand.1 < best.1) {
        cand
    } else {
        best
    }
}

#[inline]
fn fd_clamped(fd: f64) -> f64 {
    if fd < 2.0 {
        2.0
    } else if fd > 5.0 {
        5.0
    } else {
        fd
    }
}

fn grid10(n: usize) -> Vec<usize> {
    if n == 0 {
        return Vec::new();
    }
    let mut out: Vec<usize> = (0..n).step_by(10).collect();
    if out.last().copied() != Some(n - 1) {
        out.push(n - 1);
    }
    out
}

fn combined_torque_upper(
    values: &[f32],
    idle: f32,
    redline: f32,
    nitrous_hp: f64,
    power_pct: f32,
) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let idle = (idle as f64).max(1.0);
    let redline = (redline as f64).max(idle);
    let hp = (nitrous_hp * (1.0 + (power_pct as f64) / 100.0)).max(0.0);
    let nos_c = hp * HP_TO_TORQUE;
    if values.len() == 1 {
        return values[0] as f64 + nos_c / idle;
    }
    let span = redline - idle;
    let denom = (values.len() - 1) as f64;
    let mut best = 0.0f64;
    for (i, &torque) in values.iter().enumerate() {
        let rpm = idle + span * ((i as f64) / denom);
        let v = torque as f64 + nos_c / rpm.max(1.0);
        if v > best {
            best = v;
        }
    }
    best
}

fn nos_window_seconds(mut left: f32, dt: f32) -> Result<f64, String> {
    let mut frames = 0usize;
    while left > 0.0 {
        left -= dt;
        frames += 1;
        if frames > 1_000_000 {
            return Err("runaway NOS pool".into());
        }
    }
    Ok((frames as f64) * (1.0f64 / 60.0f64))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoalPolicy {
    pub metric: i32,
    pub distance: f64,
    pub frame_count: i32,
    pub max_time: f64,
    pub distance_goal: bool,
}

fn valid_metric(metric: i32) -> bool {
    matches!(metric, 0 | 1 | 3 | 4 | 5 | 6)
}

fn pre_from_key(pre: &[f64; 5]) -> Result<Pre, String> {
    if pre.iter().any(|v| !v.is_finite()) {
        return Err("finite pre-race tuple required".into());
    }
    let code = pre[2] as i64;
    Ok(Pre {
        rpm: pre[0] as f32,
        rev_timer: pre[1] as f32,
        launched: code & 1 != 0,
        engaged: pre[3] != 0.0,
        held: pre[4] as f32,
        launch_frame: (code >> 1) as i32,
    })
}

fn controls_from_key(control: &Control, frame_count: i32) -> Result<Controls, String> {
    if control.is_empty() || control[..control.len() - 1].iter().any(Option::is_none) {
        return Err("controls require shifts and optional NOS slot".into());
    }
    let shifts: Vec<i32> = control[..control.len() - 1]
        .iter()
        .map(|x| x.unwrap())
        .collect();
    Controls::new(&shifts, control[control.len() - 1], frame_count)
}

/// Pre-race key of a launch program's green state `pre` with launch frame `lk`
/// (`prerace::launch_pre`; `dt` the pre-race frame time).
pub fn launch_key(pre: crate::prerace::PreTuple, lk: i64, dt: f32) -> [f64; 5] {
    let (pre, k) = crate::prerace::launch_pre(pre, lk, dt);
    with_launch_frame(pre_key(pre), k)
}

/// `key` with manual launch frame `k` (`kernel::LAUNCH_CODE`).
pub fn with_launch_frame(mut key: [f64; 5], k: i64) -> [f64; 5] {
    key[2] += 2.0 * k as f64;
    key
}

/// `SearchContext::humanize_launch`: races run per batch, and the RPM window around the
/// delivered green state searched for a launch with the same race (measured: equal races lie
/// within 0.25 RPM).
/// A launch search hit: the race value, the launch program and its green state.
pub type LaunchHit<P> = (f64, P, [f64; 5]);

pub const HUMANIZE_BATCH: usize = 512;
pub const HUMANIZE_RPM_WINDOW: f64 = 1.0;
/// Second release / press lengths of the five-action programs (as the four-segment polish).
pub const HUMANIZE_EXTRA: i64 = 12;

fn pre_key(p: (f32, f32, bool, bool, f32)) -> [f64; 5] {
    [
        p.0 as f64,
        p.1 as f64,
        if p.2 { 1.0 } else { 0.0 },
        if p.3 { 1.0 } else { 0.0 },
        p.4 as f64,
    ]
}

pub struct SearchContext {
    pub optimizer: Arc<OptimizerContext>,
    pub policy: GoalPolicy,
    store: Mutex<RaceStore>,
    evals: AtomicUsize,
    dyno: DynoSetup,
    launch_pres: Vec<[f64; 5]>,
    launch_programs: Vec<[i64; 3]>,
    launch_start: i64,
    launch_period: i64,
    launch_rmax: i64,
    launch_kmax: i64,
}

/// Speculative stage overlap (2026-09-30ao): only with at least four threads and two spare
/// threads per running outer task (CSR2_NO_SPEC=1 disables it).
fn speculate_here(threads: usize) -> bool {
    threads >= 4
        && crate::pool::speculation_enabled()
        && crate::pool::stage_overlap_enabled()
        && crate::pool::has_spare(threads)
}

impl SearchContext {
    pub fn new(
        optimizer: Arc<OptimizerContext>,
        metric: i32,
        distance: f64,
        frame_count: i32,
        max_time: f64,
    ) -> Result<Self, String> {
        if !valid_metric(metric) {
            return Err(format!("unsupported optimizer goal metric {metric}"));
        }
        if !distance.is_finite() || distance <= 0.0 {
            return Err("finite positive goal distance required".into());
        }
        if frame_count <= 0 {
            return Err("positive frame_count required".into());
        }
        if !max_time.is_finite() || max_time <= 0.0 {
            return Err("finite positive max_time required".into());
        }
        if !crate::kernel::State::frames_fit(&optimizer.race_setup.car, 0, max_time) {
            return Err("max_time too large for the frame counter".into());
        }

        let torque = optimizer.actual.build.torque.as_ref().ok_or_else(|| {
            format!(
                "{} has no sampled torque curve",
                optimizer.actual.template.crdb
            )
        })?;
        let initial =
            if optimizer.stock_shift_table.len() == optimizer.actual.build.gear_ratios.len() {
                Some(optimizer.stock_shift_table.clone())
            } else {
                None
            };
        let dyno = DynoSetup {
            fields: [
                torque.max_x as f64,
                torque.min_x as f64,
                optimizer.actual.build.physics_redline_rpm,
                0.0,
                optimizer.actual.template.wheel_radius,
            ],
            ratios: optimizer.actual.build.gear_ratios.clone(),
            torque: torque.values.iter().map(|&x| x as f64).collect(),
            initial,
            // The current recovered build contract has no authored debug shift table; Python's
            // `debugChangeGearAtMPH` is absent/empty on the complete 1,220-car corpus.
            authored: Vec::new(),
            launch_rpm: optimizer.actual.build.optimal_launch_rpm,
        };

        let (launch_start, launch_period) = optimizer.race_setup.launch_family();
        let (launch_rmax, launch_kmax) = optimizer.race_setup.launch_bounds(240, 60);
        let rows = optimizer.race_setup.launch_table(
            launch_start,
            launch_period,
            launch_rmax,
            launch_kmax,
        );
        let mut launch_pres = Vec::with_capacity(rows.len());
        let mut launch_programs = Vec::with_capacity(rows.len());
        // First gear on the green frame: the automatic launch, or a manual one with the clutch let
        // in on the last countdown frame (same race, see `prerace::launch_frames`).
        // Manual launch: every green state also with the clutch let in after green.  On the
        // 30 FPS input grid the launch frames depend on the input phase (`prerace::launch_frames`;
        // every table program ends pressed, so each is legal with each frame).
        let grid = crate::kernel::car_grid(&optimizer.race_setup.car);
        for &k in crate::prerace::launch_frames(crate::kernel::manual_launch(), grid) {
            for (p, prog) in &rows {
                launch_pres.push(launch_key(*p, k, optimizer.race_setup.pre_car.dt));
                let mut prog = *prog;
                prog[0] = crate::kernel::join_launch(k, prog[0]);
                launch_programs.push(prog);
            }
        }

        crate::kernel::set_guard_race(distance, max_time);
        // Shift margin: the car's shifts depend on the race, so the bounds built on a fixed
        // control automaton (mid-race abandonment, schedule proofs) do not apply.
        // Track conditions: the bounds are derived for the dry race; none are used.
        let bounds = if matches!(metric, 0 | 1)
            && crate::kernel::shift_guard() == 0
            && !crate::kernel::weather_active()
        {
            Some(Arc::new(BoundSource {
                optimizer: optimizer.clone(),
                metric,
                distance,
                max_time,
                policy: crate::tuneproof::PrunePolicy::shared(metric),
                free_memo: Default::default(),
                tied_cache: Arc::new(crate::tuneproof::TiedCache::new(
                    std::env::var("CSR2_TIED_CACHE")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(64),
                )),
            }) as Arc<dyn crate::race_cache::BoundMaker>)
        } else {
            None
        };
        Ok(Self {
            optimizer,
            policy: GoalPolicy {
                metric,
                distance,
                frame_count,
                max_time,
                distance_goal: matches!(metric, 0 | 1),
            },
            // 2026-09-30au: mid-race candidate abandonment for quarter/half-mile time goals.
            store: Mutex::new(RaceStore::with_bounds(bounds)),
            evals: AtomicUsize::new(0),
            dyno,
            launch_pres,
            launch_programs,
            launch_start,
            launch_period,
            launch_rmax,
            launch_kmax,
        })
    }

    pub fn evals(&self) -> usize {
        self.evals.load(Ordering::Relaxed)
    }

    pub fn set_evals(&self, value: usize) {
        self.evals.store(value, Ordering::Relaxed);
    }

    pub fn add_evals(&self, count: usize) {
        self.evals.fetch_add(count, Ordering::Relaxed);
    }

    /// `nfd`: the proof covers the first `nfd` final-drive rows of the lattice (row indices are
    /// those of the full axis).
    fn proof_materials(
        &self,
        pre: [f64; 5],
        control: &Control,
        nfd: usize,
    ) -> Result<ProofMaterials, String> {
        let axes = &self.optimizer.axes;
        if axes.iter().any(Vec::is_empty) {
            return Err("all tune axes must be non-empty".into());
        }
        let setup = &self.optimizer.race_setup.tune_setup;
        let car = &self.optimizer.race_setup.car;
        let build = &self.optimizer.actual.build;
        let torque_data = build.torque.as_ref().ok_or_else(|| {
            format!(
                "{} has no sampled torque curve",
                self.optimizer.actual.template.crdb
            )
        })?;
        let torque_values = &torque_data.values;
        let g = build.gear_ratios.len();
        let fd_ref = axes[0][0];
        let nr_ref = axes[1][0];
        let tp_ref = axes[2][0];

        let mut fd_rows: Vec<Vec<f64>> = Vec::with_capacity(axes[0].len());
        let mut eff = Vec::with_capacity(axes[0].len());
        let mut active_base = Vec::with_capacity(axes[0].len());
        let mut fd_values = Vec::with_capacity(axes[0].len());
        for &fd in &axes[0][..nfd] {
            let c = setup.constants(fd, nr_ref, tp_ref)?;
            if c.len() != g + 9 {
                return Err("unexpected TuneSetup constants length".into());
            }
            let em = c[g + 1] as f32;
            let mut rollbase = em * 9.81f32;
            rollbase *= self.optimizer.actual.template.rolling_friction_coefficient as f32;
            // The recovered source contract has no consumableNitrousBodyFactor, so tuned mass
            // before the NR-dependent factor is exactly the FD effective mass.
            let tuned_mass = em;
            let mut row = c[..g].to_vec();
            row.extend([
                c[g],
                em as f64,
                c[g + 2],
                rollbase as f64,
                tuned_mass as f64,
            ]);
            fd_rows.push(row);
            eff.push(em as f64);
            active_base.push(tuned_mass as f64);
            fd_values.push(fd_clamped(fd));
        }

        let w3 = self.optimizer.weights.get(2).copied().unwrap_or(0.0) as f32;
        let mut tp_rows: Vec<Vec<f64>> = Vec::with_capacity(axes[2].len());
        let mut traction = Vec::with_capacity(axes[2].len());
        let grip_curve_max = car.grip.as_ref().map_or(1.0f64, |gr| {
            gr.samples().iter().fold(1.0f64, |m, &x| m.max(x as f64))
        });
        for &tp in &axes[2] {
            let c = setup.constants(fd_ref, nr_ref, tp)?;
            let grip_n = c[g + 4] as f32;
            let grip_nos = c[g + 5] as f32;
            let road = (tp as f32) - 0.5f32;
            let mut mult = (-10.0f32 * w3) + 1.0f32;
            mult = mult + mult;
            mult *= road;
            mult += 1.0f32;
            if mult < 0.001f32 {
                mult = 0.001f32;
            }
            tp_rows.push(vec![grip_n as f64, grip_nos as f64, mult as f64]);
            traction.push((grip_n as f64).max(grip_nos as f64) * grip_curve_max);
        }

        let w5 = self.optimizer.weights.get(4).copied().unwrap_or(0.0) as f32;
        let dt32 = (1.0f64 / 60.0f64) as f32;
        let mut nr_rows: Vec<Vec<f64>> = Vec::with_capacity(axes[1].len());
        let mut nr_factor = Vec::with_capacity(axes[1].len());
        let mut torque_nos = Vec::with_capacity(axes[1].len());
        let mut windows = Vec::with_capacity(axes[1].len());
        for &nr in &axes[1] {
            let c = setup.constants(fd_ref, nr, tp_ref)?;
            let r = nr as f32;
            let time_pct = (0.5f32 - r) * 100.0f32;
            let power_pct = -time_pct;
            let mut nitfac = w5 * (time_pct / 100.0f32);
            nitfac += 1.0f32;
            let tmax = combined_torque_upper(
                torque_values,
                torque_data.min_x,
                torque_data.max_x,
                build.nitrous_hp,
                power_pct,
            );
            let nos_start = c[g + 6] as f32;
            let nos_hp = c[g + 7] as f32;
            nr_rows.push(vec![nos_start as f64, nos_hp as f64, nitfac as f64, tmax]);
            nr_factor.push(nitfac as f64);
            torque_nos.push(tmax);
            windows.push(nos_window_seconds(nos_start, dt32)?);
        }

        let plain_torque = combined_torque_upper(
            torque_values,
            torque_data.min_x,
            torque_data.max_x,
            build.nitrous_hp,
            0.0f32,
        );
        let bounder = Bounder::new(
            &eff,
            &active_base,
            &fd_values,
            &nr_factor,
            &torque_nos,
            &windows,
            &traction,
            &build.gear_ratios,
            &[
                self.optimizer.actual.template.wheel_radius,
                build.tplm,
                build.physics_redline_rpm,
                1.0,
                plain_torque,
                1.0f64 / 60.0f64,
                FORCE_SAFETY,
                MASS_SAFETY,
                SPEED_REGION_SAFETY,
                RECT_FORCE_SAFETY,
                RECT_MIN_SAFETY,
            ],
        )?;
        let p = pre_from_key(&pre)?;
        let ctl = controls_from_key(control, self.policy.frame_count)?;
        let gaxis = [
            car.grip_lo as f64,
            car.grip_span as f64,
            car.mult_after_launch_hold_offset as f64,
        ];
        let gmax = grip_curve_max;
        let line = LineCtx::new(
            car.clone(),
            gaxis,
            &fd_rows,
            &tp_rows,
            &nr_rows,
            [plain_torque, gmax],
            p,
            ctl,
            self.policy.distance,
            self.policy.max_time,
        )?;
        Ok(ProofMaterials { bounder, line })
    }

    fn best_feasible_seed(
        &self,
        race: &mut FixedRace,
        evaluated: &mut Vec<(Key, f64)>,
    ) -> Result<Option<(f64, Key)>, String> {
        let mut best: Option<(f64, Key)> = None;
        for &(k, v) in evaluated.iter() {
            if self.tune_ok(race.values(k))? {
                best = Some(best.map_or((v, k), |b| min_value_key(b, (v, k))));
            }
        }
        if best.is_some() {
            return Ok(best);
        }
        let grids = [
            grid10(self.optimizer.axes[0].len()),
            grid10(self.optimizer.axes[1].len()),
            grid10(self.optimizer.axes[2].len()),
        ];
        for &fi in &grids[0] {
            for &ni in &grids[1] {
                for &ti in &grids[2] {
                    let k = [fi, ni, ti];
                    if !self.tune_ok(race.values(k))? {
                        continue;
                    }
                    // Preserve the historical accounting contract: Python best_feasible() adds
                    // these exact coarse-grid races to the seed dictionary after the seed-count
                    // increment, so they deliberately do not increment Scenario.evals.
                    let v = race.evaluate(k)?;
                    evaluated.push((k, v));
                    best = Some(best.map_or((v, k), |b| min_value_key(b, (v, k))));
                }
            }
        }
        Ok(best)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn certified_tune(
        &self,
        pre: [f64; 5],
        control: Control,
        incumbent: Option<f64>,
        threads: usize,
    ) -> Result<CertifiedTuneResult, String> {
        let race = self.race(pre, &control)?;
        let mut seed = pipeline::seed(race.clone(), 2, 10, 9)?;
        let seed_evals = seed.evaluated.len();
        self.add_evals(seed_evals);

        let filter = self.tune_filter_active();
        let mut best = (seed.value, seed.key);
        if filter {
            let mut coarse_race = race.clone();
            match self.best_feasible_seed(&mut coarse_race, &mut seed.evaluated)? {
                Some(v) => best = v,
                None => {
                    return Ok(CertifiedTuneResult {
                        value: f64::INFINITY,
                        key: [0, 0, 0],
                        seed_evals,
                        root_survivors: 0,
                        exact_rows: 0,
                    });
                }
            }
        }

        let volume = self.optimizer.axes.iter().map(Vec::len).product::<usize>();
        if !self.policy.distance_goal {
            // 2026-10-10: sprint and speed-trap goals: the lattice certificate (`tunecert`)
            return self.lattice_certificate(&race, filter, best, None, seed_evals, threads);
        }
        if volume <= seed.evaluated.len() {
            // the seed raced the whole lattice
            return Ok(CertifiedTuneResult {
                value: best.0,
                key: best.1,
                seed_evals,
                root_survivors: 0,
                exact_rows: 0,
            });
        }
        let nos = control.last().copied().flatten();
        if nos.is_none_or(|f| f <= 0)
            || control[..control.len() - 1].iter().any(|x| match x {
                Some(v) => *v <= 0,
                None => true,
            })
        {
            // 2026-10-10: the finish-time bounds need a nitrous input and positive input
            // frames; without them the lattice certificate proves the tune
            return self.lattice_certificate(&race, filter, best, None, seed_evals, threads);
        }
        let nos = nos.unwrap();
        let inc = incumbent.map_or(best.0, |v| best.0.min(v));
        let nn = self.optimizer.axes[1].len();
        let nt = self.optimizer.axes[2].len();
        let nfd_all = self.optimizer.axes[0].len();
        let mut nfd = nfd_all;
        // 2026-10-01ba: no valid bound for this car; 2026-10-10: the lattice certificate proves
        // the tune instead
        let unavailable =
            || self.lattice_certificate(&race, filter, best, None, seed_evals, threads);
        // manual launch (2026-10-08): the root box bound assumes the car in first gear from the
        // green frame on, without the clutch-launch boost, so it is not used; the line bounds
        // apply only after the launch and its boost (`bound_applies`), per NR row.
        let manual = pre[2] >= 2.0;
        let mut proof = match self.proof_materials(pre, &control, nfd_all) {
            Ok(p) => p,
            Err(e) if e.contains("monotonicity precondition") => {
                // 2026-10-07: the line bound needs a precondition per final-drive row, and some
                // cars fail it only on part of the axis (a very small effective mass at one end).
                // Certify the leading rows it holds on, and accept the certificate only if the
                // control-free box bound proves every remaining row strictly slower than the
                // incumbent, so no tune outside the certified rows can be the optimum.
                let (mut lo, mut hi) = (0usize, nfd_all);
                let mut part: Option<ProofMaterials> = None;
                while hi - lo > 1 {
                    let mid = (lo + hi) / 2;
                    match self.proof_materials(pre, &control, mid) {
                        Ok(p) => {
                            lo = mid;
                            part = Some(p);
                        }
                        Err(e) if e.contains("monotonicity precondition") => hi = mid,
                        Err(e) => return Err(e),
                    }
                }
                // every tune of the remaining rows is raced exactly instead (a few rows)
                let rest = (nfd_all - lo) * nn * nt;
                match part {
                    Some(p) if rest <= EXACT_REST_BUDGET => {
                        nfd = lo;
                        p
                    }
                    _ => return unavailable(),
                }
            }
            Err(e) => return Err(e),
        };
        let mut rest_rows = 0usize;
        if nfd < nfd_all {
            let mut keys: Vec<Key> = Vec::with_capacity((nfd_all - nfd) * nn * nt);
            for fi in nfd..nfd_all {
                for ni in 0..nn {
                    for ti in 0..nt {
                        let k = [fi, ni, ti];
                        if !filter || self.tune_ok(race.values(k))? {
                            keys.push(k);
                        }
                    }
                }
            }
            let mut exact_race = race.clone();
            let values = crate::pool::run(threads, || exact_race.evaluate_many(&keys))?;
            for (k, v) in keys.iter().zip(values) {
                best = min_value_key(best, (v, *k));
            }
            rest_rows = keys.len();
            self.add_evals(rest_rows);
        }
        let seed_flat: Vec<i64> = seed
            .evaluated
            .iter()
            .filter(|(k, _)| k[0] < nfd)
            .map(|(k, _)| ((k[0] * nn + k[1]) * nt + k[2]) as i64)
            .collect();
        // Initial value documents the unfiltered path; the filtered branch overwrites it before use.
        #[allow(unused_assignments)]
        let mut root_survivors = 0u64;
        let mut exact_rows = 0usize;

        if filter && !manual {
            let out = proof.bounder.collect(
                inc,
                self.policy.distance,
                [1.0, 0.5, 3.0],
                &seed_flat,
                nos,
                8,
                false,
                true,
                threads,
            )?;
            root_survivors = out.count;
            let grouped = match out.survivors {
                Survivors::Grouped(v) => v,
                Survivors::Flat(_) => {
                    return Err("internal filtered certificate expected grouped survivors".into());
                }
            };
            let n_surv: usize = grouped.iter().map(|(_, _, nis)| nis.len()).sum();
            if n_surv > EVO_PROOF_BUDGET {
                // 2026-10-10: too many survivors to rate each one first.  Certify every survivor
                // line unfiltered: every row below `inc` is raced exactly (rows the line bounds
                // drop are above it).  Then rate the rows that beat `best` in order of their
                // value: the first feasible one is the best feasible tune below `inc`.
                let lines: Vec<(usize, usize, Vec<u8>)> = grouped
                    .into_iter()
                    .map(|(fi, ti, nis)| (fi as usize, ti as usize, nis))
                    .collect();
                let certs = proof.line.certify_lines(
                    &lines,
                    inc,
                    CERT_CHEAP_STRIDE,
                    true,
                    STRONG_STRIDE,
                    threads,
                )?;
                let mut below: Vec<(f64, Key)> = Vec::new();
                for ((fi, ti, _), cert) in lines.iter().zip(certs) {
                    for (ni, value) in cert.rows {
                        exact_rows += 1;
                        let k = [*fi, ni as usize, *ti];
                        if min_value_key(best, (value, k)) != best {
                            below.push((value, k));
                        }
                    }
                }
                below.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                if crate::pool::trace_on() || std::env::var_os("CSR2_TRACE_CERT").is_some() {
                    eprintln!(
                        "[tunecert] EVO line certificate: {n_surv} survivors, {} beat {:?}",
                        below.len(),
                        best
                    );
                }
                for (v, k) in below {
                    if self.tune_ok(race.values(k))? {
                        best = (v, k);
                        break;
                    }
                }
            } else {
                // 2026-09-29al: filter the lines first, then certify them (in parallel, same order).
                let mut lines = Vec::new();
                for (fi, ti, nis) in grouped {
                    let mut kept = Vec::with_capacity(nis.len());
                    for ni in nis {
                        let k = [fi as usize, ni as usize, ti as usize];
                        if self.tune_ok(race.values(k))? {
                            kept.push(ni);
                        }
                    }
                    if kept.is_empty() {
                        continue;
                    }
                    lines.push((fi as usize, ti as usize, kept));
                }
                let certs = proof.line.certify_lines(
                    &lines,
                    inc,
                    CERT_CHEAP_STRIDE,
                    true,
                    STRONG_STRIDE,
                    threads,
                )?;
                for ((fi, ti, _), cert) in lines.iter().zip(certs) {
                    for (ni, value) in cert.rows {
                        let k = [*fi, ni as usize, *ti];
                        best = min_value_key(best, (value, k));
                        exact_rows += 1;
                    }
                }
            }
        } else {
            // 2026-09-29am: no root branch-and-bound in the unfiltered path.  The root collector
            // pruned only ~9% of the lattice and every line is bounded again by its own prebound,
            // so certifying every non-seed (FD, TP) line directly is ~2x cheaper.  Only valid lower
            // bounds prune (and only above `inc`), so every row that can beat the incumbent is
            // still simulated exactly; the survivor count here is informational (unfiltered path
            // makes no budget decision on it).  The filtered path keeps the root collector because
            // its survivor count drives the EVO proof budget.
            let mut seed_bits = vec![false; volume];
            for &k in &seed_flat {
                seed_bits[k as usize] = true;
            }
            let mut lines = Vec::with_capacity(nfd * nt);
            for fi in 0..nfd {
                for ti in 0..nt {
                    let mut nis: Vec<u8> = (0..nn)
                        .filter(|&ni| !seed_bits[(fi * nn + ni) * nt + ti])
                        .map(|ni| ni as u8)
                        .collect();
                    if filter {
                        // manual launch with a tune filter: the feasible rows, every one certified
                        let mut kept = Vec::with_capacity(nis.len());
                        for ni in nis {
                            if self.tune_ok(race.values([fi, ni as usize, ti]))? {
                                kept.push(ni);
                            }
                        }
                        nis = kept;
                    }
                    if !nis.is_empty() {
                        lines.push((fi, ti, nis));
                    }
                }
            }
            if nn > 256 {
                return Err("NR axis longer than 256".into());
            }
            root_survivors = lines.iter().map(|(_, _, nis)| nis.len() as u64).sum();
            let certs = proof.line.certify_lines(
                &lines,
                inc,
                CERT_CHEAP_STRIDE,
                true,
                STRONG_STRIDE,
                threads,
            )?;
            for ((fi, ti, _), cert) in lines.iter().zip(certs) {
                for (ni, value) in cert.rows {
                    exact_rows += 1;
                    best = min_value_key(best, (value, [*fi, ni as usize, *ti]));
                }
            }
        }
        if filter && !self.tune_ok(race.values(best.1))? {
            return Err("filtered certified winner is infeasible".into());
        }
        if std::env::var_os("CSR2_CERT_VERIFY").is_some() {
            // debug (2026-10-08): race the whole (feasible) lattice and check the certified optimum
            let mut keys: Vec<Key> = Vec::with_capacity(volume);
            for fi in 0..nfd_all {
                for ni in 0..nn {
                    for ti in 0..nt {
                        let k = [fi, ni, ti];
                        if !filter || self.tune_ok(race.values(k))? {
                            keys.push(k);
                        }
                    }
                }
            }
            let mut all_race = race.clone();
            let values = crate::pool::run(threads, || all_race.evaluate_many(&keys))?;
            let mut full = (f64::INFINITY, [0usize; 3]);
            for (k, v) in keys.iter().zip(values) {
                full = min_value_key(full, (v, *k));
            }
            eprintln!(
                "CERT_VERIFY manual={manual} inc {inc:.9} certified {:?} {:.9} exhaustive {:?} {:.9} ({} keys)",
                best.1,
                best.0,
                full.1,
                full.0,
                keys.len()
            );
            // (rows at or above the incumbent need not be found: another candidate is faster)
            assert!(
                full.0 >= best.0.min(inc),
                "certificate missed a faster tune: {:?} {} < {}",
                full.1,
                full.0,
                best.0
            );
        }
        Ok(CertifiedTuneResult {
            value: best.0,
            key: best.1,
            seed_evals,
            root_survivors,
            exact_rows: exact_rows + rest_rows,
        })
    }

    /// The lattice tune certificate (`tunecert`): the candidate tunes `rows` (`None`: the whole
    /// lattice) raced exactly under `race`'s launch and controls (any goal); the best feasible
    /// one that beats `best` (the best feasible (value, key) known) is the result.
    fn lattice_certificate(
        &self,
        race: &FixedRace,
        filter: bool,
        mut best: (f64, Key),
        rows: Option<crate::tunecert::Rows>,
        seed_evals: usize,
        threads: usize,
    ) -> Result<CertifiedTuneResult, String> {
        let lat = crate::tunecert::Lattice {
            car: &race.car,
            pre: race.pre,
            ctl: race.controls,
            dist: race.dist,
            maxt: race.maxt,
            metric: race.metric,
            setup: &race.setup,
            axes: &race.axes,
        };
        let t0 = std::time::Instant::now();
        let run = lat.race(rows, best, threads)?;
        let mut checked = 0usize;
        // ascending: the first feasible one is the best
        for &(v, k) in &run.below {
            checked += 1;
            if !filter || self.tune_ok(race.values(k))? {
                best = (v, k);
                break;
            }
        }
        if crate::pool::trace_on() || std::env::var_os("CSR2_TRACE_CERT").is_some() {
            eprintln!(
                "[tunecert] metric {} raced {} collapsed {} stopped {} beat {} checked {} in {:.3}s -> {:?}",
                race.metric,
                run.raced,
                run.collapsed,
                run.stopped,
                run.below.len(),
                checked,
                t0.elapsed().as_secs_f64(),
                best
            );
        }
        self.add_evals(run.raced);
        Ok(CertifiedTuneResult {
            value: best.0,
            key: best.1,
            seed_evals,
            root_survivors: (run.raced + run.collapsed) as u64,
            exact_rows: run.raced,
        })
    }

    /// The tune of lattice key `key`, if the key is on the axes.
    pub fn tune_of_key(&self, key: Key) -> Option<[f64; 3]> {
        (0..3)
            .all(|a| key[a] < self.optimizer.axes[a].len())
            .then(|| self.tune_for_key(key))
    }

    fn tune_for_key(&self, key: Key) -> [f64; 3] {
        std::array::from_fn(|axis| self.optimizer.axes[axis][key[axis]])
    }

    fn nearest_key_for_tune(&self, tune: [f64; 3]) -> Result<Key, String> {
        if tune.iter().any(|v| !v.is_finite()) {
            return Err("finite tune required".into());
        }
        let mut key = [0usize; 3];
        for axis_i in 0..3 {
            let axis = &self.optimizer.axes[axis_i];
            let Some((&first, rest)) = axis.split_first() else {
                return Err(format!("empty tune axis {axis_i}"));
            };
            let mut best_i = 0usize;
            let mut best_d = (first - tune[axis_i]).abs();
            for (i, &value) in rest.iter().enumerate() {
                let d = (value - tune[axis_i]).abs();
                if d < best_d {
                    best_d = d;
                    best_i = i + 1;
                }
            }
            key[axis_i] = best_i;
        }
        Ok(key)
    }

    fn pre_for_launch(&self, launch: &[i64]) -> Result<[f64; 5], String> {
        let Some(&code) = launch.first() else {
            return Err("launch must have three or five segments".into());
        };
        let (lk, phase) = crate::kernel::split_launch(code);
        let mut launch = launch.to_vec();
        launch[0] = phase;
        let st = match launch.as_slice() {
            [phase, release, reapply] => self
                .optimizer
                .race_setup
                .launch_state(*phase, *release, *reapply),
            [phase, release, reapply, release2, reapply2] => self
                .optimizer
                .race_setup
                .launch_state5(*phase, *release, *reapply, *release2, *reapply2),
            _ => return Err("launch must have three or five segments".into()),
        };
        Ok(launch_key(
            st.pre_tuple(),
            lk,
            self.optimizer.race_setup.pre_car.dt,
        ))
    }

    fn dyno_control(&self, tune: [f64; 3]) -> Result<Control, String> {
        // Scenario.dyno asks OptimizerContext for a goal-distance dyno.  For quarter-mile goals
        // this intentionally omits shifts that occur only after the finish; retaining those
        // half-mile-only controls changes the control-search lattice and evaluation accounting.
        let (_time, shifts, nos) =
            self.optimizer
                .goal_dyno_value(tune[0], tune[1], tune[2], self.policy.distance)?;
        // (dyno inputs are automatic, on any frame: seeds go onto the input grid)
        let g = crate::kernel::car_grid(&self.optimizer.race_setup.car);
        let snap = |x: i32| crate::kernel::snap_input_frame(g, x);
        let mut out: Control = shifts.into_iter().map(|x| Some(snap(x))).collect();
        out.push(nos.map(snap));
        Ok(out)
    }

    fn seed_control(&self, tune: [f64; 3]) -> Result<Control, String> {
        let (_time, shifts, nos) =
            self.optimizer
                .goal_dyno_value(tune[0], tune[1], tune[2], self.policy.distance)?;
        let g = crate::kernel::car_grid(&self.optimizer.race_setup.car);
        let snap = |x: i32| crate::kernel::snap_input_frame(g, (x - 1).max(1));
        let mut out: Control = shifts.into_iter().map(|x| Some(snap(x))).collect();
        out.push(nos.map(snap));
        Ok(out)
    }

    fn seed_only(&self, pre: [f64; 5], control: Control) -> Result<(f64, Key), String> {
        let seed = self.seed_search(pre, control, 2, 10, 9)?;
        Ok((seed.value, seed.key))
    }

    fn launch_search_exact(
        &self,
        tune: [f64; 3],
        control: &Control,
        threads: usize,
        mode: Mode,
    ) -> Result<(f64, Vec<i64>, [f64; 5]), String> {
        self.launch_search_candidate(tune, control, threads, mode)?
            .ok_or_else(|| "launch search produced no candidate".to_string())
    }

    fn launch_search_candidate(
        &self,
        tune: [f64; 3],
        control: &Control,
        threads: usize,
        mode: Mode,
    ) -> Result<Option<LaunchHit<Vec<i64>>>, String> {
        if self.launch_pres.is_empty() || self.launch_pres.len() != self.launch_programs.len() {
            return Err("launch table is empty or inconsistent".into());
        }
        let vals = self.run_pres(
            tune,
            &self.launch_pres,
            control.clone(),
            Some(f64::INFINITY),
            threads,
            mode,
        )?;
        let mut best = f64::INFINITY;
        let mut bi: Option<usize> = None;
        for (i, &value) in vals.iter().enumerate() {
            let tie_better = value == best
                && bi.is_some_and(|j| self.launch_programs[i] < self.launch_programs[j]);
            if value < best || tie_better {
                best = value;
                bi = Some(i);
            }
        }
        Ok(bi.map(|i| (best, self.launch_programs[i].to_vec(), self.launch_pres[i])))
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_polish_exact(
        &self,
        tune: [f64; 3],
        control: &Control,
        incumbent: f64,
        launch: &[i64],
        window: i64,
        extra: i64,
        threads: usize,
        mode: Mode,
    ) -> Result<(f64, Vec<i64>), String> {
        if launch.len() < 3 || window < 0 || extra < 0 {
            return Err("invalid launch polish input".into());
        }
        let r = launch[1];
        let k = launch[2];
        let r_lo = 1i64.max(
            r.checked_sub(window)
                .ok_or_else(|| "launch polish range overflow".to_string())?,
        );
        let r_hi = r
            .checked_add(window)
            .and_then(|x| x.checked_add(1))
            .ok_or_else(|| "launch polish range overflow".to_string())?;
        let k_hi = k
            .checked_add(window)
            .and_then(|x| x.checked_add(2))
            .ok_or_else(|| "launch polish range overflow".to_string())?;
        // (a manual launch frame rides on the phase, `kernel::LAUNCH_CODE`; polish keeps it)
        let lk = crate::kernel::split_launch(launch[0]).0;
        let cand = self.optimizer.race_setup.polish_4seg(
            self.launch_start,
            self.launch_period,
            r_lo,
            r_hi,
            k_hi,
            extra,
            lk,
        );
        if cand.is_empty() {
            return Ok((incumbent, launch.to_vec()));
        }
        let pres: Vec<[f64; 5]> = cand
            .iter()
            .map(|(p, _)| launch_key(*p, lk, self.optimizer.race_setup.pre_car.dt))
            .collect();
        let vals = self.run_pres(tune, &pres, control.clone(), Some(incumbent), threads, mode)?;
        let mut best = incumbent;
        let mut out = launch.to_vec();
        for ((_, prog), value) in cand.iter().zip(vals) {
            if value < best {
                best = value;
                out = prog.to_vec();
                out[0] = crate::kernel::join_launch(lk, out[0]);
            }
        }
        Ok((best, out))
    }

    fn finalize_native(
        &self,
        mut state: NativeRunState,
        max_iter: usize,
        threads: usize,
        mode: Mode,
    ) -> Result<(NativeRunState, bool, usize), String> {
        for it in 0..max_iter {
            let before_key = state.key;
            let before_launch = state.launch.clone();
            let before_control = state.control.clone();
            let before_value = state.value;
            let pre = self.pre_for_launch(&state.launch)?;
            let run_pass = |state: &NativeRunState| {
                self.finalize_search_pass(
                    pre,
                    state.control.clone(),
                    self.tune_for_key(state.key),
                    state.value,
                    state.launch.clone(),
                    6,
                    12,
                    threads,
                    mode,
                )
            };
            // 2026-09-30ao: with spare threads the search pass runs alongside the certificate,
            // speculating that the certificate keeps the incumbent (the common case, and always
            // the case in the converged last iteration).  Its result is used only then, when its
            // arguments are exactly those of the serial call; otherwise the pass runs again.
            // (shift margin: the certificate takes the inputs as the car makes them; the search
            // keeps its own, whose late inputs follow the margin when the race changes)
            let cert_control = self.canonical_control(state.key, pre, state.control.clone())?;
            let (cert, spec) = if speculate_here(threads) {
                let snapshot = state.clone();
                let (c, p) = crate::pool::run(threads, || {
                    rayon::join(
                        || {
                            self.certified_tune(
                                pre,
                                cert_control.clone(),
                                Some(snapshot.value),
                                threads,
                            )
                        },
                        || run_pass(&snapshot),
                    )
                });
                (c?, Some(p))
            } else {
                (
                    self.certified_tune(pre, cert_control.clone(), Some(state.value), threads)?,
                    None,
                )
            };
            crate::pool::trace_event(&format!("finalize it {it} certificate(+spec pass) done"));
            let improved = cert.value < state.value;
            if improved {
                state.value = cert.value;
                state.key = cert.key;
                state.control = cert_control; // the inputs the certified value was raced with
            }
            let pass = match spec {
                Some(p) if !improved => p?,
                _ => run_pass(&state)?,
            };
            crate::pool::trace_event(&format!(
                "finalize it {it} pass done (spec used: {})",
                !improved
            ));
            state.value = pass.value;
            state.launch = pass.launch;
            state.control = pass.control;
            if state.key == before_key
                && state.launch == before_launch
                && state.control == before_control
                && state.value == before_value
            {
                return Ok((state, true, it + 1));
            }
        }
        Ok((state, false, max_iter))
    }

    /// A private search context over a forked RaceStore.  Used only for parallel, independent
    /// fixed-tune neighbour settlements.  Immutable optimizer/search inputs are shared or cloned;
    /// evaluation accounting is merged back after the private task finishes.
    /// This context with bounded evaluation off: every candidate is raced to its end (same
    /// values, used where the bounds cost more than they save).
    pub fn without_bounds(self) -> SearchContext {
        self.with_private_store(RaceStore::with_bounds(None))
    }

    fn with_private_store(&self, store: RaceStore) -> SearchContext {
        SearchContext {
            optimizer: self.optimizer.clone(),
            policy: self.policy,
            store: Mutex::new(store),
            evals: AtomicUsize::new(0),
            dyno: self.dyno.clone(),
            launch_pres: self.launch_pres.clone(),
            launch_programs: self.launch_programs.clone(),
            launch_start: self.launch_start,
            launch_period: self.launch_period,
            launch_rmax: self.launch_rmax,
            launch_kmax: self.launch_kmax,
        }
    }

    /// Settle one fixed tune from one exact control seed.  This operation is deterministic;
    /// caches only avoid races and cannot alter accepted search moves.
    fn settle_fixed_tune_seed(
        &self,
        key: Key,
        seed: Control,
        threads: usize,
        mode: Mode,
    ) -> Result<NativeRunState, String> {
        let tune = self.tune_for_key(key);
        let Some((launch_value, mut launch, pre)) =
            self.launch_search_candidate(tune, &seed, threads, mode)?
        else {
            // An exploratory shift sequence can leave every launch unable to finish
            // within the race horizon. It is a losing seed, not a failed request.
            return Ok(NativeRunState {
                value: f64::INFINITY,
                key,
                launch: Vec::new(),
                control: seed,
            });
        };
        let (c1, v1, _) = self.control_search(
            tune,
            pre,
            "quick_controls",
            seed.clone(),
            None,
            72,
            4,
            false,
            threads,
            mode,
        )?;
        let (mut control, mut value) = if v1 < launch_value {
            (c1, v1)
        } else {
            (seed, launch_value)
        };

        // Fixed-point settle at this exact tune. finalize_search_pass keeps the tune fixed while
        // adapting quick/fine controls, the full launch table, and the 4/5-segment launch polish.
        for _ in 0..4usize {
            let before_value = value;
            let before_launch = launch.clone();
            let before_control = control.clone();
            let pre = self.pre_for_launch(&launch)?;
            let pass =
                self.finalize_search_pass(pre, control, tune, value, launch, 6, 12, threads, mode)?;
            value = pass.value;
            launch = pass.launch;
            control = pass.control;
            if value == before_value && launch == before_launch && control == before_control {
                break;
            }
        }
        Ok(NativeRunState {
            value,
            key,
            launch,
            control,
        })
    }

    /// Try early upshift sequences jointly with the launch table. Coordinate refinement from
    /// redline shifts can miss these basins: changing the launch or one shift alone is slower.
    /// Each seed settles launch and controls before comparison, keeping the incumbent on ties.
    fn early_shift_polish(
        &self,
        mut state: NativeRunState,
        threads: usize,
        mode: Mode,
    ) -> Result<NativeRunState, String> {
        let n = state.control.len().saturating_sub(1);
        let seed_for = |control: &Control, count: usize| -> Control {
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by_key(|&i| control[i]);
            let mut seed = control.clone();
            // the first `count` input frames (frames 1, 2, .. at 60 FPS)
            let g = crate::kernel::car_grid(&self.optimizer.race_setup.car);
            let (first, step) = (crate::kernel::grid_ceil(g, 1), crate::kernel::grid_step(g));
            for (rank, &i) in order.iter().take(count).enumerate() {
                seed[i] = Some(first + rank as i32 * step);
            }
            seed
        };
        // 2026-10-14: the seeds of every count, taken from the incoming state, are settled
        // concurrently on private stores (each settle alone keeps only a few threads busy).  The
        // serial loop below then takes a precomputed settle only while the state is still the
        // incoming one - exactly the seed it would have settled - and settles serially after an
        // improvement, as before.  Settles are exact (private stores are memo only), so every
        // decision and result is the serial one.
        let start = state.clone();
        let mut pre: Vec<Option<NativeRunState>> = vec![None; n + 1];
        let jobs: Vec<(usize, Control)> = (1..=n)
            .map(|count| (count, seed_for(&start.control, count)))
            .filter(|(_, seed)| *seed != start.control)
            .collect();
        if threads >= 2
            && jobs.len() > 1
            && std::env::var_os("CSR2_SERIAL_EARLY_SHIFT").is_none()
            && !crate::pool::finish_requested()
        {
            let pre_seed = self.pre_for_launch(&start.launch)?;
            let race = self.race_filtered(pre_seed, &start.control)?;
            let seeds: Vec<_> = jobs.iter().map(|_| (start.key, pre_seed)).collect();
            let forks = self.store.lock().unwrap().fork_many(&race, &seeds)?;
            let done: Vec<(usize, Result<NativeRunState, String>, usize)> =
                crate::pool::run(threads, || {
                    use rayon::prelude::*;
                    jobs.par_iter()
                        .zip(forks.into_par_iter())
                        .with_max_len(1)
                        .map(|((count, seed), store)| {
                            let _outer = crate::pool::outer_task();
                            let private = self.with_private_store(store);
                            let r = private.settle_fixed_tune_seed(
                                start.key,
                                seed.clone(),
                                threads,
                                mode,
                            );
                            (*count, r, private.evals.load(Ordering::Relaxed))
                        })
                        .collect()
                });
            for (count, r, evals) in done {
                self.add_evals(evals);
                pre[count] = Some(r?);
            }
        }
        let mut unchanged = true;
        for (count, pre_count) in pre.iter_mut().enumerate().take(n + 1).skip(1) {
            if crate::pool::finish_requested() {
                break;
            }
            let seed = seed_for(&state.control, count);
            if seed == state.control {
                continue;
            }
            let candidate = match pre_count.take() {
                Some(c) if unchanged => c,
                _ => self.settle_fixed_tune_seed(state.key, seed, threads, mode)?,
            };
            if crate::pool::trace_on() {
                eprintln!(
                    "[early-shift] count={count} {:.9} -> {:.9}",
                    state.value, candidate.value
                );
            }
            if candidate.value < state.value {
                state = candidate;
                unchanged = false;
            }
        }
        Ok(state)
    }

    /// Fully settle one *fixed* tune against launch/control coupling.  The incumbent-control branch
    /// is path-dependent and must be re-run each guardrail round.  The dyno-control branch is not:
    /// for a given tune key it is exactly the same deterministic search every time, so callers may
    /// supply its previously settled state without changing the candidate set or result.
    fn settle_fixed_tune(
        &self,
        key: Key,
        incumbent_control: &Control,
        cached_dyno: Option<NativeRunState>,
        threads: usize,
        mode: Mode,
    ) -> Result<(NativeRunState, NativeRunState), String> {
        let tune = self.tune_for_key(key);
        if !self.tune_ok(tune)? {
            let blocked = NativeRunState {
                value: f64::INFINITY,
                key,
                launch: Vec::new(),
                control: incumbent_control.clone(),
            };
            return Ok((blocked.clone(), blocked));
        }
        let dyno = self.dyno_control(tune)?;
        let incumbent =
            self.settle_fixed_tune_seed(key, incumbent_control.clone(), threads, mode)?;
        let dyno_state = if dyno == *incumbent_control {
            incumbent.clone()
        } else if let Some(cached) = cached_dyno {
            cached
        } else {
            self.settle_fixed_tune_seed(key, dyno, threads, mode)?
        };
        // Preserve historical seed order on exact ties: incumbent first, dyno only on strict gain.
        let best = if dyno_state.value < incumbent.value {
            dyno_state.clone()
        } else {
            incumbent
        };
        Ok((best, dyno_state))
    }

    /// Accuracy guardrail after the normal global/finalize pipeline: compare the fully settled
    /// cardinal +/-1,+/-2 neighbours of the delivered tune.  This is intentionally late and
    /// winner-only.  The global search may use cheap heuristics, but a one/two-tick neighbour may
    /// not be rejected merely because it needs a different launch/control basin.
    fn final_neighbor_polish(
        &self,
        state: &NativeRunState,
        dyno_memo: &mut crate::pool::FxHashMap<Key, NativeRunState>,
        diagonal: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<Option<NativeRunState>, String> {
        const OFFSETS: [i32; 4] = [-2, -1, 1, 2];
        let mut keys = Vec::new();
        for axis in (0..3usize).filter(|_| !diagonal) {
            let n = self.optimizer.axes[axis].len();
            if n < 2 {
                continue;
            }
            for &off in &OFFSETS {
                let Some(j) = (state.key[axis] as i64).checked_add(off as i64) else {
                    continue;
                };
                if j < 0 || j >= n as i64 {
                    continue;
                }
                let mut key = state.key;
                key[axis] = j as usize;
                let tune = self.tune_for_key(key);
                if self.tune_ok(tune)? {
                    keys.push(key);
                }
            }
        }
        // Diagonal neighbours (2026-10-13): one tick on two axes at once, tried only once the axis
        // ring has nothing better.  The axis-only ring missed the Huracan LP610-4 EC50 half-mile
        // optimum (7.8657 at FD 3.35 / TP 0.31, one tick on FD and TP from the 7.8680 incumbent).
        // Three-axis steps (CSR2_DIAGONAL_3AXIS=1) found nothing the two-axis ring did not and
        // cost 8 more settles per check.
        if diagonal {
            let three = std::env::var_os("CSR2_DIAGONAL_3AXIS").is_some();
            for d in 0..27usize {
                let off = [d % 3, (d / 3) % 3, d / 9].map(|x| x as i64 - 1);
                let moved = off.iter().filter(|&&x| x != 0).count();
                if moved < 2 || (moved == 3 && !three) {
                    continue;
                }
                let mut key = state.key;
                let mut ok = true;
                for axis in 0..3 {
                    let n = self.optimizer.axes[axis].len() as i64;
                    let j = state.key[axis] as i64 + off[axis];
                    if off[axis] != 0 && (n < 2 || j < 0 || j >= n) {
                        ok = false;
                        break;
                    }
                    key[axis] = j as usize;
                }
                if ok && self.tune_ok(self.tune_for_key(key))? {
                    keys.push(key);
                }
            }
        }
        self.settle_neighbour_keys(state, keys, dyno_memo, threads, mode)
    }

    /// Settle candidate tune keys from the incumbent (the body of `final_neighbor_polish`): the
    /// best strict improvement, if any.
    fn settle_neighbour_keys(
        &self,
        state: &NativeRunState,
        keys: Vec<Key>,
        dyno_memo: &mut crate::pool::FxHashMap<Key, NativeRunState>,
        threads: usize,
        mode: Mode,
    ) -> Result<Option<NativeRunState>, String> {
        if keys.is_empty() {
            return Ok(None);
        }

        // Every candidate is a different tune key and is settled from the same incumbent control.
        // Their race caches are therefore independent.  Fork bounded batches of RaceStores, settle
        // candidates concurrently, then absorb exact memoized values back into the parent.  This
        // changes scheduling only: candidate set/order, seeds, searches and strict tie decisions are
        // identical to the serial guardrail.  A bounded candidate width prevents high-core machines
        // from multiplying private RaceStores while nested sweeps still use the shared worker pool.
        // 2026-10-13: the width is 16 (was 4); with the diagonal ring a round settles up to 32
        // tunes and four at a time left a 16-thread machine about half idle.
        let pre_seed = self.pre_for_launch(&state.launch)?;
        let race = self.race_filtered(pre_seed, &state.control)?;
        let configured = std::env::var("CSR2_NEIGHBOR_WIDTH")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(16);
        let width = configured.min(threads.max(1)).min(keys.len());
        let mut settled: Vec<Result<NativeRunState, String>> = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(width) {
            let seeds: Vec<_> = chunk.iter().map(|&k| (k, pre_seed)).collect();
            let forks = self.store.lock().unwrap().fork_many(&race, &seeds)?;
            let cached: Vec<_> = chunk.iter().map(|k| dyno_memo.get(k).cloned()).collect();
            let batch: Vec<_> = crate::pool::run(threads, || {
                use rayon::prelude::*;
                chunk
                    .par_iter()
                    .zip(forks.into_par_iter())
                    .zip(cached.into_par_iter())
                    .with_max_len(1)
                    .map(|((&key, store), cached_dyno)| {
                        let _outer = crate::pool::outer_task();
                        let private = self.with_private_store(store);
                        let result = private.settle_fixed_tune(
                            key,
                            &state.control,
                            cached_dyno,
                            threads,
                            mode,
                        );
                        let evals = private.evals.load(Ordering::Relaxed);
                        let store = private.store.into_inner().unwrap();
                        (key, result, evals, store)
                    })
                    .collect()
            });
            let mut stop = false;
            for (key, result, evals, _store) in batch {
                self.add_evals(evals);
                // Private neighbour caches are exact memoization only.  Dropping them preserves
                // every search decision/result while preventing losing neighbour settlements from
                // permanently inflating the parent RaceStore.
                match result {
                    Ok((best, dyno_state)) => {
                        dyno_memo.entry(key).or_insert(dyno_state);
                        settled.push(Ok(best));
                    }
                    Err(e) => {
                        stop = true;
                        settled.push(Err(e));
                    }
                }
            }
            if stop {
                break;
            }
        }

        let mut best: Option<NativeRunState> = None;
        for cand in settled {
            let cand = cand?;
            if cand.value < state.value && best.as_ref().is_none_or(|x| cand.value < x.value) {
                best = Some(cand);
            }
        }
        Ok(best)
    }

    /// Screened wide ring (2026-10-14): once the axis and diagonal rings have nothing better, every
    /// other key of the box within `CSR2_WIDE_R` (default 2) ticks on each axis is raced once with
    /// the incumbent's controls and launch, and the `CSR2_WIDE_K` (default `WIDE_K`) fastest are
    /// settled like ring neighbours.  The rings alone missed the Fiesta ST stage-4 quarter-mile
    /// optimum (11.796393 at FD -3 / TP +1 ticks from the delivered 11.797628).
    fn wide_neighbor_polish(
        &self,
        state: &NativeRunState,
        dyno_memo: &mut crate::pool::FxHashMap<Key, NativeRunState>,
        threads: usize,
        mode: Mode,
    ) -> Result<Option<NativeRunState>, String> {
        use rayon::prelude::*;
        let env = |k: &str, d: i64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(d)
        };
        let r = env("CSR2_WIDE_R", 2);
        let k_top = env("CSR2_WIDE_K", WIDE_K as i64).max(0) as usize;
        if r < 1 || k_top == 0 {
            return Ok(None);
        }
        let n = [
            self.optimizer.axes[0].len() as i64,
            self.optimizer.axes[1].len() as i64,
            self.optimizer.axes[2].len() as i64,
        ];
        let mut keys = Vec::new();
        for a in -r..=r {
            for b in -r..=r {
                for c in -r..=r {
                    let off = [a, b, c];
                    let moved = off.iter().filter(|&&x| x != 0).count();
                    let big = off.iter().map(|x| x.abs()).max().unwrap_or(0);
                    // already settled by the rings: one axis up to 2 ticks, two axes 1 tick each
                    if moved == 0 || (moved == 1 && big <= 2) || (moved == 2 && big <= 1) {
                        continue;
                    }
                    let mut key = state.key;
                    let mut ok = true;
                    for axis in 0..3 {
                        let j = state.key[axis] as i64 + off[axis];
                        if j < 0 || j >= n[axis] {
                            ok = false;
                            break;
                        }
                        key[axis] = j as usize;
                    }
                    if ok && self.tune_ok(self.tune_for_key(key))? {
                        keys.push(key);
                    }
                }
            }
        }
        if keys.is_empty() {
            return Ok(None);
        }
        let pre = self.pre_for_launch(&state.launch)?;
        let scored: Vec<Result<(f64, Key), String>> = crate::pool::run(threads, || {
            keys.par_iter()
                .map(|&key| {
                    self.run_control(self.tune_for_key(key), pre, state.control.clone())
                        .map(|v| (v, key))
                })
                .collect()
        });
        let mut ranked = scored.into_iter().collect::<Result<Vec<_>, String>>()?;
        ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let pick: Vec<Key> = ranked
            .iter()
            .filter(|(v, _)| v.is_finite())
            .take(k_top)
            .map(|x| x.1)
            .collect();
        if crate::pool::trace_on() {
            eprintln!(
                "[wide-ring] {} keys raced, settling {:?}",
                ranked.len(),
                pick
            );
        }
        self.settle_neighbour_keys(state, pick, dyno_memo, threads, mode)
    }

    /// The joint nitrous x launch rescue of the global scans (2026-11-04), tried after the
    /// pipeline's own final result.  The starts are the full picks the scans recorded within
    /// `RESCUE_GAP`; those still within it of `state` are rescued, closest first, at most
    /// `RESCUE_MAX` distinct ones (2026-11-05: rescuing every full pick inside the scans cost
    /// 2-3 % of the wall time, and the second scan repeated the first scan's picks).  When the
    /// best rescue races faster, it is finalized (certificate, launch polish), early-shift
    /// polished, and kept only if the outcome still beats `state`.  The pipeline's own path is
    /// unchanged, so the delivered value can only improve.
    fn try_rescue(
        &self,
        state: &NativeRunState,
        mut starts: Vec<crate::pipeline::Rescue>,
        threads: usize,
        mode: Mode,
    ) -> Result<Option<(NativeRunState, bool, usize)>, String> {
        if crate::pool::finish_requested() {
            return Ok(None);
        }
        let limit = state.value * (1.0 + crate::pipeline::RESCUE_GAP);
        starts.retain(|r| r.value <= limit);
        starts.sort_by(|a, b| a.order(b));
        starts.dedup_by(|a, b| a.key == b.key && a.launch == b.launch && a.control == b.control);
        starts.truncate(crate::pipeline::RESCUE_MAX);
        let mut best: Option<crate::pipeline::Rescue> = None;
        for st in &starts {
            let pre = self.pre_for_launch(&st.launch)?;
            let race = self.race_filtered(pre, &st.control)?;
            let mut evals = 0;
            let r = self.store.lock().unwrap().nos_launch_rescue(
                &race,
                st.key,
                &st.control,
                st.value,
                &st.launch,
                &self.launch_pres,
                &self.launch_programs,
                threads,
                mode,
                &mut evals,
            )?;
            self.add_evals(evals);
            if let Some(r) = r
                && best.as_ref().is_none_or(|b| r.better_than(b))
            {
                best = Some(r);
            }
        }
        let Some(r) = best else {
            return Ok(None);
        };
        if !(r.value < state.value) || crate::pool::finish_requested() {
            return Ok(None);
        }
        if crate::pool::trace_on() {
            eprintln!(
                "[rescue] {:.9} {:?} -> {:.9} {:?} ({} starts)",
                state.value,
                self.tune_for_key(state.key),
                r.value,
                self.tune_for_key(r.key),
                starts.len()
            );
        }
        let s = NativeRunState {
            value: r.value,
            key: r.key,
            launch: r.launch,
            control: r.control,
        };
        let (s, mut certified, mut iters) = self.finalize_native(s, 6, threads, mode)?;
        let before = s.value;
        let mut s = self.early_shift_polish(s, threads, mode)?;
        if s.value < before {
            let (s2, c, it) = self.finalize_native(s, 6, threads, mode)?;
            s = s2;
            certified = c;
            iters = it;
        }
        Ok((s.value < state.value).then_some((s, certified, iters)))
    }

    fn global_then_finalize(
        &self,
        mut state: NativeRunState,
        certified: bool,
        tp_extremes: bool,
        threads: usize,
        mode: Mode,
        rescue: &mut Vec<crate::pipeline::Rescue>,
    ) -> Result<(NativeRunState, bool, usize), String> {
        if crate::pool::finish_requested() {
            return Ok((state, certified, 0));
        }
        let pre = self.pre_for_launch(&state.launch)?;
        let mut out = self.global_adapted_scan(
            pre,
            state.control.clone(),
            self.tune_for_key(state.key),
            state.value,
            state.launch.clone(),
            10,
            4,
            tp_extremes,
            threads,
            mode,
        )?;
        crate::pool::trace_event(&format!(
            "global scan done (improved: {})",
            out.value < state.value
        ));
        rescue.append(&mut out.rescue_starts);
        if out.value < state.value {
            state.value = out.value;
            state.key = out.key;
            state.launch = out.launch;
            state.control = out.control;
            if crate::pool::finish_requested() {
                // a complete (tune, launch, controls, value) of the scan, not re-finalized: its
                // tune carries no certificate
                return Ok((state, false, 0));
            }
            return self.finalize_native(state, 6, threads, mode);
        }
        Ok((state, certified, 0))
    }

    /// Exact cold production optimizer pipeline above the persistent SearchContext.
    ///
    /// This is the migration counterpart of `build_search.full_pipeline(..., warm=None)`: B1s
    /// seed/launch/control, rf2C refinement, L4 polish, fixed-point certification, then the two
    /// production global scans (normal + tyre-pressure extremes), re-finalizing after every
    /// accepted global improvement.  No Python policy is required once this method is compiled.
    pub fn optimize_cold(&self, threads: usize, mode: Mode) -> Result<OptimizerRunResult, String> {
        // Search-stage FixedRace instances carry the native EVO feasibility policy. Seed/proof
        // evaluation remains intentionally unfiltered and applies feasibility at the same points
        // as the Python oracle, preserving exact race accounting and certificate exclusions.
        let mut tr = crate::pool::Trace::new("cold pipeline");
        let neutral = self.neutral_tune();
        let seed_control = self.seed_control(neutral)?;
        let seed_pre = pre_key(
            self.optimizer
                .race_setup
                .full_throttle_state(48)
                .pre_tuple(),
        );
        let (tune_stage_value, mut key) = self.seed_only(seed_pre, seed_control)?;
        let mut tune = self.tune_for_key(key);
        let auto = self.dyno_control(tune)?;
        crate::pool::lap(&mut tr, "seed");

        let (_launch_value, mut launch, mut pre) =
            self.launch_search_exact(tune, &auto, threads, mode)?;
        crate::pool::lap(&mut tr, "launch");
        let (mut control, mut value, _) = self.control_search(
            tune,
            pre,
            "control_stage",
            auto,
            None,
            72,
            4,
            false,
            threads,
            mode,
        )?;
        crate::pool::lap(&mut tr, "control");

        for _ in 0..3 {
            let (lv, l2, p2) = self.launch_search_exact(tune, &control, threads, mode)?;
            if !(lv < value) {
                break;
            }
            launch = l2;
            pre = p2;
            value = lv;
            let (c2, v2, _) = self.control_search(
                tune,
                pre,
                "control_stage",
                control.clone(),
                None,
                72,
                4,
                false,
                threads,
                mode,
            )?;
            if v2 < value {
                control = c2;
                value = v2;
            }
        }

        crate::pool::lap(&mut tr, "launch/control loop");
        let rounds =
            self.refine_fast2_rounds(pre, control, tune, value, launch, 6, threads, mode)?;
        value = rounds.value;
        key = rounds.key;
        launch = rounds.launch;
        control = rounds.control;
        pre = rounds.pre;
        tune = self.tune_for_key(key);

        crate::pool::lap(&mut tr, "refine rounds");
        let cert_pre = self.pre_for_launch(&launch)?;
        let cert_control = self.canonical_control(key, cert_pre, control.clone())?;
        // 2026-09-30ao: speculative finish alongside the certificate (see finalize_native); used
        // only when the certificate is not adopted, i.e. when its arguments are the serial ones.
        let (cert, spec) = if speculate_here(threads) {
            let (c, f) = crate::pool::run(threads, || {
                rayon::join(
                    || self.certified_tune(cert_pre, cert_control.clone(), Some(value), threads),
                    || {
                        self.refine_fast2_finish(
                            pre,
                            control.clone(),
                            tune,
                            value,
                            launch.clone(),
                            false,
                            threads,
                            mode,
                        )
                    },
                )
            });
            (c?, Some(f))
        } else {
            (
                self.certified_tune(cert_pre, cert_control.clone(), Some(value), threads)?,
                None,
            )
        };
        crate::pool::lap(&mut tr, "certificate");
        let certified_adopted = cert.value < value && cert.key != key;
        if certified_adopted {
            value = cert.value;
            key = cert.key;
            tune = self.tune_for_key(key);
            control = cert_control; // the inputs the certified value was raced with
        }
        let finish = match spec {
            Some(f) if !certified_adopted => f?,
            _ => self.refine_fast2_finish(
                pre,
                control,
                tune,
                value,
                launch,
                certified_adopted,
                threads,
                mode,
            )?,
        };
        value = finish.value;
        launch = finish.launch;
        control = finish.control;

        crate::pool::lap(&mut tr, "refine finish");
        let (v4, l4) = self.launch_polish_exact(
            self.tune_for_key(key),
            &control,
            value,
            &launch,
            6,
            12,
            threads,
            mode,
        )?;
        if v4 < value {
            value = v4;
            launch = l4;
        }

        crate::pool::lap(&mut tr, "launch polish");
        let state = NativeRunState {
            value,
            key,
            launch,
            control,
        };
        let (state, mut certified, mut finalize_iters) =
            self.finalize_native(state, 6, threads, mode)?;
        crate::pool::lap(&mut tr, "finalize");
        let mut rescue = Vec::new();
        let (state, c1, i1) =
            self.global_then_finalize(state, certified, false, threads, mode, &mut rescue)?;
        certified = c1;
        if i1 != 0 {
            finalize_iters = i1;
        }
        crate::pool::lap(&mut tr, "global+finalize 1");
        let (mut state, c2, i2) =
            self.global_then_finalize(state, certified, true, threads, mode, &mut rescue)?;
        certified = c2;
        if i2 != 0 {
            finalize_iters = i2;
        }
        crate::pool::lap(&mut tr, "global+finalize 2");

        let before_early = state.value;
        state = self.early_shift_polish(state, threads, mode)?;
        if state.value < before_early {
            let (s, c, it) = self.finalize_native(state, 6, threads, mode)?;
            state = s;
            certified = c;
            finalize_iters = it;
        }
        crate::pool::lap(&mut tr, "early shift polish");

        // Final tune/launch coupling guardrail.  If a fully settled one/two-tick neighbour wins,
        // re-run normal finalization/certification from that better state, then check neighbours
        // again.  The bounded eight-round cap lets a nearby basin settle across multiple axes without turning this into a global scan.
        let mut neighbor_dyno_memo: crate::pool::FxHashMap<Key, NativeRunState> =
            Default::default();
        for round in 0..8usize {
            if crate::pool::finish_requested() {
                break;
            }
            // The axis ring first, exactly as before; the diagonal ring only once it has converged,
            // so every diagonal step improves on the axis-only result (CSR2_NO_DIAGONAL_POLISH=1
            // turns it off).
            let mut found =
                self.final_neighbor_polish(&state, &mut neighbor_dyno_memo, false, threads, mode)?;
            if found.is_none() && std::env::var_os("CSR2_NO_DIAGONAL_POLISH").is_none() {
                found = self.final_neighbor_polish(
                    &state,
                    &mut neighbor_dyno_memo,
                    true,
                    threads,
                    mode,
                )?;
            }
            if found.is_none() {
                found =
                    self.wide_neighbor_polish(&state, &mut neighbor_dyno_memo, threads, mode)?;
            }
            let Some(candidate) = found else {
                break;
            };
            if crate::pool::trace_on() || std::env::var_os("CSR2_TRACE_ADAPTED").is_some() {
                eprintln!(
                    "[final-neighbor] round={round} {:.9} {:?} -> {:.9} {:?}",
                    state.value,
                    self.tune_for_key(state.key),
                    candidate.value,
                    self.tune_for_key(candidate.key)
                );
            }
            state = candidate;
            let (s, c, it) = self.finalize_native(state, 6, threads, mode)?;
            state = s;
            certified = c;
            if it != 0 {
                finalize_iters = it;
            }
        }
        crate::pool::lap(&mut tr, "final neighbor polish");
        if let Some((s, c, it)) = self.try_rescue(&state, rescue, threads, mode)? {
            state = s;
            certified = c;
            finalize_iters = it;
        }
        crate::pool::lap(&mut tr, "nitrous x launch rescue");

        self.canonical_state(&mut state)?;
        Ok(OptimizerRunResult {
            value: state.value,
            key: state.key,
            launch: state.launch,
            control: state.control,
            certified_under_final: certified,
            evals: self.evals(),
            tune_stage_value,
            finalize_iters,
        })
    }

    /// Exact build-level warm screen used by `build_search.screen`.  The incoming solution belongs
    /// to a neighbouring build: map its tune to this build's lattice, replay the same launch/control,
    /// quick-control refine, one full-axis local tune sweep, then the historical coarse FD/NR scan.
    /// Candidate ordering and strict ties intentionally mirror the Python oracle.
    #[allow(clippy::too_many_arguments)]
    pub fn screen_warm(
        &self,
        warm_tune: [f64; 3],
        warm_launch: Vec<i64>,
        warm_control: Control,
        fd_step: usize,
        top: usize,
        fd_scan: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<WarmScreenResult, String> {
        if fd_step == 0 {
            return Err("fd_step must be positive".into());
        }
        let mut key = self.nearest_key_for_tune(warm_tune)?;
        let mut tune = self.tune_for_key(key);
        let pre = self.pre_for_launch(&warm_launch)?;
        let mut control = warm_control;
        let mut value = self.run_control(tune, pre, control.clone())?;

        let (c2, v2, _) = self.control_search(
            tune,
            pre,
            "quick_controls",
            control.clone(),
            None,
            72,
            4,
            false,
            threads,
            mode,
        )?;
        if v2 < value {
            control = c2;
            value = v2;
        }

        let (vt, key2, _) = self.local_sweep(pre, control.clone(), tune, value, 1)?;
        if vt < value {
            key = key2;
            tune = self.tune_for_key(key);
            value = vt;
            let (c3, v3, _) = self.control_search(
                tune,
                pre,
                "quick_controls",
                control.clone(),
                None,
                72,
                4,
                false,
                threads,
                mode,
            )?;
            if v3 < value {
                control = c3;
                value = v3;
            }
        }

        if fd_scan && self.optimizer.axes[0].len() > 1 {
            let fd_len = self.optimizer.axes[0].len();
            let mut fi: Vec<usize> = (0..fd_len).step_by(fd_step).collect();
            if fi.last().copied() != Some(fd_len - 1) {
                fi.push(fd_len - 1);
            }

            let nr_len = self.optimizer.axes[1].len();
            let mut ni = vec![key[1]];
            if nr_len > 1 {
                ni.push(0);
                ni.push(nr_len - 1);
            }
            ni.sort_by(|&a, &b| {
                self.optimizer.axes[1][a]
                    .partial_cmp(&self.optimizer.axes[1][b])
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            // Python builds nr_opts from a set of tune *values*, not indices.  Keep that exact
            // if a future tune axis ever contains duplicate values.
            ni.dedup_by(|a, b| self.optimizer.axes[1][*a] == self.optimizer.axes[1][*b]);

            let current_nr = key[1];
            let mut candidates: Vec<(f64, Key, Control)> = Vec::new();
            for &f in &fi {
                for &n in &ni {
                    let candidate_key = [f, n, key[2]];
                    let candidate_tune = self.tune_for_key(candidate_key);
                    let dyno = self.dyno_control(candidate_tune)?;
                    let mut starts = vec![dyno];
                    if n == current_nr {
                        starts.push(control.clone());
                    }
                    for start in starts {
                        let (c1, v1, _) = self.control_search(
                            candidate_tune,
                            pre,
                            "coord",
                            start,
                            None,
                            72,
                            4,
                            false,
                            threads,
                            mode,
                        )?;
                        candidates.push((v1, candidate_key, c1));
                    }
                }
            }
            candidates.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let mut seen: Vec<[f64; 3]> = Vec::new();
            for (_v1, candidate_key, c1) in candidates {
                if seen.len() >= top {
                    break;
                }
                let candidate_tune = self.tune_for_key(candidate_key);
                // Python de-duplicates the tune tuple itself after sorting, preserving the first
                // stable candidate for equal tune values.
                if seen.contains(&candidate_tune) {
                    continue;
                }
                seen.push(candidate_tune);
                let (c4, v4, _) = self.control_search(
                    candidate_tune,
                    pre,
                    "quick_controls",
                    c1,
                    None,
                    72,
                    4,
                    false,
                    threads,
                    mode,
                )?;
                if v4 < value {
                    value = v4;
                    key = candidate_key;
                    control = c4;
                }
            }
        }

        Ok(WarmScreenResult {
            value,
            key,
            launch: warm_launch,
            control,
            evals: self.evals(),
        })
    }

    /// Continue the production optimizer from an exact warm/screen solution.  This is the native
    /// counterpart of the `warm` branch in `build_search.full_pipeline`: fixed-point finalise,
    /// normal global scan + conditional re-finalise, then TP-extreme global scan + conditional
    /// re-finalise.  The same SearchContext is intentionally reused so cold+warm finalists share
    /// race caches and the sticky certificate-skip flag exactly like the Python Scenario owner.
    pub fn continue_warm(
        &self,
        value: f64,
        tune: [f64; 3],
        launch: Vec<i64>,
        control: Control,
        threads: usize,
        mode: Mode,
    ) -> Result<OptimizerRunResult, String> {
        if !value.is_finite() {
            return Err("finite warm value required".into());
        }
        if !self.tune_ok(tune)? {
            return Err("warm tune is outside the active tune domain".into());
        }
        let key = self.key_for_tune(tune)?;
        // Validate launch/control through the exact helpers before mutating search state.
        let _ = self.pre_for_launch(&launch)?;
        let _ = controls_from_key(&control, self.policy.frame_count)?;

        let initial_value = value;
        let state = NativeRunState {
            value,
            key,
            launch,
            control,
        };
        let (state, mut certified, mut finalize_iters) =
            self.finalize_native(state, 6, threads, mode)?;
        let mut rescue = Vec::new();
        let (state, c1, i1) =
            self.global_then_finalize(state, certified, false, threads, mode, &mut rescue)?;
        certified = c1;
        if i1 != 0 {
            finalize_iters = i1;
        }
        let (state, c2, i2) =
            self.global_then_finalize(state, certified, true, threads, mode, &mut rescue)?;
        certified = c2;
        if i2 != 0 {
            finalize_iters = i2;
        }

        let before_early = state.value;
        let mut state = self.early_shift_polish(state, threads, mode)?;
        if state.value < before_early {
            let (s, c, it) = self.finalize_native(state, 6, threads, mode)?;
            state = s;
            certified = c;
            finalize_iters = it;
        }
        if let Some((s, c, it)) = self.try_rescue(&state, rescue, threads, mode)? {
            state = s;
            certified = c;
            finalize_iters = it;
        }
        self.canonical_state(&mut state)?;
        Ok(OptimizerRunResult {
            value: state.value,
            key: state.key,
            launch: state.launch,
            control: state.control,
            certified_under_final: certified,
            evals: self.evals(),
            tune_stage_value: initial_value,
            finalize_iters,
        })
    }

    /// Execute the full finalist policy in one native owner.  `cold=false` is the historical
    /// already-piped finalist path and therefore requires a warm solution.  When both are present,
    /// warm continuation runs only when the incoming screen value is strictly better than the cold
    /// result; after continuation the final candidate also wins only on a strict improvement.
    /// Certificate-skip state is sticky across both attempts, matching Python Scenario semantics.
    pub fn optimize_pipeline(
        &self,
        warm: Option<(f64, [f64; 3], Vec<i64>, Control)>,
        cold: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<(OptimizerRunResult, bool, Option<OptimizerRunResult>), String> {
        // 2026-09-30ao: run the whole per-build pipeline inside the optimizer's pool, so inner
        // parallel steps (tune-axis prefetch, speculation) stay within `threads`.
        crate::pool::run(threads.max(1), || {
            self.optimize_pipeline_inner(warm, cold, None, threads, mode)
        })
    }

    /// `optimize_pipeline(warm, true, ..)` with the cold run's result `cold` already known (the
    /// persistent cold-pipeline cache, 2026-10-14).  A context carries only exact memo state from
    /// one search to the next, so the warm continuation gives the result it gives after a cold run
    /// on this context.
    pub fn optimize_pipeline_after_cold(
        &self,
        cold: OptimizerRunResult,
        warm: Option<(f64, [f64; 3], Vec<i64>, Control)>,
        threads: usize,
        mode: Mode,
    ) -> Result<(OptimizerRunResult, bool, Option<OptimizerRunResult>), String> {
        crate::pool::run(threads.max(1), || {
            self.optimize_pipeline_inner(warm, true, Some(cold), threads, mode)
        })
    }

    fn optimize_pipeline_inner(
        &self,
        warm: Option<(f64, [f64; 3], Vec<i64>, Control)>,
        cold: bool,
        precomputed: Option<OptimizerRunResult>,
        threads: usize,
        mode: Mode,
    ) -> Result<(OptimizerRunResult, bool, Option<OptimizerRunResult>), String> {
        if !cold && warm.is_none() {
            return Err("warm solution required when cold=false".into());
        }
        let mut best = if let Some(done) = precomputed {
            Some(done)
        } else if cold {
            Some(self.optimize_cold(threads, mode)?)
        } else {
            None
        };
        // Snapshot the cold result before a warm attempt can make certificate-skipped sticky.
        // This is the entry Python stores in the cold pipeline result cache.
        let cold_snapshot = best.clone();
        let mut warm_won = false;

        if let Some((warm_value, warm_tune, warm_launch, warm_control)) = warm {
            let should_run = best.as_ref().is_none_or(|b| warm_value < b.value);
            if should_run {
                let candidate = self.continue_warm(
                    warm_value,
                    warm_tune,
                    warm_launch,
                    warm_control,
                    threads,
                    mode,
                )?;
                if best.as_ref().is_none_or(|b| candidate.value < b.value) {
                    best = Some(candidate);
                    warm_won = true;
                }
            }
        }

        let mut out = best.ok_or_else(|| "optimizer pipeline produced no candidate".to_string())?;
        out.evals = self.evals();
        Ok((out, warm_won, cold_snapshot))
    }

    pub fn cache_count(&self) -> usize {
        self.store.lock().unwrap().cache_count()
    }

    pub fn tune_filter_active(&self) -> bool {
        self.optimizer.tune_filter_active()
    }

    pub fn neutral_tune(&self) -> [f64; 3] {
        self.optimizer.neutral_tune()
    }

    pub fn tune_ok(&self, tune: [f64; 3]) -> Result<bool, String> {
        self.optimizer.tune_ok(tune[0], tune[1], tune[2])
    }

    pub fn displayed_rating(&self, tune: [f64; 3]) -> Result<Option<GarageRating>, String> {
        self.optimizer.displayed_rating(tune[0], tune[1], tune[2])
    }

    pub fn dyno(&self, tune: [f64; 3]) -> Result<DynoRecord, String> {
        self.optimizer.dyno(tune[0], tune[1], tune[2])
    }

    pub fn launch_table(&self) -> (&[[f64; 5]], &[[i64; 3]]) {
        (&self.launch_pres, &self.launch_programs)
    }

    pub fn launch_geometry(&self) -> (i64, i64, i64, i64) {
        (
            self.launch_start,
            self.launch_period,
            self.launch_rmax,
            self.launch_kmax,
        )
    }

    fn key_for_tune(&self, tune: [f64; 3]) -> Result<Key, String> {
        if tune.iter().any(|v| !v.is_finite()) {
            return Err("finite tune required".into());
        }
        let mut key = [0usize; 3];
        for axis in 0..3 {
            key[axis] = self.optimizer.axes[axis]
                .iter()
                .position(|x| *x == tune[axis])
                .ok_or_else(|| format!("tune value {} is not on axis {axis}", tune[axis]))?;
        }
        Ok(key)
    }

    /// Shift margin: `control` with its shift inputs on the frames the car shifts on at tune
    /// `key` and green state `pre` - the same race, input for input (see
    /// `kernel::effective_shifts`).  Bounds and proofs take the inputs as a fixed schedule, so
    /// they are given this form.  Without a margin: `control`.
    fn canonical_control(
        &self,
        key: Key,
        pre: [f64; 5],
        control: Control,
    ) -> Result<Control, String> {
        if crate::kernel::shift_guard() == 0
            || control.is_empty()
            || control[..control.len() - 1].iter().any(Option::is_none)
        {
            return Ok(control);
        }
        let Some(eff) = self.race(pre, &control)?.effective_shifts(key)? else {
            return Ok(control);
        };
        let n = control.len() - 1;
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| control[i]);
        let mut out = control;
        for (rank, &i) in order.iter().enumerate() {
            out[i] = Some(eff[rank]);
        }
        Ok(out)
    }

    fn canonical_state(&self, state: &mut NativeRunState) -> Result<(), String> {
        if crate::kernel::shift_guard() > 0 {
            let pre = self.pre_for_launch(&state.launch)?;
            state.control =
                self.canonical_control(state.key, pre, std::mem::take(&mut state.control))?;
        }
        Ok(())
    }

    fn race(&self, pre: [f64; 5], control: &Control) -> Result<FixedRace, String> {
        let p = pre_from_key(&pre)?;
        let controls = controls_from_key(control, self.policy.frame_count)?;
        let mut car = self.optimizer.race_setup.car.clone();
        // a sprint goal's race ends with the goal speed (`Car::goal_sm`)
        car.goal_sm = crate::kernel::goal_sm(self.policy.metric);
        Ok(FixedRace {
            car,
            setup: self.optimizer.race_setup.tune_setup.clone(),
            axes: self.optimizer.axes.clone(),
            pre: p,
            controls,
            frame_count: self.policy.frame_count,
            dist: self.policy.distance,
            maxt: self.policy.max_time,
            metric: self.policy.metric,
            feasibility: None,
        })
    }

    fn race_filtered(&self, pre: [f64; 5], control: &Control) -> Result<FixedRace, String> {
        let mut race = self.race(pre, control)?;
        if self.tune_filter_active() {
            race.feasibility = Some(self.optimizer.clone());
        }
        Ok(race)
    }

    /// The most human launch program for a delivered solution (2026-10-16): among the programs
    /// from idle with up to five segments (`prerace::launch_candidates`), in their order of
    /// preference, the first one whose race under the delivered tune and controls has bit for bit
    /// the delivered value, re-checked by an exact replay; otherwise the delivered program.  Only
    /// the launch path changes, never the value: the search keeps its own launch table, and many
    /// green states give the same race, so a simpler path (straight up from idle, or the throttle
    /// held as long as possible and the engine left to rev down) often exists.  Only green states
    /// within `HUMANIZE_RPM_WINDOW` of the delivered one are raced.
    pub fn humanize_launch(
        &self,
        tune: [f64; 3],
        launch: &[i64],
        control: &Control,
        threads: usize,
        mode: Mode,
    ) -> Result<Vec<i64>, String> {
        let Some(&code) = launch.first() else {
            return Err("launch must have three or five segments".into());
        };
        let value = self.replay_solution(tune, launch, control.clone())?;
        if !value.is_finite() {
            return Ok(launch.to_vec());
        }
        let (lk, phase) = crate::kernel::split_launch(code);
        let rs = &self.optimizer.race_setup;
        let mut plain = launch.to_vec();
        plain[0] = phase;
        let grid = crate::kernel::car_grid(&rs.car);
        let current =
            crate::prerace::launch_candidate(&rs.pre_car, self.launch_start, &plain, grid)
                .map(|c| c.rank(lk));
        let (rmax, kmax) = rs.launch_bounds(240, 60);
        // races with the same value lie within a fraction of an RPM of each other
        let rpm = self.pre_for_launch(launch)?[0];
        let window = (rpm - HUMANIZE_RPM_WINDOW) as f32..=(rpm + HUMANIZE_RPM_WINDOW) as f32;
        let cands: Vec<crate::prerace::LaunchCandidate> = crate::prerace::launch_candidates(
            &rs.pre_car,
            self.launch_start,
            self.launch_period,
            rmax,
            kmax,
            HUMANIZE_EXTRA,
            window,
            lk,
            grid,
        )
        .into_iter()
        // sorted by rank: only programs preferred to the delivered one
        .take_while(|c| current.as_ref().is_none_or(|r| c.rank(lk) < *r))
        .collect();
        for chunk in cands.chunks(HUMANIZE_BATCH) {
            let pres: Vec<[f64; 5]> = chunk
                .iter()
                .map(|c| launch_key(c.pre, lk, rs.pre_car.dt))
                .collect();
            let vals = self.run_pres(tune, &pres, control.clone(), None, threads, mode)?;
            for (c, v) in chunk.iter().zip(vals) {
                if v.to_bits() != value.to_bits() {
                    continue;
                }
                let mut program = c.program.clone();
                program[0] = crate::kernel::join_launch(lk, program[0]);
                if self
                    .replay_solution(tune, &program, control.clone())?
                    .to_bits()
                    == value.to_bits()
                {
                    return Ok(program);
                }
            }
        }
        Ok(launch.to_vec())
    }

    /// Exact replay of a delivered optimizer solution through this native context.
    pub fn replay_solution(
        &self,
        tune: [f64; 3],
        launch: &[i64],
        control: Control,
    ) -> Result<f64, String> {
        let pre = self.pre_for_launch(launch)?;
        self.run_control(tune, pre, control)
    }

    pub fn run_control(
        &self,
        tune: [f64; 3],
        pre: [f64; 5],
        control: Control,
    ) -> Result<f64, String> {
        if !self.tune_ok(tune)? {
            return Ok(f64::INFINITY);
        }
        let key = self.key_for_tune(tune)?;
        let race = self.race(pre, &control)?;
        let (value, missed) = self
            .store
            .lock()
            .unwrap()
            .run_control(race, pre, key, control)?;
        self.add_evals(usize::from(missed));
        Ok(value)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn batch_controls(
        &self,
        tune: [f64; 3],
        pre: [f64; 5],
        base: Control,
        vary: &[usize],
        candidates: &[Control],
        threads: usize,
        mode: Mode,
    ) -> Result<Vec<f64>, String> {
        if !self.tune_ok(tune)? {
            return Ok(vec![f64::INFINITY; candidates.len()]);
        }
        let key = self.key_for_tune(tune)?;
        let race = self.race(pre, &base)?;
        let (values, misses) = self
            .store
            .lock()
            .unwrap()
            .batch_controls(race, pre, key, &base, vary, candidates, threads, mode)?;
        self.add_evals(misses);
        Ok(values)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn control_search(
        &self,
        tune: [f64; 3],
        pre: [f64; 5],
        method: &str,
        control: Control,
        best: Option<f64>,
        span: i32,
        step: i32,
        pairwise: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<(Control, f64, bool), String> {
        if !self.tune_ok(tune)? {
            return Ok((control, f64::INFINITY, false));
        }
        let key = self.key_for_tune(tune)?;
        let race = self.race(pre, &control)?;
        let (control, value, improved, misses) = self.store.lock().unwrap().control_search(
            race, pre, key, method, control, best, span, step, pairwise, threads, mode,
        )?;
        self.add_evals(misses);
        Ok((control, value, improved))
    }

    /// `cut`: the caller only uses the smallest value (`Some(INFINITY)`), or only values below
    /// an incumbent (`Some(incumbent)`); other states may then report a lower bound above the
    /// smallest value / at or above the incumbent instead of their value (`sweep::PresCut`).
    pub fn run_pres(
        &self,
        tune: [f64; 3],
        pres: &[[f64; 5]],
        control: Control,
        cut: Option<f64>,
        threads: usize,
        mode: Mode,
    ) -> Result<Vec<f64>, String> {
        if pres.is_empty() {
            return Ok(Vec::new());
        }
        if !self.tune_ok(tune)? {
            return Ok(vec![f64::INFINITY; pres.len()]);
        }
        let key = self.key_for_tune(tune)?;
        let race = self.race(pres.first().copied().unwrap_or([0.0; 5]), &control)?;
        let tune = race.tune(key)?;
        let controls = controls_from_key(&control, self.policy.frame_count)?;
        let mut pp = Vec::with_capacity(pres.len());
        for pre in pres {
            pp.push(pre_from_key(pre)?);
        }
        let (memo, cut) = {
            let st = self.store.lock().unwrap();
            let cut = cut.and_then(|inc| st.pres_cut(&race, key, &pres[0], &controls, inc, mode));
            (st.pres_memo.clone(), cut)
        };
        let out = sweep::run_pres_memo(
            &memo,
            &race.car,
            &tune,
            &pp,
            &controls,
            self.policy.distance,
            self.policy.max_time,
            self.policy.metric,
            threads,
            mode,
            cut.as_ref(),
        );
        // Launch-table/pre-state batch races intentionally bypass the shared store and are counted
        // on every call, matching Python `Racer.many` and the existing native pipeline contract.
        self.add_evals(pres.len());
        let out: Vec<f64> = out
            .into_iter()
            .map(|v| v.unwrap_or(f64::INFINITY))
            .collect();
        if crate::race_cache::free_verify() {
            // diagnostics: launch-table values against the control-free bound of the tune
            let store = self.store.lock().unwrap();
            store.free_check_values(&race, key, &pres[0], &out)?;
        }
        Ok(out)
    }

    pub fn seed_search(
        &self,
        pre: [f64; 5],
        control: Control,
        passes: i64,
        stride: i64,
        radius: i64,
    ) -> Result<SeedResult, String> {
        let race = self.race(pre, &control)?;
        let mut out = pipeline::seed(race.clone(), passes, stride, radius)?;
        self.add_evals(out.evaluated.len());
        if self.tune_filter_active() {
            let mut coarse = race;
            match self.best_feasible_seed(&mut coarse, &mut out.evaluated)? {
                Some((value, key)) => {
                    out.value = value;
                    out.key = key;
                }
                None => return Err("no EVO-feasible tune found for this build".into()),
            }
        }
        Ok(out)
    }

    pub fn local_sweep(
        &self,
        pre: [f64; 5],
        control: Control,
        tune: [f64; 3],
        best: f64,
        passes: i64,
    ) -> Result<(f64, Key, Vec<Key>), String> {
        let key = self.key_for_tune(tune)?;
        let race = self.race_filtered(pre, &control)?;
        let (value, key, misses, visited) = self
            .store
            .lock()
            .unwrap()
            .local(race, pre, control, key, best, passes)?;
        self.add_evals(misses);
        Ok((value, key, visited))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn adapted_descent(
        &self,
        pre: [f64; 5],
        control: Control,
        tune: [f64; 3],
        best: f64,
        offsets: &[i32],
        top: usize,
        max_rounds: usize,
        threads: usize,
        mode: Mode,
    ) -> Result<AdaptedResult, String> {
        let key = self.key_for_tune(tune)?;
        let race = self.race_filtered(pre, &control)?;
        let out = self.store.lock().unwrap().adapted_descent(
            race, pre, key, control, best, offsets, top, max_rounds, &self.dyno, threads, mode,
        )?;
        self.add_evals(out.misses);
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn global_adapted_scan(
        &self,
        pre: [f64; 5],
        control: Control,
        tune: [f64; 3],
        best: f64,
        launch: Vec<i64>,
        fd_step: usize,
        top: usize,
        tp_extremes: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<GlobalResult, String> {
        let key = self.key_for_tune(tune)?;
        let race = self.race_filtered(pre, &control)?;
        let out = self.store.lock().unwrap().global_adapted_scan(
            race,
            pre,
            key,
            control,
            best,
            launch,
            fd_step,
            top,
            tp_extremes,
            &self.dyno,
            &self.launch_pres,
            &self.launch_programs,
            threads,
            mode,
        )?;
        self.add_evals(out.evals);
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn refine_fast2_rounds(
        &self,
        pre: [f64; 5],
        control: Control,
        tune: [f64; 3],
        best: f64,
        launch: Vec<i64>,
        max_rounds: usize,
        threads: usize,
        mode: Mode,
    ) -> Result<Refine2RoundsResult, String> {
        let key = self.key_for_tune(tune)?;
        let race = self.race_filtered(pre, &control)?;
        let out = self.store.lock().unwrap().refine_fast2_rounds(
            race,
            pre,
            key,
            control,
            best,
            launch,
            max_rounds,
            &self.dyno,
            &self.launch_pres,
            &self.launch_programs,
            threads,
            mode,
        )?;
        self.add_evals(out.evals);
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn refine_fast2_finish(
        &self,
        pre: [f64; 5],
        control: Control,
        tune: [f64; 3],
        best: f64,
        launch: Vec<i64>,
        certified_adopted: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<Refine2FinishResult, String> {
        let key = self.key_for_tune(tune)?;
        let race = self.race_filtered(pre, &control)?;
        let out = self.store.lock().unwrap().refine_fast2_finish(
            race,
            pre,
            key,
            control,
            best,
            launch,
            certified_adopted,
            &self.launch_pres,
            &self.launch_programs,
            threads,
            mode,
        )?;
        self.add_evals(out.evals);
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finalize_search_pass(
        &self,
        pre: [f64; 5],
        control: Control,
        tune: [f64; 3],
        best: f64,
        launch: Vec<i64>,
        window: i64,
        extra: i64,
        threads: usize,
        mode: Mode,
    ) -> Result<FinalizePassResult, String> {
        let key = self.key_for_tune(tune)?;
        let race = self.race_filtered(pre, &control)?;
        let pc = self.optimizer.race_setup.pre_car;
        let fields = [
            pc.idle as f64,
            pc.redline as f64,
            pc.rev_rate as f64,
            pc.rev_limiter_time as f64,
            pc.dt as f64,
        ];
        let out = self.store.lock().unwrap().finalize_search_pass(
            race,
            pre,
            key,
            control,
            best,
            launch,
            &self.launch_pres,
            &self.launch_programs,
            fields,
            self.launch_start,
            self.launch_period,
            window,
            extra,
            threads,
            mode,
        )?;
        self.add_evals(out.evals);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_metric_contract() {
        for metric in [0, 1, 3, 4, 5, 6] {
            assert!(valid_metric(metric));
        }
        for metric in [-1, 2, 7, 99] {
            assert!(!valid_metric(metric));
        }
    }

    #[test]
    fn pre_bool_key_is_numeric_zero_one() {
        assert_eq!(
            pre_key((1.0, -1.0, false, true, 0.5)),
            [1.0, -1.0, 0.0, 1.0, 0.5]
        );
    }
}
