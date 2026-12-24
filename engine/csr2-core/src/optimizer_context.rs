//! Persistent optimizer-facing context above `BuiltCar`/`RaceSetup`.
//!
//! This boundary moves tune-domain construction, automatic dyno setup and displayed PP/EVO
//! feasibility out of Python `Scenario`/`Sim`.  It deliberately owns only immutable build/search
//! policy plus deterministic caches; higher-level search orchestration remains a later migration.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::car_repository::BuiltCar;
use crate::kernel::{Pre, Tune};
use crate::race_setup::RaceSetup;
use crate::shift_table;
use crate::sweep::{self, DynoResult};

const QUARTER_MILE: f64 = 402.32501220703125;
const HALF_MILE: f64 = 804.6500244140625;
const BIG_FRAMES: i32 = 1 << 30;
const CATEGORY_COUNT: usize = crate::fusion::CATEGORY_COUNT;

/// `OptimizerContext::goal_dyno_value`: the goal value (None when not reached), the shift frames
/// and the nitrous frame of the dyno run.
pub type GoalDyno = (Option<f64>, Vec<i32>, Option<i32>);

/// User limits on the tune search (2026-10-01ay, Web UI): inclusive slider-tick ranges per axis
/// `[final drive (200..=500 = 2.00..5.00), nitrous (0..=100), tyre pressure (0..=100)]`.
/// `None` = full axis.  Limits only narrow an UNLOCKED axis; a locked slider keeps its fixed value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TuneLimits {
    pub ticks: [Option<(i32, i32)>; 3],
}

impl TuneLimits {
    pub fn is_empty(&self) -> bool {
        self.ticks.iter().all(Option::is_none)
    }
}

/// Whether tuning is allowed at all plus optional per-axis limits.  `bool` converts to an
/// unlimited scope so existing callers are unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TuneScope {
    pub allowed: bool,
    pub limits: TuneLimits,
}

impl From<bool> for TuneScope {
    fn from(allowed: bool) -> Self {
        Self {
            allowed,
            limits: TuneLimits::default(),
        }
    }
}

pub const AXIS_TICKS: [(i32, i32); 3] = [(200, 500), (0, 100), (0, 100)];
pub const AXIS_NAMES: [&str; 3] = ["final_drive", "nitrous", "tyre_pressure"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TuningCriterion {
    pub tuning_type: i32,
    pub upgrade_type: usize,
    pub upgrade_stage: i32,
}

#[derive(Clone, Debug)]
pub struct RatingConfig {
    pub quarter_times: [f32; 9],
    pub half_times: [f32; 9],
    pub evo_multipliers: [f32; 5],
}

/// Immutable optimizer metadata decoded once by the native car-data repository.
/// Keeping this beside the Rust-owned source assets removes the migration-era Python packing of
/// CarTuningData/PhysicsMetadata from every process that constructs an optimizer context.
#[derive(Clone, Debug)]
pub struct OptimizerMetadata {
    pub criteria: Vec<TuningCriterion>,
    pub rating: RatingConfig,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GarageRating {
    pub pp: i32,
    pub evo: i32,
    pub distance: &'static str,
    pub quarter_pp: i32,
    pub half_pp: i32,
    pub quarter_evo: i32,
    pub half_evo: i32,
    pub reference_quarter_time: f32,
    pub reference_half_time: f32,
    pub tuned_quarter_time: f32,
    pub tuned_half_time: f32,
}

#[derive(Clone, Debug)]
pub struct DynoRecord {
    pub quarter: Option<f64>,
    pub half: Option<f64>,
    pub shifts: Vec<i32>,
    pub nos_frame: Option<i32>,
}

impl From<DynoResult> for DynoRecord {
    fn from(v: DynoResult) -> Self {
        Self {
            quarter: v.quarter,
            half: v.half,
            shifts: v.shifts,
            nos_frame: v.nos_frame,
        }
    }
}

#[inline]
fn tune_key(fd: f64, nr: f64, tp: f64) -> [u32; 3] {
    [
        (fd as f32).to_bits(),
        (nr as f32).to_bits(),
        (tp as f32).to_bits(),
    ]
}

#[inline]
fn tick_to_f64(tick: i32) -> f64 {
    // Python `tick_to_f32`: binary64 integer division, then explicit binary32 narrowing.
    ((tick as f64 / 100.0) as f32) as f64
}

#[inline]
fn native_fitted_level(stage: i32) -> i32 {
    (stage + 1).max(0)
}

#[inline]
fn clamp_final_drive(fd: f64) -> f64 {
    // Sim.__init__: max(2.0, min(5.0, requested_fd)) in binary64.  Do not narrow an
    // authored default ratio to f32 before this clamp; the shift calculator performs its own
    // f32 narrowing after the effective ratio has been selected.
    if fd < 2.0 {
        2.0
    } else if fd > 5.0 {
        5.0
    } else {
        fd
    }
}

fn round_ties_even_i32(x: f32) -> i32 {
    // Inputs here are finite and comfortably inside i32.  Python/C# convert the exact f32 to
    // binary64 and apply midpoint-to-even.  Work from floor so negative half-ties are correct too.
    let xf = x as f64;
    let lo = xf.floor();
    let frac = xf - lo;
    let rounded = if frac < 0.5 {
        lo
    } else if frac > 0.5 {
        lo + 1.0
    } else {
        let i = lo as i64;
        if i & 1 == 0 { lo } else { lo + 1.0 }
    };
    rounded as i32
}

fn performance_index_float(time_seconds: f32, table: &[f32; 9]) -> f32 {
    let t = time_seconds;
    let mut chosen: Option<(f32, f32, f32)> = None;
    for i in (0usize..=7usize).rev() {
        if table[i] >= t {
            chosen = Some((table[i], table[i + 1], ((i + 2) as f32) * 100.0f32));
            break;
        }
    }
    let (t_lo, t_hi, p_hi) = chosen.unwrap_or((20.0f32, table[0], 100.0f32));
    let span = t_lo - t_hi;
    let offset = t - t_hi;
    let per_minus_100 = span / -100.0f32;
    let interpolated = offset / per_minus_100;
    let value = p_hi + interpolated;
    let capped = value.min(1000.0f32);
    if value >= 0.0f32 { capped } else { 0.0f32 }
}

fn evolution_index(reference: f32, tuned: f32, multiplier: f32) -> i32 {
    let delta = reference - tuned;
    let scaled = delta * 100.0f32;
    let scaled = scaled * multiplier;
    round_ties_even_i32(scaled)
}

fn nearest(axis: &[f64], want: f64) -> f64 {
    let mut best = axis[0];
    let mut dist = (best - want).abs();
    for &x in &axis[1..] {
        let d = (x - want).abs();
        if d < dist {
            best = x;
            dist = d;
        }
    }
    best
}

fn axes_for(
    stages: &[i32; CATEGORY_COUNT],
    criteria: &[TuningCriterion],
    base_final_drive: f64,
    scope: TuneScope,
) -> Result<[Vec<f64>; 3], String> {
    let unlocked = |tuning_type: i32| -> bool {
        if !scope.allowed {
            return false;
        }
        criteria
            .iter()
            .find(|c| c.tuning_type == tuning_type)
            .is_some_and(|c| {
                c.upgrade_type < CATEGORY_COUNT
                    && c.upgrade_stage <= native_fitted_level(stages[c.upgrade_type])
            })
    };
    let axis = |a: usize| -> Result<Vec<f64>, String> {
        let (lo, hi) = AXIS_TICKS[a];
        let (lo, hi) = match scope.limits.ticks[a] {
            None => (lo, hi),
            Some((l, h)) => (lo.max(l), hi.min(h)),
        };
        if lo > hi {
            return Err(format!(
                "tune_limits.{} leaves no legal value",
                AXIS_NAMES[a]
            ));
        }
        Ok((lo..=hi).map(tick_to_f64).collect())
    };
    let fd = if unlocked(1) {
        axis(0)?
    } else {
        vec![(base_final_drive as f32) as f64]
    };
    let nr = if unlocked(2) {
        axis(1)?
    } else {
        vec![(0.5f32) as f64]
    };
    let tp = if unlocked(5) {
        axis(2)?
    } else {
        vec![(0.5f32) as f64]
    };
    Ok([fd, nr, tp])
}

fn shift_table_for(build: &BuiltCar, fd: f64, initial: Option<&[f64]>) -> Result<Vec<f32>, String> {
    let torque = build
        .build
        .torque
        .as_ref()
        .ok_or_else(|| format!("{} has no sampled torque curve", build.template.crdb))?;
    let fields = [
        torque.max_x as f64,
        torque.min_x as f64,
        build.build.physics_redline_rpm,
        0.0f64,
        build.template.wheel_radius,
        clamp_final_drive(fd),
    ];
    let values: Vec<f64> = torque.values.iter().map(|&x| x as f64).collect();
    Ok(
        shift_table::optimal_shift_mph(&fields, &build.build.gear_ratios, &values, initial)?
            .into_iter()
            .map(|x| x as f32)
            .collect(),
    )
}

/// The automatic dyno run of one tune.  `track_condition`: under the request's track condition
/// (the race-side seed of the search); false for the game's garage figures (PP, EVO and the game
/// dyno), which never see one (2026-11-27: they were computed under the condition before).
#[allow(clippy::too_many_arguments)]
fn dyno_for(
    build: &BuiltCar,
    weights: &[f64],
    stock_table: &[f64],
    fd: f64,
    nr: f64,
    tp: f64,
    distance: f64,
    max_time: f64,
    track_condition: bool,
) -> Result<DynoRecord, String> {
    let mut car = build.kernel_car(0.0, 1.0, 1.0, 1.0, 0.0)?;
    if !track_condition {
        car.weather = None;
    }
    let setup = build.tune_setup(weights.to_vec())?;
    let constants = setup.constants(fd, nr, tp)?;
    let tune = Tune::from_values(car.ngears, &constants)?;
    let initial = if stock_table.len() == build.build.gear_ratios.len() {
        Some(stock_table)
    } else {
        None
    };
    let table = shift_table_for(build, fd, initial)?;
    let pre = Pre {
        rpm: build.build.optimal_launch_rpm as f32,
        rev_timer: -1.0f32,
        launched: false,
        engaged: false,
        held: 0.0f32,
        launch_frame: 0,
    };
    Ok(sweep::dyno(
        &car, &tune, &pre, &table, 60.0f32, BIG_FRAMES, distance, max_time,
    )
    .into())
}

/// Inputs of the game's automatic dyno at one tune (same construction as `dyno_for`, without a
/// track condition, as in the garage), for the result report's detailed dyno trace (2026-10-01ay).
pub(crate) fn dyno_inputs(
    build: &BuiltCar,
    weights: &[f64],
    stock_table: &[f64],
    fd: f64,
    nr: f64,
    tp: f64,
) -> Result<(crate::kernel::Car, Tune, Pre, Vec<f32>), String> {
    let mut car = build.kernel_car(0.0, 1.0, 1.0, 1.0, 0.0)?;
    car.weather = None;
    let setup = build.tune_setup(weights.to_vec())?;
    let constants = setup.constants(fd, nr, tp)?;
    let tune = Tune::from_values(car.ngears, &constants)?;
    let initial = if stock_table.len() == build.build.gear_ratios.len() {
        Some(stock_table)
    } else {
        None
    };
    let table = shift_table_for(build, fd, initial)?;
    let pre = Pre {
        rpm: build.build.optimal_launch_rpm as f32,
        rev_timer: -1.0f32,
        launched: false,
        engaged: false,
        held: 0.0f32,
        launch_frame: 0,
    };
    Ok((car, tune, pre, table))
}

pub struct OptimizerContext {
    pub race_setup: RaceSetup,
    pub axes: [Vec<f64>; 3],
    pub tier1: i32,
    pub(crate) weights: Vec<f64>,
    pub(crate) actual: BuiltCar,
    rating: RatingConfig,
    pub(crate) stock_shift_table: Vec<f64>,
    reference_times: (f32, f32),
    evo_min: Option<i32>,
    evo_max: Option<i32>,
    dyno_cache: Mutex<HashMap<[u32; 3], DynoRecord>>,
    rating_cache: Mutex<HashMap<[u32; 3], Option<GarageRating>>>,
}

impl OptimizerContext {
    /// The input grid of the races of this context (`kernel::car_grid`; None = every frame).
    pub fn set_input_grid(&mut self, grid: Option<i32>) {
        self.race_setup.car.input_phase = grid.map_or(-1, |p| p.rem_euclid(2) as i8);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        actual: BuiltCar,
        reference: BuiltCar,
        stock: BuiltCar,
        weights: Vec<f64>,
        criteria: Vec<TuningCriterion>,
        rating: RatingConfig,
        tuning_allowed: impl Into<TuneScope>,
        evo_min: Option<i32>,
        evo_max: Option<i32>,
    ) -> Result<Self, String> {
        if !(1..=5).contains(&actual.template.tier1) {
            return Err("normalised CSR2 tier must be in 1..5".into());
        }
        if actual.template.crdb != reference.template.crdb
            || actual.template.crdb != stock.template.crdb
        {
            return Err("optimizer context builds must belong to the same car".into());
        }
        let race_setup = actual.race_setup(weights.clone(), 0.0, 1.0, 1.0, 1.0, 0.0)?;
        let axes = axes_for(
            &actual.fitted_stages,
            &criteria,
            actual.build.final_drive,
            tuning_allowed.into(),
        )?;

        // Builder.stock_shift_table: stock build, stock final drive, fresh zero-initialised table.
        let stock_shift_table: Vec<f64> = shift_table_for(&stock, stock.build.final_drive, None)?
            .into_iter()
            .map(|x| x as f64)
            .collect();

        // DisplayedGarageRatingService reference: SAME fitted stages without fusions, at that
        // build's own default final drive and neutral NOS/tyres, max_time=30 s.
        let ref_dyno = dyno_for(
            &reference,
            &weights,
            &stock_shift_table,
            (reference.build.final_drive as f32) as f64,
            (0.5f32) as f64,
            (0.5f32) as f64,
            HALF_MILE,
            30.0,
            false,
        )?;
        let reference_times = match (ref_dyno.quarter, ref_dyno.half) {
            (Some(q), Some(h)) => (q as f32, h as f32),
            _ => return Err("reference automatic dyno did not finish quarter/half mile".into()),
        };

        Ok(Self {
            race_setup,
            axes,
            tier1: actual.template.tier1,
            weights,
            actual,
            rating,
            stock_shift_table,
            reference_times,
            evo_min,
            evo_max,
            dyno_cache: Mutex::new(HashMap::new()),
            rating_cache: Mutex::new(HashMap::new()),
        })
    }

    /// Automatic-dyno inputs at a tune (report only).
    pub(crate) fn dyno_inputs(
        &self,
        fd: f64,
        nr: f64,
        tp: f64,
    ) -> Result<(crate::kernel::Car, Tune, Pre, Vec<f32>), String> {
        dyno_inputs(
            &self.actual,
            &self.weights,
            &self.stock_shift_table,
            fd,
            nr,
            tp,
        )
    }

    /// Base (untuned) nitrous horsepower and duration of the fitted build.
    pub fn base_nitrous(&self) -> (f64, f64) {
        (self.actual.build.nitrous_hp, self.actual.build.nitrous_time)
    }

    pub fn neutral_tune(&self) -> [f64; 3] {
        [
            nearest(&self.axes[0], self.actual.build.final_drive),
            nearest(&self.axes[1], 0.5),
            nearest(&self.axes[2], 0.5),
        ]
    }

    pub fn dyno(&self, fd: f64, nr: f64, tp: f64) -> Result<DynoRecord, String> {
        let key = tune_key(fd, nr, tp);
        if let Some(hit) = self.dyno_cache.lock().unwrap().get(&key).cloned() {
            return Ok(hit);
        }
        // Scenario.dyno/native_dyno uses max_time=60 s and asks for a goal-specific distance.
        // Running half mile captures both quarter/half anchors in one exact pass; callers select.
        let out = dyno_for(
            &self.actual,
            &self.weights,
            &self.stock_shift_table,
            fd,
            nr,
            tp,
            HALF_MILE,
            60.0,
            true,
        )?;
        self.dyno_cache.lock().unwrap().insert(key, out.clone());
        Ok(out)
    }

    pub fn displayed_rating(
        &self,
        fd: f64,
        nr: f64,
        tp: f64,
    ) -> Result<Option<GarageRating>, String> {
        let key = tune_key(fd, nr, tp);
        if let Some(hit) = self.rating_cache.lock().unwrap().get(&key).cloned() {
            return Ok(hit);
        }
        let d = dyno_for(
            &self.actual,
            &self.weights,
            &self.stock_shift_table,
            fd,
            nr,
            tp,
            HALF_MILE,
            30.0,
            false,
        )?;
        let Some(tq64) = d.quarter else {
            self.rating_cache.lock().unwrap().insert(key, None);
            return Ok(None);
        };
        let Some(th64) = d.half else {
            self.rating_cache.lock().unwrap().insert(key, None);
            return Ok(None);
        };
        let tuned_q = tq64 as f32;
        let tuned_h = th64 as f32;
        let (ref_q, ref_h) = self.reference_times;
        let quarter_pp =
            round_ties_even_i32(performance_index_float(ref_q, &self.rating.quarter_times));
        let half_pp = round_ties_even_i32(performance_index_float(ref_h, &self.rating.half_times));
        let raw_tier = (self.tier1 - 1) as usize;
        let mult = self.rating.evo_multipliers[raw_tier];
        let quarter_evo = evolution_index(ref_q, tuned_q, mult);
        let half_evo = evolution_index(ref_h, tuned_h, mult);
        let (pp, evo, distance) = if self.tier1 <= 3 {
            (quarter_pp, quarter_evo, "quarter_mile")
        } else {
            (half_pp, half_evo, "half_mile")
        };
        let out = Some(GarageRating {
            pp,
            evo,
            distance,
            quarter_pp,
            half_pp,
            quarter_evo,
            half_evo,
            reference_quarter_time: ref_q,
            reference_half_time: ref_h,
            tuned_quarter_time: tuned_q,
            tuned_half_time: tuned_h,
        });
        self.rating_cache.lock().unwrap().insert(key, out.clone());
        Ok(out)
    }

    pub fn tune_filter_active(&self) -> bool {
        self.evo_min.is_some() || self.evo_max.is_some()
    }

    pub fn tune_ok(&self, fd: f64, nr: f64, tp: f64) -> Result<bool, String> {
        if self.evo_min.is_none() && self.evo_max.is_none() {
            return Ok(true);
        }
        let Some(r) = self.displayed_rating(fd, nr, tp)? else {
            return Ok(false);
        };
        Ok(self.evo_min.is_none_or(|lo| r.evo >= lo) && self.evo_max.is_none_or(|hi| r.evo <= hi))
    }

    pub fn displayed_pp(&self) -> Result<i32, String> {
        let [fd, nr, tp] = self.neutral_tune();
        self.displayed_rating(fd, nr, tp)?
            .map(|r| r.pp)
            .ok_or_else(|| "neutral tune has no displayable garage rating".into())
    }

    pub fn reference_times(&self) -> (f32, f32) {
        self.reference_times
    }

    pub fn goal_dyno_value(
        &self,
        fd: f64,
        nr: f64,
        tp: f64,
        distance: f64,
    ) -> Result<GoalDyno, String> {
        let d = if distance == HALF_MILE {
            self.dyno(fd, nr, tp)?
        } else {
            dyno_for(
                &self.actual,
                &self.weights,
                &self.stock_shift_table,
                fd,
                nr,
                tp,
                distance,
                60.0,
                true,
            )?
        };
        let time = if distance == QUARTER_MILE {
            d.quarter
        } else {
            d.half
        };
        Ok((time, d.shifts, d.nos_frame.filter(|&x| x > 0)))
    }
}

impl crate::pipeline::TuneFeasibility for OptimizerContext {
    fn tune_ok(&self, tune: [f64; 3]) -> Result<bool, String> {
        OptimizerContext::tune_ok(self, tune[0], tune[1], tune[2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_match_expected_f32_bits() {
        assert_eq!((tick_to_f64(200) as f32).to_bits(), 2.0f32.to_bits());
        assert_eq!(
            (tick_to_f64(333) as f32).to_bits(),
            (3.33f64 as f32).to_bits()
        );
        assert_eq!((tick_to_f64(50) as f32).to_bits(), 0.5f32.to_bits());
    }

    #[test]
    fn final_drive_clamp_matches_sim_contract() {
        assert_eq!(clamp_final_drive(1.75), 2.0);
        assert_eq!(clamp_final_drive(2.0), 2.0);
        assert_eq!(clamp_final_drive(4.35), 4.35);
        assert_eq!(clamp_final_drive(5.0), 5.0);
        assert_eq!(clamp_final_drive(5.56), 5.0);
    }

    #[test]
    fn ties_even_matches_rating_contract() {
        assert_eq!(round_ties_even_i32(100.5), 100);
        assert_eq!(round_ties_even_i32(101.5), 102);
        assert_eq!(round_ties_even_i32(-1.5), -2);
        assert_eq!(round_ties_even_i32(-2.5), -2);
    }
}
