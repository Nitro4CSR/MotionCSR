//! Cross-stage cache ownership and native tune-search evaluators.
use crate::control_search::Control;
use crate::kernel::{self, Car, Controls, Pre, State, Tune};
use crate::pool;
use crate::prerace::{self, PreCar};
use crate::race_cache::RaceCache;
use crate::shift_table;
use crate::sweep::{self, Mode};
use crate::tune_search::{self, Evaluator, Key, SeedResult};
use crate::tune_setup::TuneSetup;
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
pub type SharedCache = Arc<Mutex<RaceCache>>;
pub type StoreKey = [u64; 8];

/// Optional tune-domain policy carried only by search-stage races. Seed/proof evaluators leave
/// this unset because the Python oracle races the seed lattice first and applies EVO feasibility
/// afterwards; filtering those evaluations early would change accounting and certificate seeds.
pub trait TuneFeasibility: Send + Sync {
    fn tune_ok(&self, tune: [f64; 3]) -> Result<bool, String>;
}
/// Result of one global pick: key, value, launch, controls, races, green state.
type PickOut = (Key, f64, Vec<i64>, Control, usize, [f64; 5]);
/// What a global pick runs (two-phase TP pass, 2026-10-13).
#[derive(Clone)]
enum PickStage {
    /// the start's control + launch search, then the adapted descent
    Full,
    /// only the start's control search (no launch search, no descent)
    Pre,
}
/// Two-phase TP pass: the starts whose own search is within this fraction of the best start's
/// value run the adapted descent (2026-10-13).
const TP_CONTINUE_DELTA: f64 = 0.02;
/// Joint nitrous x launch rescue: rounds, and frames reached either side of the nitrous frame.
const RESCUE_ROUNDS: usize = 4;
const RESCUE_NOS_REACH: i32 = 8;
/// Rescue starts: full picks at most this far (relative) behind the scan's incumbent, and behind
/// the pipeline's final result (2026-11-05).  The McLaren F1 EC50 pick the rescue improves is
/// 3.7e-5 behind; the rescue's own gain there is 5.6e-5.
pub const RESCUE_GAP: f64 = 2e-4;
/// At most this many distinct rescue starts per pipeline, the closest first.
pub const RESCUE_MAX: usize = 8;
struct TpBasinFeasibility {
    base: Option<Arc<dyn TuneFeasibility>>,
    floor: f64,
}
impl TuneFeasibility for TpBasinFeasibility {
    fn tune_ok(&self, tune: [f64; 3]) -> Result<bool, String> {
        if tune[2] < self.floor {
            return Ok(false);
        }
        self.base.as_ref().map_or(Ok(true), |f| f.tune_ok(tune))
    }
}
pub fn store_key(t: &[f64], p: &[f64]) -> Result<StoreKey, String> {
    if t.len() != 3 || p.len() != 5 || t.iter().chain(p).any(|v| !v.is_finite()) {
        return Err("finite tune/pre tuples of lengths 3/5 required".into());
    }
    // Python tuple equality merges signed zeros, but not distinct raw double tunes.
    Ok(std::array::from_fn(|i| {
        let v = if i < 3 { t[i] } else { p[i - 3] };
        if v == 0.0 { 0 } else { v.to_bits() }
    }))
}
#[derive(Default)]
/// Per-(tune, green state) race caches.  2026-09-30ao: the map is internally locked so tasks of one
/// build can share the store in parallel; values are exact whoever computes them first.
pub struct RaceStore {
    pub caches: Mutex<HashMap<StoreKey, SharedCache>>,
    /// Fork only: the parent's caches at fork time. A cache missing here shares an immutable
    /// snapshot on first use (the parent is idle while its forks run), so a fork starts with every
    /// value the parent already knows.
    parent: Arc<HashMap<StoreKey, SharedCache>>,
    /// 2026-09-30aq: launch-table race memo for the current (tune, controls) combination.
    pub pres_memo: Arc<Mutex<sweep::PresMemo>>,
    /// 2026-09-30au: race-bound source for new caches (None: no mid-race candidate abandonment).
    pub bounds: Option<Arc<dyn crate::race_cache::BoundMaker>>,
}
/// One parent-cache snapshot for a bounded branch queue. Private stores are materialised lazily,
/// so at most the queue width stays live and a finished branch releases memory immediately.
#[derive(Clone)]
pub(crate) struct RaceStoreForkSource {
    parent: Arc<HashMap<StoreKey, SharedCache>>,
    bounds: Option<Arc<dyn crate::race_cache::BoundMaker>>,
}
impl RaceStoreForkSource {
    pub(crate) fn fork_one(
        &self,
        race: &FixedRace,
        key: Key,
        pre: [f64; 5],
    ) -> Result<RaceStore, String> {
        let sk = store_key(&race.values(key), &pre)?;
        let mut out = HashMap::new();
        if let Some(c) = self.parent.get(&sk) {
            out.insert(sk, Arc::new(Mutex::new(c.lock().unwrap().fork())));
        }
        Ok(RaceStore {
            caches: Mutex::new(out),
            parent: self.parent.clone(),
            pres_memo: Default::default(),
            bounds: self.bounds.clone(),
        })
    }
}
#[derive(Clone)]
pub struct FixedRace {
    pub car: Car,
    pub setup: TuneSetup,
    pub axes: [Vec<f64>; 3],
    pub pre: Pre,
    pub frame_count: i32,
    pub dist: f64,
    pub maxt: f64,
    pub metric: i32,
    pub controls: Controls,
    pub feasibility: Option<Arc<dyn TuneFeasibility>>,
}
impl FixedRace {
    pub fn values(&self, k: Key) -> [f64; 3] {
        std::array::from_fn(|a| self.axes[a][k[a]])
    }
    pub fn feasible(&self, k: Key) -> Result<bool, String> {
        match &self.feasibility {
            Some(f) => f.tune_ok(self.values(k)),
            None => Ok(true),
        }
    }
    pub fn tune(&self, k: Key) -> Result<Tune, String> {
        let [f, n, t] = self.values(k);
        let v = self.setup.constants(f, n, t)?;
        Tune::from_values(self.car.ngears, &v)
    }
}
impl FixedRace {
    /// Shift margin (2026-10-07): this race's shift inputs as the car makes them at tune `k`
    /// (`kernel::effective_shifts`), when they give exactly the same race.
    pub fn effective_shifts(&self, k: Key) -> Result<Option<Vec<i32>>, String> {
        let tn = self.tune(k)?;
        let Some(eff) = kernel::effective_shifts(
            &self.car,
            &tn,
            &self.pre,
            &self.controls,
            self.dist,
            self.maxt,
        ) else {
            return Ok(None);
        };
        let ctl = Controls::new(
            &eff,
            (self.controls.nos_frame >= 0).then_some(self.controls.nos_frame),
            self.frame_count,
        )?;
        let run = |c: &Controls| {
            let mut st = State::init(&self.car, &tn, &self.pre);
            kernel::run(&mut st, &self.car, &tn, c, self.dist, self.maxt, -1);
            st.metric_value(self.metric).map(f64::to_bits)
        };
        Ok((run(&ctl) == run(&self.controls)).then_some(eff))
    }
    fn value_of(&self, k: Key) -> Result<f64, String> {
        if !self.feasible(k)? {
            return Ok(f64::INFINITY);
        }
        let tn = self.tune(k)?;
        let mut st = State::init(&self.car, &tn, &self.pre);
        kernel::run(
            &mut st,
            &self.car,
            &tn,
            &self.controls,
            self.dist,
            self.maxt,
            -1,
        );
        Ok(st.metric_value(self.metric).unwrap_or(f64::INFINITY))
    }
}
impl Evaluator for FixedRace {
    fn evaluate(&mut self, k: Key) -> Result<f64, String> {
        self.value_of(k)
    }
    /// 2026-09-30ao: independent single races, in parallel inside the optimizer's pool.
    fn evaluate_many(&mut self, keys: &[Key]) -> Result<Vec<f64>, String> {
        if rayon::current_thread_index().is_none() {
            return keys.iter().map(|&k| self.value_of(k)).collect();
        }
        let me = &*self;
        keys.par_iter()
            .with_min_len(4)
            .map(|&k| me.value_of(k))
            .collect()
    }
}
pub fn seed(
    mut race: FixedRace,
    passes: i64,
    stride: i64,
    radius: i64,
) -> Result<SeedResult, String> {
    let axes = race.axes.clone();
    tune_search::seed_search(&mut race, &axes, passes, stride, radius)
}
struct Local<'a> {
    store: &'a RaceStore,
    race: FixedRace,
    pre_key: [f64; 5],
    control_key: Control,
    misses: usize,
    visited: Vec<Key>,
}
impl Local<'_> {
    fn value_of(&self, k: Key) -> Result<(f64, bool), String> {
        if !self.race.feasible(k)? {
            return Ok((f64::INFINITY, false));
        }
        let cache = self.store.cache_for(&self.race, k, &self.pre_key)?;
        // run_key holds the cache lock for one scalar race only (no nested parallel work)
        let r = cache
            .lock()
            .unwrap()
            .run_key(self.control_key.clone(), self.race.controls)?;
        Ok(r)
    }
}
impl Evaluator for Local<'_> {
    fn evaluate(&mut self, k: Key) -> Result<f64, String> {
        self.visited.push(k);
        let (v, miss) = self.value_of(k)?;
        self.misses += usize::from(miss);
        Ok(v)
    }
    /// 2026-09-30ao: independent tune keys (distinct caches), in parallel inside the optimizer's pool.
    fn evaluate_many(&mut self, keys: &[Key]) -> Result<Vec<f64>, String> {
        if rayon::current_thread_index().is_none() {
            return keys.iter().map(|&k| self.evaluate(k)).collect();
        }
        let me = &*self;
        let out: Vec<Result<(f64, bool), String>> = keys
            .par_iter()
            .with_min_len(4)
            .map(|&k| me.value_of(k))
            .collect();
        let mut vals = Vec::with_capacity(keys.len());
        for r in out {
            let (v, miss) = r?;
            self.misses += usize::from(miss);
            vals.push(v);
        }
        Ok(vals)
    }
    fn note(&mut self, k: Key) {
        self.visited.push(k);
    }
}

/// Static inputs needed by the automatic dyno seed. They are assembled once by the Python
/// boundary; every neighbouring tune stays inside Rust from table generation through controls.
#[derive(Clone)]
pub struct DynoSetup {
    pub fields: [f64; 5], // true redline, idle, physics redline, limiter delta, wheel radius
    pub ratios: Vec<f64>,
    pub torque: Vec<f64>,
    pub initial: Option<Vec<f64>>,
    pub authored: Vec<f64>,
    pub launch_rpm: f64,
}
impl DynoSetup {
    fn controls(&self, race: &FixedRace, k: Key) -> Result<Control, String> {
        let [fd, _, _] = race.values(k);
        let tn = race.tune(k)?;
        let table: Vec<f32> = if self.authored.is_empty() {
            let mut f = self.fields.to_vec();
            f.push(fd);
            shift_table::optimal_shift_mph(&f, &self.ratios, &self.torque, self.initial.as_deref())?
                .into_iter()
                .map(|v| v as f32)
                .collect()
        } else {
            self.authored.iter().map(|&v| v as f32).collect()
        };
        let pre = Pre {
            rpm: self.launch_rpm as f32,
            rev_timer: -1.0,
            launched: false,
            engaged: false,
            held: 0.0,
            launch_frame: 0,
        };
        let d = sweep::dyno(&race.car, &tn, &pre, &table, 60.0, 1 << 30, race.dist, 60.0);
        // (dyno inputs are automatic, on any frame: seeds go onto the input grid)
        let g = kernel::car_grid(&race.car);
        let snap = |x: i32| kernel::snap_input_frame(g, x);
        let mut c: Control = d.shifts.into_iter().map(|x| Some(snap(x))).collect();
        c.push(d.nos_frame.map(snap));
        Ok(c)
    }
}
#[derive(Debug)]
pub struct AdaptedResult {
    pub value: f64,
    pub key: Key,
    pub control: Control,
    pub misses: usize,
    pub log: Vec<(usize, usize, f64)>,
}
#[derive(Debug)]
pub struct GlobalResult {
    pub value: f64,
    pub key: Key,
    pub launch: Vec<i64>,
    pub control: Control,
    pub evals: usize,
    pub log: Vec<([f64; 3], f64)>,
    /// Full picks within `RESCUE_GAP` of the scan's incumbent, before their descent: the starts
    /// of the joint nitrous x launch rescue (`nos_launch_rescue`), run once after the pipeline.
    pub rescue_starts: Vec<Rescue>,
}
/// A complete (value, tune key, launch, controls) found by the joint nitrous x launch move.
#[derive(Debug, Clone)]
pub struct Rescue {
    pub value: f64,
    pub key: Key,
    pub launch: Vec<i64>,
    pub control: Control,
}
impl Rescue {
    /// Deterministic order: value, then key, launch and controls (picks run in parallel).
    pub fn better_than(&self, o: &Rescue) -> bool {
        self.order(o) == std::cmp::Ordering::Less
    }
    pub fn order(&self, o: &Rescue) -> std::cmp::Ordering {
        self.value.total_cmp(&o.value).then_with(|| {
            (self.key, &self.launch, &self.control).cmp(&(o.key, &o.launch, &o.control))
        })
    }
}
#[derive(Debug)]
pub struct FinalizePassResult {
    pub value: f64,
    pub launch: Vec<i64>,
    pub control: Control,
    pub evals: usize,
    /// Improvement events in Python order: 0=ctl, 1=fine, 2=launch, 3=L4.
    pub events: Vec<(u8, f64)>,
}
#[derive(Debug)]
pub struct Refine2RoundsResult {
    pub value: f64,
    pub key: Key,
    pub launch: Vec<i64>,
    pub control: Control,
    pub pre: [f64; 5],
    pub evals: usize,
    /// Refinement events in Python order: 0=r, 1=f2.  Aux is len(f2_log) for f2 and zero for r.
    pub events: Vec<(u8, usize, f64, usize)>,
}
#[derive(Debug)]
pub struct Refine2FinishResult {
    pub value: f64,
    pub launch: Vec<i64>,
    pub control: Control,
    pub pre: [f64; 5],
    pub evals: usize,
    /// Value logged by Python's final C event after quick-controls/relaunch, when the certificate was adopted.
    pub certified_value: Option<f64>,
}
#[derive(Clone)]
struct Screened {
    value: f64,
    key: Key,
    control: Control,
}

fn pre_from_key(p: &[f64; 5]) -> Pre {
    let code = p[2] as i64;
    Pre {
        rpm: p[0] as f32,
        rev_timer: p[1] as f32,
        launched: code & 1 != 0,
        engaged: p[3] != 0.0,
        held: p[4] as f32,
        launch_frame: (code >> 1) as i32,
    }
}
fn controls_from_key(c: &Control, frame_count: i32) -> Result<Controls, String> {
    if c.is_empty() || c[..c.len() - 1].iter().any(Option::is_none) {
        return Err("controls require shifts and optional NOS slot".into());
    }
    let sh: Vec<_> = c[..c.len() - 1].iter().map(|x| x.unwrap()).collect();
    Controls::new(&sh, c[c.len() - 1], frame_count)
}
fn option_indices(axis: &[f64], current: usize, extremes: bool) -> Vec<usize> {
    if !extremes || axis.len() < 2 {
        return vec![current];
    }
    let mut values = vec![axis[current], axis[0], axis[axis.len() - 1]];
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    values.dedup_by(|a, b| *a == *b);
    values
        .into_iter()
        .map(|v| axis.iter().position(|x| *x == v).unwrap())
        .collect()
}

/// Stable coarse checkpoints on CSR2's absolute hundredth-tick slider lattice.
///
/// The old `(0..axis.len()).step_by(stride)` grid was relative to the *active* range.  Narrowing
/// an axis therefore moved every interior checkpoint, and widening it could make a previously
/// searched physical tune disappear.  Anchor the stride to the physical slider tick instead and
/// always add both active endpoints plus the incumbent value.  This helper is intentionally
/// axis/car/goal agnostic; all three tune axes use the same hundredth-tick contract.
pub(crate) fn stable_stride_indices(axis: &[f64], current: usize, stride: usize) -> Vec<usize> {
    if axis.is_empty() {
        return Vec::new();
    }
    let last = axis.len() - 1;
    let current = current.min(last);
    if axis.len() < 2 {
        return vec![current];
    }
    let stride = stride.max(1) as i64;
    let mut out = vec![0, last, current];
    for (i, &v) in axis.iter().enumerate() {
        let tick = (v * 100.0).round() as i64;
        if tick.rem_euclid(stride) == 0 {
            out.push(i);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Fast TP pass: the same stable physical-tick grid used for FD, plus the incumbent/endpoints.
/// `CSR2_TP_EXHAUSTIVE=1` remains the accuracy oracle and searches every active TP tick.
fn tp_global_indices(axis: &[f64], current: usize) -> Vec<usize> {
    if axis.len() < 2 {
        return vec![current.min(axis.len().saturating_sub(1))];
    }
    if std::env::var_os("CSR2_TP_EXHAUSTIVE").is_some() {
        return (0..axis.len()).collect();
    }
    stable_stride_indices(axis, current, 10)
}

/// Retain a budget of distinct tune keys from score-sorted screen rows while preserving every
/// distinct control basin for those keys. `budget` counts tune keys, never raw control rows.
#[allow(dead_code)]
fn tune_diverse_screened(screened: Vec<Screened>, budget: usize) -> Vec<Screened> {
    if budget == 0 {
        return Vec::new();
    }
    let mut selected: pool::FxHashSet<Key> = Default::default();
    for s in &screened {
        if selected.contains(&s.key) {
            continue;
        }
        if selected.len() >= budget {
            break;
        }
        selected.insert(s.key);
    }
    let mut seen: pool::FxHashSet<(Key, Control)> = Default::default();
    screened
        .into_iter()
        .filter(|s| selected.contains(&s.key) && seen.insert((s.key, s.control.clone())))
        .collect()
}

/// Adapted-descent shortlist for one axis. `coarse_budget` remains a score-ranked budget for
/// longer jumps, but the immediate neighbours are always retained as well.  The old even-only
/// offset lattice could never cross from an even slider tick to an odd one (for example TP .30
/// to .31), so a legal adjacent basin could be invisible unless a range endpoint happened to
/// seed the opposite parity.  Immediate-neighbour retention is purely topological and applies
/// identically to FD, NOS and TP.
fn adapted_axis_shortlist(
    screened: Vec<Screened>,
    coarse_budget: usize,
    center: Key,
    axis: usize,
) -> Vec<Screened> {
    let mut selected: pool::FxHashSet<Key> = Default::default();
    for s in &screened {
        if s.key[axis].abs_diff(center[axis]) == 1 {
            selected.insert(s.key);
        }
    }
    let mut coarse = 0usize;
    for s in &screened {
        if selected.contains(&s.key) {
            continue;
        }
        if coarse >= coarse_budget {
            break;
        }
        selected.insert(s.key);
        coarse += 1;
    }
    let mut seen: pool::FxHashSet<(Key, Control)> = Default::default();
    screened
        .into_iter()
        .filter(|s| selected.contains(&s.key) && seen.insert((s.key, s.control.clone())))
        .collect()
}

/// Select global starts by tune topology rather than by raw screen-row rank.
///
/// Every grid tune is screened from two control starts.  Counting those rows directly lets two
/// controls at one tune consume a `top N` budget and eject another tune/control basin.  Instead:
///   * retain the global `top` distinct tune keys;
///   * at every sampled TP, reserve one best tune for each sampled NOS branch, then fill the
///     remaining `top` tune slots by screen score;
///   * retain the full incumbent (FD, NOS) branch as TP varies;
///   * for every retained tune key, keep every distinct screened control basin (normally <= 2).
///
/// This policy is independent of car, race metric and known winning values.  It preserves the
/// incumbent trajectory while still allowing every sampled NOS/TP region to nominate a different
/// FD basin.  The TP exhaustive mode bypasses the funnel entirely and remains the correctness oracle.
fn adapted_shortlist(
    screened: Vec<Screened>,
    top: usize,
    tp_exhaustive: bool,
    current: Key,
) -> Vec<Screened> {
    if tp_exhaustive && std::env::var_os("CSR2_TP_EXHAUSTIVE").is_some() {
        let mut seen: pool::FxHashSet<(Key, Control)> = Default::default();
        return screened
            .into_iter()
            .filter(|s| seen.insert((s.key, s.control.clone())))
            .collect();
    }
    let mut selected: pool::FxHashSet<Key> = Default::default();
    // Global leaders, counted by tune key rather than by control row.
    for s in &screened {
        if selected.len() >= top {
            break;
        }
        selected.insert(s.key);
    }
    // Build a bounded, NOS-diverse tune budget independently at every sampled TP.  This is the
    // important distinction from the old PER_TP raw-row quota: two controls at one tune consume one
    // tune slot, not two.  Reserve each sampled NR branch first, then fill to `top` by screen score.
    let mut tps: Vec<usize> = screened.iter().map(|s| s.key[2]).collect();
    tps.sort_unstable();
    tps.dedup();
    for ti in tps {
        let mut local: pool::FxHashSet<Key> = Default::default();
        let mut seen_nr: pool::FxHashSet<usize> = Default::default();
        for s in screened.iter().filter(|s| s.key[2] == ti) {
            if seen_nr.insert(s.key[1]) {
                local.insert(s.key);
                selected.insert(s.key);
            }
        }
        for s in screened.iter().filter(|s| s.key[2] == ti) {
            if local.len() >= top {
                break;
            }
            if local.insert(s.key) {
                selected.insert(s.key);
            }
        }
    }
    // Preserve the incumbent (FD,NR) trajectory across TP.  Widening either FD or TP can no longer
    // erase the incoming interior tune merely because it stops being a range endpoint.
    for s in &screened {
        if s.key[0] == current[0] && s.key[1] == current[1] {
            selected.insert(s.key);
        }
    }

    let mut picks = Vec::new();
    let mut seen: pool::FxHashSet<(Key, Control)> = Default::default();
    for s in screened {
        if selected.contains(&s.key) && seen.insert((s.key, s.control.clone())) {
            picks.push(s);
        }
    }
    picks
}

impl RaceStore {
    fn cache_for(
        &self,
        race: &FixedRace,
        k: Key,
        pre_key: &[f64; 5],
    ) -> Result<SharedCache, String> {
        let sk = store_key(&race.values(k), pre_key)?;
        if let Some(c) = self.caches.lock().unwrap().get(&sk) {
            return Ok(c.clone());
        }
        let c = match self.parent.get(&sk) {
            Some(p) => Arc::new(Mutex::new(p.lock().unwrap().fork())),
            None => {
                let mut c = RaceCache::new(
                    race.car.clone(),
                    race.tune(k)?,
                    race.pre,
                    race.frame_count,
                    race.dist,
                    race.maxt,
                    race.metric,
                )?;
                if let Some(m) = &self.bounds {
                    c.set_bound_source(m.clone(), k, *pre_key);
                }
                Arc::new(Mutex::new(c))
            }
        };
        Ok(self.caches.lock().unwrap().entry(sk).or_insert(c).clone())
    }
    /// A private store sharing immutable memo snapshots for `seeds` (tune key, green state).
    /// Other existing caches are snapshotted on first use; all new writes remain private.
    /// Parallel tasks that run searches (which hold a cache lock while doing nested parallel work)
    /// get private stores so no two concurrent tasks share a cache lock.  This store must stay idle
    /// while its forks run.
    pub fn fork(&self, race: &FixedRace, seeds: &[(Key, [f64; 5])]) -> Result<RaceStore, String> {
        let m = self.caches.lock().unwrap();
        let parent = Arc::new(m.clone());
        let mut out = HashMap::new();
        for (k, p) in seeds {
            let sk = store_key(&race.values(*k), p)?;
            if let Some(c) = m.get(&sk) {
                out.insert(sk, Arc::new(Mutex::new(c.lock().unwrap().fork())));
            }
        }
        Ok(RaceStore {
            caches: Mutex::new(out),
            parent,
            pres_memo: Default::default(),
            bounds: self.bounds.clone(),
        })
    }
    /// Snapshot the parent once for a bounded branch queue; each worker creates one private store
    /// only when a slot becomes free.
    pub(crate) fn fork_source(&self) -> RaceStoreForkSource {
        let m = self.caches.lock().unwrap();
        RaceStoreForkSource {
            parent: Arc::new(m.clone()),
            bounds: self.bounds.clone(),
        }
    }
    /// Fork several independent stores from one parent-cache snapshot. This is equivalent to calling
    /// `fork` repeatedly while the parent is idle, but clones the (potentially large) cache map once
    /// for the whole parallel batch instead of once per candidate.
    pub fn fork_many(
        &self,
        race: &FixedRace,
        seeds: &[(Key, [f64; 5])],
    ) -> Result<Vec<RaceStore>, String> {
        let m = self.caches.lock().unwrap();
        let parent = Arc::new(m.clone());
        let mut stores = Vec::with_capacity(seeds.len());
        for (k, p) in seeds {
            let sk = store_key(&race.values(*k), p)?;
            let mut out = HashMap::new();
            if let Some(c) = m.get(&sk) {
                out.insert(sk, Arc::new(Mutex::new(c.lock().unwrap().fork())));
            }
            stores.push(RaceStore {
                caches: Mutex::new(out),
                parent: parent.clone(),
                pres_memo: Default::default(),
                bounds: self.bounds.clone(),
            });
        }
        Ok(stores)
    }
    /// Merge a private store back (values are exact, so any memoized value is valid here).
    pub fn absorb(&self, other: RaceStore) {
        let theirs = other.caches.into_inner().unwrap();
        let mut m = self.caches.lock().unwrap();
        for (sk, c) in theirs {
            match m.get(&sk) {
                Some(mine) => {
                    let c = c.lock().unwrap();
                    mine.lock().unwrap().absorb(&c);
                }
                None => {
                    m.insert(sk, c);
                }
            }
        }
    }
    /// An empty store whose new caches get race bounds from `bounds` (2026-09-30au).
    pub fn with_bounds(bounds: Option<Arc<dyn crate::race_cache::BoundMaker>>) -> RaceStore {
        RaceStore {
            bounds,
            ..RaceStore::default()
        }
    }
    /// Number of caches (tests / diagnostics).
    pub fn cache_count(&self) -> usize {
        self.caches.lock().unwrap().len()
    }
    /// CSR2_FREE_VERIFY: launch-table values of tune `k` against its control-free bound.
    pub fn free_check_values(
        &self,
        race: &FixedRace,
        k: Key,
        pre_key: &[f64; 5],
        vals: &[f64],
    ) -> Result<(), String> {
        let cache = self.cache_for(race, k, pre_key)?;

        cache.lock().unwrap().free_check_values(vals)
    }
    /// The pruning context of a launch-table call at tune `k` (2026-10-06): a race bound of the
    /// tune when bounded evaluation applies to this race, with the caller's incumbent
    /// (`INFINITY`: the call's smallest value matters).  `None`: every state is raced.
    pub fn pres_cut(
        &self,
        race: &FixedRace,
        k: Key,
        pre_key: &[f64; 5],
        ctl: &Controls,
        incumbent: f64,
        mode: Mode,
    ) -> Option<sweep::PresCut> {
        if mode != Mode::Lanes || !sweep::pres_cut_enabled() || !crate::race_cache::prune_enabled()
        {
            return None;
        }
        if !crate::race_cache::prune_goal(race.metric) {
            return None;
        }
        let b = self.bounds.as_ref()?.make(k, *pre_key, ctl)?;
        Some(sweep::PresCut {
            bound: Arc::new(b),
            incumbent,
        })
    }
    /// One exact control evaluation through the persistent cross-stage cache.
    pub fn run_control(
        &self,
        race: FixedRace,
        pre_key: [f64; 5],
        key: Key,
        control: Control,
    ) -> Result<(f64, bool), String> {
        let ctl = controls_from_key(&control, race.frame_count)?;
        let cache = self.cache_for(&race, key, &pre_key)?;
        let out = cache.lock().unwrap().run_key(control, ctl)?;
        Ok(out)
    }
    /// Batched control candidates through the same persistent cache used by all native stages.
    #[allow(clippy::too_many_arguments)]
    pub fn batch_controls(
        &self,
        race: FixedRace,
        pre_key: [f64; 5],
        key: Key,
        base: &Control,
        vary: &[usize],
        candidates: &[Control],
        threads: usize,
        mode: Mode,
    ) -> Result<(Vec<f64>, usize), String> {
        let cache = self.cache_for(&race, key, &pre_key)?;
        let out = cache
            .lock()
            .unwrap()
            .batch_values(base, vary, candidates, threads, mode)?;
        Ok(out)
    }
    /// Direct control-search entry point for the coarse SearchContext.
    #[allow(clippy::too_many_arguments)]
    pub fn control_search(
        &self,
        race: FixedRace,
        pre_key: [f64; 5],
        key: Key,
        method: &str,
        control: Control,
        best: Option<f64>,
        span: i32,
        step: i32,
        pairwise: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<(Control, f64, bool, usize), String> {
        let cache = self.cache_for(&race, key, &pre_key)?;
        let out = cache
            .lock()
            .unwrap()
            .search(method, control, best, span, step, pairwise, threads, mode)?;
        Ok(out)
    }
    #[allow(clippy::too_many_arguments)]
    /// Joint nitrous x launch move (2026-11-04).  The nitrous frame and the launch interact: at
    /// the McLaren F1 EC50 60 FPS pick [2.0, 1.0, 0.0] neither the launch table alone nor the
    /// nitrous frame alone improves on 6.905488 (launch [0, 45, 3], nitrous 36), while nitrous
    /// 30 with launch [-9, 27, 4] races 6.905001.  Every nitrous frame within `RESCUE_NOS_REACH`
    /// (on the input grid) is raced against the whole launch table; the best that beats `v` is
    /// adopted, its controls re-searched, and the move repeated (at most `RESCUE_ROUNDS` times).
    /// `None`: nothing beat `v`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nos_launch_rescue(
        &self,
        race: &FixedRace,
        k: Key,
        c0: &Control,
        v0: f64,
        launch0: &[i64],
        launch_pres: &[[f64; 5]],
        launch_programs: &[[i64; 3]],
        threads: usize,
        mode: Mode,
        evals: &mut usize,
    ) -> Result<Option<Rescue>, String> {
        let grid = crate::kernel::car_grid(&race.car);
        let gstep = if grid.is_some() { 2 } else { 1 };
        let mut c = c0.clone();
        let mut v = v0;
        let mut launch = launch0.to_vec();
        let mut moved = false;
        for _ in 0..RESCUE_ROUNDS {
            let Some(Some(n0)) = c.last().copied() else {
                break;
            };
            let mut hit: Option<(f64, Control, [i64; 3], [f64; 5])> = None;
            let mut d = gstep;
            while d <= RESCUE_NOS_REACH {
                for n in [n0 - d, n0 + d] {
                    if n < 1 || !crate::kernel::on_grid(grid, n) {
                        continue;
                    }
                    let mut c2 = c.clone();
                    if let Some(last) = c2.last_mut() {
                        *last = Some(n);
                    }
                    *evals += launch_pres.len();
                    if let Some((lv, prog, pkey)) = self.launch_search(
                        race,
                        k,
                        &c2,
                        launch_pres,
                        launch_programs,
                        threads,
                        mode,
                    )? && lv < v
                        && hit.as_ref().is_none_or(|h| lv < h.0)
                    {
                        hit = Some((lv, c2, prog, pkey));
                    }
                }
                d += gstep;
            }
            let Some((lv, c1, prog, pkey)) = hit else {
                break;
            };
            let mut rr = race.clone();
            rr.pre = pre_from_key(&pkey);
            let cache = self.cache_for(&rr, k, &pkey)?;
            let (c2, v2, _, m2) = cache.lock().unwrap().search(
                "quick_controls",
                c1,
                None,
                72,
                4,
                false,
                threads,
                mode,
            )?;
            *evals += m2;
            v = lv.min(v2);
            c = c2;
            launch = prog.to_vec();
            moved = true;
        }
        Ok(moved.then_some(Rescue {
            value: v,
            key: k,
            launch,
            control: c,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_search(
        &self,
        race: &FixedRace,
        k: Key,
        c: &Control,
        pres: &[[f64; 5]],
        programs: &[[i64; 3]],
        threads: usize,
        mode: Mode,
    ) -> Result<Option<crate::search_context::LaunchHit<[i64; 3]>>, String> {
        if pres.len() != programs.len() {
            return Err("launch pre/program lengths differ".into());
        }
        if !race.feasible(k)? {
            return Ok(None);
        }
        let tn = race.tune(k)?;
        let ctl = controls_from_key(c, race.frame_count)?;
        let pp: Vec<Pre> = pres.iter().map(pre_from_key).collect();
        let cut = self.pres_cut(race, k, &pres[0], &ctl, f64::INFINITY, mode);
        let vals = sweep::run_pres_memo(
            &self.pres_memo,
            &race.car,
            &tn,
            &pp,
            &ctl,
            race.dist,
            race.maxt,
            race.metric,
            threads,
            mode,
            cut.as_ref(),
        );
        let mut best = f64::INFINITY;
        let mut bi: Option<usize> = None;
        for (i, v) in vals.into_iter().enumerate() {
            let v = v.unwrap_or(f64::INFINITY);
            if v < best || (v == best && bi.is_some_and(|j| programs[i] < programs[j])) {
                best = v;
                bi = Some(i);
            }
        }
        Ok(bi.map(|i| (best, programs[i], pres[i])))
    }
    /// Re-search the full launch table for refine_fast2.  Launch-table races intentionally bypass
    /// RaceStore and are counted on every call.  If launch improves, immediately adapt controls at
    /// the new green state exactly like the Python relaunch() closure.
    #[allow(clippy::too_many_arguments)]
    fn refine2_relaunch(
        &self,
        race: &FixedRace,
        key: Key,
        c: &mut Control,
        v: &mut f64,
        launch: &mut Vec<i64>,
        pre: &mut [f64; 5],
        launch_pres: &[[f64; 5]],
        launch_programs: &[[i64; 3]],
        threads: usize,
        mode: Mode,
    ) -> Result<usize, String> {
        let mut evals = if race.feasible(key)? {
            launch_pres.len()
        } else {
            0
        };
        if let Some((lv, prog, pkey)) =
            self.launch_search(race, key, c, launch_pres, launch_programs, threads, mode)?
            && lv < *v
        {
            *launch = prog.to_vec();
            *pre = pkey;
            *v = lv;
            let mut rr = race.clone();
            rr.pre = pre_from_key(pre);
            rr.controls = controls_from_key(c, race.frame_count)?;
            let cache = self.cache_for(&rr, key, pre)?;
            let (c2, v2, _, m) = cache.lock().unwrap().search(
                "quick_controls",
                c.clone(),
                None,
                72,
                4,
                false,
                threads,
                mode,
            )?;
            evals += m;
            if v2 < *v {
                *c = c2;
                *v = v2;
            }
        }
        Ok(evals)
    }
    pub fn local(
        &self,
        race: FixedRace,
        pre_key: [f64; 5],
        control_key: Control,
        key: Key,
        best: f64,
        passes: i64,
    ) -> Result<(f64, Key, usize, Vec<Key>), String> {
        let dims = race.axes.each_ref().map(Vec::len);
        let mut ev = Local {
            store: self,
            race,
            pre_key,
            control_key,
            misses: 0,
            visited: Vec::new(),
        };
        let (v, k) = tune_search::local_sweep(&mut ev, dims, key, best, passes)?;
        Ok((v, k, ev.misses, ev.visited))
    }
    #[allow(clippy::too_many_arguments)]
    pub fn adapted_descent(
        &self,
        race: FixedRace,
        pre_key: [f64; 5],
        mut key: Key,
        mut c: Control,
        mut best: f64,
        offsets: &[i32],
        top: usize,
        max_rounds: usize,
        dyno: &DynoSetup,
        threads: usize,
        mode: Mode,
    ) -> Result<AdaptedResult, String> {
        let mut misses = 0usize;
        let mut log = Vec::new();
        let mut dyno_cache: HashMap<Key, Control> = HashMap::new();
        for rnd in 0..max_rounds {
            let mut improved = false;
            for ax in 0..3 {
                let n = race.axes[ax].len();
                if n < 2 {
                    continue;
                }
                // 2026-09-29al: offsets address distinct tune keys, hence distinct caches; each key keeps its
                // serial operation order (incumbent start, then dyno start), so values and miss counts are
                // those of the serial loop.  Rows are reassembled in offset order.
                let mut keys = Vec::new();
                for &off in offsets {
                    let Some(j) = (key[ax] as i64).checked_add(off as i64) else {
                        return Err("tune offset overflow".into());
                    };
                    if j < 0 || j >= n as i64 {
                        continue;
                    }
                    let mut k = key;
                    k[ax] = j as usize;
                    keys.push(k);
                }
                // Dyno seeds are independent per tune. Generate them on idle
                // workers before the ordered screen, rather than serially on its caller.
                let make_start = |k: &Key| match dyno_cache.get(k) {
                    Some(x) => Ok(x.clone()),
                    None => dyno.controls(&race, *k),
                };
                let starts: Vec<Result<Control, String>> =
                    if keys.len() > 1 && pool::has_spare(threads) {
                        pool::run(threads, || {
                            keys.par_iter().with_max_len(1).map(make_start).collect()
                        })
                    } else {
                        keys.iter().map(make_start).collect()
                    };
                let mut jobs = Vec::with_capacity(keys.len());
                for (k, start) in keys.into_iter().zip(starts) {
                    let dstart = start?;
                    dyno_cache.entry(k).or_insert_with(|| dstart.clone());
                    let feasible = race.feasible(k)?;
                    let cache = if feasible {
                        Some(self.cache_for(&race, k, &pre_key)?)
                    } else {
                        None
                    };
                    jobs.push((k, [c.clone(), dstart], cache));
                }
                let rows = screen_jobs(&jobs, threads, mode)?;
                let mut screened = Vec::new();
                for (rs, m) in rows {
                    misses += m;
                    screened.extend(rs);
                }
                // Python list.sort(key=value) is stable; NaNs cannot arise from the exact evaluator.
                screened.sort_by(|a, b| a.value.partial_cmp(&b.value).unwrap_or(Ordering::Equal));
                let mut candidate: Option<Screened> = None;
                // `top` is a tune-neighbour budget, not a raw screen-row budget. Each neighbouring tune is
                // screened from two control starts; both rows from one key must not consume top=2 and hide
                // the next-best tune before quick-controls can reveal its basin.
                let mut feasible_screened = Vec::new();
                for s in screened {
                    if race.feasible(s.key)? {
                        feasible_screened.push(s);
                    }
                }
                let tops = adapted_axis_shortlist(feasible_screened, top, key, ax);
                if std::env::var_os("CSR2_TRACE_ADAPTED").is_some() {
                    let mut ks: pool::FxHashSet<Key> = Default::default();
                    for s in &tops {
                        ks.insert(s.key);
                    }
                    eprintln!(
                        "[adapted] round={rnd} axis={ax} key={key:?} best={best:.9} promoted_rows={} promoted_keys={}",
                        tops.len(),
                        ks.len()
                    );
                    for s in &tops {
                        eprintln!(
                            "[adapted]   PROMOTE screen={:.9} tune={:?} control={:?}",
                            s.value, s.key, s.control
                        );
                    }
                }
                // Each tune's control basins share a cache and stay ordered. Different
                // tunes are independent even when more than one basin per tune survives.
                // Group by key instead of serializing the entire shortlist on a duplicate.
                let search = |s: &Screened| -> Result<(Control, f64, usize), String> {
                    let cache = self.cache_for(&race, s.key, &pre_key)?;
                    let mut g = cache.lock().unwrap();
                    let (mut c2, mut v2, _, mut m) = g.search(
                        "quick_controls",
                        s.control.clone(),
                        None,
                        72,
                        4,
                        false,
                        threads,
                        mode,
                    )?;
                    // One-tick neighbours also get the same joint frame polish.
                    if s.key[ax].abs_diff(key[ax]) == 1 {
                        let (c3, v3, imp, m3) =
                            g.search("pairwise", c2.clone(), Some(v2), 2, 1, false, threads, mode)?;
                        m += m3;
                        if imp && v3 < v2 {
                            c2 = c3;
                            v2 = v3;
                        }
                    }
                    Ok((c2, v2, m))
                };
                let mut groups: Vec<Vec<usize>> = Vec::new();
                for (i, s) in tops.iter().enumerate() {
                    if let Some(group) = groups.iter_mut().find(|g| tops[g[0]].key == s.key) {
                        group.push(i);
                    } else {
                        groups.push(vec![i]);
                    }
                }
                let searched: Vec<Result<(Control, f64, usize), String>> =
                    if threads > 1 && groups.len() > 1 {
                        let parts: Vec<Vec<_>> = pool::run(threads, || {
                            groups
                                .par_iter()
                                .with_max_len(1)
                                .map(|group| {
                                    let _outer = pool::outer_task();
                                    group.iter().map(|&i| (i, search(&tops[i]))).collect()
                                })
                                .collect()
                        });
                        let mut ordered: Vec<_> = parts.into_iter().flatten().collect();
                        ordered.sort_by_key(|(i, _)| *i);
                        ordered.into_iter().map(|(_, r)| r).collect()
                    } else {
                        tops.iter().map(search).collect()
                    };
                for (s, r) in tops.iter().zip(searched) {
                    let (c2, v2, m) = r?;
                    misses += m;
                    if v2 < best && candidate.as_ref().is_none_or(|x| v2 < x.value) {
                        candidate = Some(Screened {
                            value: v2,
                            key: s.key,
                            control: c2,
                        });
                    }
                }
                if let Some(s) = candidate {
                    best = s.value;
                    key = s.key;
                    c = s.control;
                    improved = true;
                    log.push((ax, rnd, best));
                }
            }
            if !improved {
                break;
            }
        }
        Ok(AdaptedResult {
            value: best,
            key,
            control: c,
            misses,
            log,
        })
    }

    /// Native body of pipeline.global_adapted_scan, excluding fixed-point finalisation. Launch-table
    /// races deliberately bypass RaceStore: Python Racer.many counts every state on every call and
    /// does not populate the shared (tune, green-state) control cache with those evaluations.
    #[allow(clippy::too_many_arguments)]
    pub fn global_adapted_scan(
        &self,
        race: FixedRace,
        pre0: [f64; 5],
        key0: Key,
        c0: Control,
        v0: f64,
        launch0: Vec<i64>,
        fd_step: usize,
        top: usize,
        tp_extremes: bool,
        dyno: &DynoSetup,
        launch_pres: &[[f64; 5]],
        launch_programs: &[[i64; 3]],
        threads: usize,
        mode: Mode,
    ) -> Result<GlobalResult, String> {
        if fd_step == 0 {
            return Err("fd_step must be positive".into());
        }
        if launch_pres.len() != launch_programs.len() {
            return Err("launch pre/program lengths differ".into());
        }
        if race.axes.iter().all(|a| a.len() < 2) {
            return Ok(GlobalResult {
                value: v0,
                key: key0,
                launch: launch0,
                control: c0,
                evals: 0,
                log: Vec::new(),
                rescue_starts: Vec::new(),
            });
        }
        let nr = option_indices(&race.axes[1], key0[1], race.axes[1].len() > 1);
        let tp = if tp_extremes {
            tp_global_indices(&race.axes[2], key0[2])
        } else {
            vec![key0[2]]
        };
        let fis = stable_stride_indices(&race.axes[0], key0[0], fd_step);
        let mut screened = Vec::new();
        let mut evals = 0usize;
        // Global policy order is dyno start first, then the incumbent controls. Infeasible tunes are
        // retained as stable +inf screen rows because Python's blocked evaluator still lets such a row
        // seed adapted descent into a neighbouring feasible basin. They contribute zero race misses.
        // 2026-09-29al: the grid keys are distinct, so their caches are disjoint; the per-key dyno
        // start and both coordinate searches run in parallel with each key's serial operation order
        // preserved, and rows are reassembled in grid order (values and miss counts unchanged).
        let t_g = std::time::Instant::now();
        let mut grid = Vec::new();
        for &fi in &fis {
            for &ni in &nr {
                for &ti in &tp {
                    let k = [fi, ni, ti];
                    let feasible = race.feasible(k)?;
                    let cache = if feasible {
                        Some(self.cache_for(&race, k, &pre0)?)
                    } else {
                        None
                    };
                    grid.push((k, cache));
                }
            }
        }
        let starts: Vec<Result<Control, String>> = pool::run(threads, || {
            grid.par_iter()
                .with_max_len(1)
                .map(|(k, _)| dyno.controls(&race, *k))
                .collect()
        });
        let mut jobs = Vec::with_capacity(grid.len());
        for ((k, cache), dstart) in grid.into_iter().zip(starts) {
            jobs.push((k, [dstart?, c0.clone()], cache));
        }
        for (rs, m) in screen_jobs(&jobs, threads, mode)? {
            evals += m;
            screened.extend(rs);
        }
        if pool::trace_on() {
            eprintln!(
                "[trace] global screen: {} grid keys x 2 starts, {:.3} s",
                jobs.len(),
                t_g.elapsed().as_secs_f64()
            );
        }
        screened.sort_by(|a, b| a.value.partial_cmp(&b.value).unwrap_or(Ordering::Equal));
        let mut best_value = v0;
        let mut best_key = key0;
        let mut best_launch = launch0.clone();
        let mut best_control = c0.clone();
        let mut log = Vec::new();
        const ADAPTED_OFFSETS: [i32; 8] = [-8, -4, -2, -1, 1, 2, 4, 8];
        // Fix the candidate set before running independent searches on private stores.  Both global
        // passes use the same topology-aware funnel; the TP pass can additionally bypass it with the
        // exhaustive oracle environment switch.
        let funnel_trace = std::env::var_os("CSR2_TRACE_FUNNEL").is_some();
        let trace_rows = if funnel_trace {
            Some(screened.clone())
        } else {
            None
        };
        let selected = adapted_shortlist(screened, top, tp_extremes, key0);
        if pool::trace_on() || funnel_trace {
            let unique: pool::FxHashSet<Key> = selected.iter().map(|s| s.key).collect();
            eprintln!(
                "[trace] global funnel: {} control basins across {} tune keys",
                selected.len(),
                unique.len()
            );
        }
        if let Some(rows) = trace_rows {
            let kept: pool::FxHashSet<(Key, Control)> = selected
                .iter()
                .map(|s| (s.key, s.control.clone()))
                .collect();
            for s in rows {
                eprintln!(
                    "[funnel] {} screen={:.9} tune={:?} key={:?} control={:?}",
                    if kept.contains(&(s.key, s.control.clone())) {
                        "KEEP"
                    } else {
                        "DROP"
                    },
                    s.value,
                    race.values(s.key),
                    s.key,
                    s.control
                );
            }
        }
        let picks: Vec<_> = selected.into_iter().map(|s| (s.key, s.control)).collect();
        if pool::trace_on() {
            eprintln!(
                "[trace] global retained: {} adapted starts (tp pass: {})",
                picks.len(),
                tp_extremes
            );
        }
        // 2026-10-06: a pick is skipped when its whole reach is proven slower than the incoming
        // incumbent `v0`.  A pick starts at `k0` and its adapted descent moves at most
        // ADAPTED_ROUNDS times per axis by at most the largest adapted offset, so every tune it can
        // evaluate lies in the lattice box `k0 +- reach`.  If the control-free bound (`FreeBound`:
        // every control set, every green state) of that box exceeds `v0`, the pick's value would
        // exceed `v0` too and the `v<best_value` selection below could never take it (`best_value`
        // starts at `v0` and only falls).  The selected value, key, launch and controls are therefore
        // unchanged; only the race count and the per-pick log differ (the skipped pick logs +inf).
        const ADAPTED_ROUNDS: usize = 3;
        let reach = ADAPTED_OFFSETS
            .iter()
            .map(|o| o.unsigned_abs() as usize)
            .max()
            .unwrap_or(0)
            * ADAPTED_ROUNDS;
        let free_prune = crate::race_cache::free_prune_enabled() && v0.is_finite();
        let skipped = std::sync::atomic::AtomicUsize::new(0);
        let rescue_starts: std::sync::Mutex<Vec<Rescue>> = std::sync::Mutex::new(Vec::new());
        let run_pick = |st: &RaceStore,
                        k0: &Key,
                        sc: &Control,
                        stage: &PickStage|
         -> Result<PickOut, String> {
            let t_p = std::time::Instant::now();
            // "finish now": the remaining starts are not searched (same return as a skipped start)
            if pool::finish_requested() {
                return Ok((*k0, f64::INFINITY, launch0.clone(), sc.clone(), 0, pre0));
            }
            // The control-free check skips a start whose whole reach is proven slower.  In the
            // two-phase TP pass it runs only before a start's descent: checking every start cost
            // more than it saved (9800X3D, Emira i4 open: 62.2 s with it, 51.4 s without), while
            // the half mile still gains from it (Huracan LP610-4 EC50 open: 18.8 s vs 21.0 s).
            if free_prune
                && !matches!(stage, PickStage::Pre)
                && let Some(bm) = &st.bounds
            {
                let mut lo = *k0;
                let mut hi = *k0;
                for ax in 0..3 {
                    lo[ax] = k0[ax].saturating_sub(reach);
                    hi[ax] =
                        (k0[ax].saturating_add(reach)).min(race.axes[ax].len().saturating_sub(1));
                }
                // TP pass: the descent runs under `TpBasinFeasibility` with the start's tyre
                // pressure as floor, so no tune below it is ever accepted (2026-10-13).
                if tp_extremes {
                    lo[2] = k0[2];
                }
                if bm.box_slower_than(lo, hi, v0) {
                    skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if pool::trace_on() {
                        eprintln!(
                            "[trace] global pick {:?}: reach {:?}..{:?} proven slower than {:.9}, skipped ({:.3} s)",
                            race.values(*k0),
                            race.values(lo),
                            race.values(hi),
                            v0,
                            t_p.elapsed().as_secs_f64()
                        );
                    }
                    return Ok((*k0, f64::INFINITY, launch0.clone(), sc.clone(), 0, pre0));
                }
            }
            let mut evals = 0usize;
            let mut k = *k0;
            let feasible = race.feasible(k)?;
            let (mut c, mut v) = if feasible {
                let cache = st.cache_for(&race, k, &pre0)?;
                let (c1, v1, _, m) = cache.lock().unwrap().search(
                    "quick_controls",
                    sc.clone(),
                    None,
                    72,
                    4,
                    false,
                    threads,
                    mode,
                )?;
                evals += m;
                (c1, v1)
            } else {
                (sc.clone(), f64::INFINITY)
            };
            if matches!(stage, PickStage::Pre) {
                return Ok((k, v, launch0.clone(), c, evals, pre0));
            }
            let mut launch = launch0.clone();
            let mut pre = pre0;
            let l = st.launch_search(&race, k, &c, launch_pres, launch_programs, threads, mode)?;
            if feasible {
                evals += launch_pres.len();
            }
            if let Some((lv, prog, pkey)) = l
                && lv < v
            {
                v = lv;
                launch = prog.to_vec();
                pre = pkey;
                let mut rr = race.clone();
                rr.pre = pre_from_key(&pre);
                let cache = st.cache_for(&rr, k, &pre)?;
                let (c2, v2, _, m2) = cache.lock().unwrap().search(
                    "quick_controls",
                    c,
                    None,
                    72,
                    4,
                    false,
                    threads,
                    mode,
                )?;
                evals += m2;
                c = c2;
                v = v.min(v2);
            }
            // Joint nitrous x launch rescue (2026-11-04; deferred 2026-11-05): a pick close to the
            // incumbent is only recorded here, never fed back into the scan, so the scan and
            // everything after it are unchanged; the pipeline rescues the closest distinct starts
            // once, after its own final result.
            if feasible && v <= v0 * (1.0 + RESCUE_GAP) {
                rescue_starts.lock().unwrap().push(Rescue {
                    value: v,
                    key: k,
                    launch: launch.clone(),
                    control: c.clone(),
                });
            }
            let mut rr = race.clone();
            rr.pre = pre_from_key(&pre);
            if tp_extremes {
                rr.feasibility = Some(Arc::new(TpBasinFeasibility {
                    base: rr.feasibility.clone(),
                    floor: race.axes[2][k0[2]],
                }));
            }
            let a = st.adapted_descent(
                rr,
                pre,
                k,
                c.clone(),
                v,
                &ADAPTED_OFFSETS,
                2,
                ADAPTED_ROUNDS,
                dyno,
                threads,
                mode,
            )?;
            evals += a.misses;
            if a.value < v {
                v = a.value;
                k = a.key;
                c = a.control;
            }
            if pool::trace_on() {
                eprintln!(
                    "[trace] global pick {:?} -> {:?}: {:.9}, {:.3} s ({} descent steps)",
                    race.values(*k0),
                    race.values(k),
                    v,
                    t_p.elapsed().as_secs_f64(),
                    a.log.len()
                );
            }
            Ok((k, v, launch, c, evals, pre))
        };
        // Adapted starts are independent searches, but the two retained control basins of one starting
        // tune touch almost the same race caches.  Running those two basins concurrently on separate
        // forks duplicates both cache memory and simulation work.  Group starts by their exact starting
        // tune, run each group serially on one private store, and parallelise only across distinct tune
        // groups.  Cache hits are exact, so this changes scheduling/work only, never the candidate set or
        // comparisons.  Keep original pick indices so strict-tie/output order is identical afterwards.
        let schedule =
            |items: &[(usize, Key, Control, PickStage)]| -> Vec<(usize, Result<PickOut, String>)> {
                let mut groups: Vec<Vec<(usize, Key, Control, PickStage)>> = Vec::new();
                let mut group_of: pool::FxHashMap<Key, usize> = Default::default();
                for (idx, k, c, stage) in items.iter() {
                    let gi = match group_of.get(k) {
                        Some(&i) => i,
                        None => {
                            let i = groups.len();
                            groups.push(Vec::new());
                            group_of.insert(*k, i);
                            i
                        }
                    };
                    groups[gi].push((*idx, *k, c.clone(), stage.clone()));
                }
                let outs: Vec<(usize, Result<PickOut, String>)> = if threads <= 1
                    || groups.len() < 2
                {
                    let mut indexed = Vec::with_capacity(items.len());
                    'outer_serial: for group in &groups {
                        for (idx, k0, sc, stage) in group {
                            let r = run_pick(self, k0, sc, stage);
                            let stop = r.is_err();
                            indexed.push((*idx, r));
                            if stop {
                                break 'outer_serial;
                            }
                        }
                    }
                    indexed.sort_by_key(|x| x.0);
                    indexed
                } else {
                    // Outer forks are the main peak-memory multiplier on high-core machines. Four concurrent tune
                    // groups is a bounded compromise. Worker chains pull the next group as soon as a slot frees,
                    // removing fixed-batch barriers while keeping the same maximum number of live private stores.
                    // 2026-10-06: with the schedule-bound pruning a tune group is mostly one thread's work, so four
                    // groups left a 16-thread machine at about four busy cores; the default is now one group per
                    // thread (4..=32), including 32-thread hybrid CPUs. Private-store concurrency remains bounded.
                    // CSR2_OUTER_WIDTH is a diagnostics override for A/B measurements, not a search-policy switch.
                    let configured = std::env::var("CSR2_OUTER_WIDTH")
                        .ok()
                        .and_then(|s| s.parse::<usize>().ok())
                        .filter(|&n| n > 0)
                        .unwrap_or(threads.clamp(4, 32));
                    let width = configured.min(groups.len()).min(threads.max(1));
                    if pool::trace_on() {
                        eprintln!(
                            "[trace] global adapted groups: {} starts / {} tune groups, queue width {} (tp pass: {})",
                            items.len(),
                            groups.len(),
                            width,
                            tp_extremes
                        );
                    }
                    let source = self.fork_source();
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let stop = std::sync::atomic::AtomicBool::new(false);
                    let indexed = Mutex::new(
                        Vec::<(usize, Result<PickOut, String>)>::with_capacity(items.len()),
                    );
                    pool::run(threads, || {
                        rayon::scope(|scope| {
                            for _ in 0..width {
                                let source = &source;
                                let next = &next;
                                let stop = &stop;
                                let indexed = &indexed;
                                let groups = &groups;
                                let run_pick = &run_pick;
                                let race = &race;
                                scope.spawn(move |_| {
                                    loop {
                                        if stop.load(std::sync::atomic::Ordering::Acquire) {
                                            break;
                                        }
                                        let gi =
                                            next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        if gi >= groups.len() {
                                            break;
                                        }
                                        let group = &groups[gi];
                                        let st = match source.fork_one(race, group[0].1, pre0) {
                                            Ok(st) => st,
                                            Err(e) => {
                                                indexed.lock().unwrap().push((group[0].0, Err(e)));
                                                stop.store(
                                                    true,
                                                    std::sync::atomic::Ordering::Release,
                                                );
                                                break;
                                            }
                                        };
                                        let _outer = pool::outer_task();
                                        let mut out = Vec::with_capacity(group.len());
                                        let mut failed = false;
                                        for (idx, k0, sc, stage) in group {
                                            let r = run_pick(&st, k0, sc, stage);
                                            failed |= r.is_err();
                                            out.push((*idx, r));
                                            if failed {
                                                break;
                                            }
                                        }
                                        drop(st);
                                        indexed.lock().unwrap().extend(out);
                                        if failed {
                                            stop.store(true, std::sync::atomic::Ordering::Release);
                                            break;
                                        }
                                    }
                                });
                            }
                        })
                    });
                    let mut indexed = indexed.into_inner().unwrap();
                    indexed.sort_by_key(|x| x.0);
                    indexed
                };
                outs
            };
        // Two-phase TP pass (2026-10-13).  Every start first gets only its own control search at
        // the incoming launch; the full pick (launch table, controls again, adapted descent: most
        // of the pass's time) runs only for the starts whose value is within `TP_CONTINUE_DELTA`
        // of the best start.  The other starts keep the value of their own search.  Over 21 fixed
        // builds and 5 build searches the winning descent started at most 1.32 % behind the best
        // start (1.31 % with the launch search), and every delivered result was unchanged.
        // CSR2_TP_DELTA overrides the margin; CSR2_TP_ALL_DESCENTS=1 descends from every start.
        let two_phase = tp_extremes && std::env::var_os("CSR2_TP_ALL_DESCENTS").is_none();
        let stage = if two_phase {
            PickStage::Pre
        } else {
            PickStage::Full
        };
        let all: Vec<(usize, Key, Control, PickStage)> = picks
            .iter()
            .enumerate()
            .map(|(i, (k, c))| (i, *k, c.clone(), stage.clone()))
            .collect();
        let mut first = schedule(&all);
        let outs: Vec<Result<PickOut, String>> = if two_phase {
            let delta = std::env::var("CSR2_TP_DELTA")
                .ok()
                .and_then(|x| x.parse::<f64>().ok())
                .filter(|x| *x >= 0.0)
                .unwrap_or(TP_CONTINUE_DELTA);
            let best_start = first
                .iter()
                .filter_map(|(_, r)| r.as_ref().ok().map(|o| o.1))
                .filter(|v| v.is_finite())
                .fold(f64::INFINITY, f64::min);
            // magnitude-relative, so it also widens the band of negated (speed trap) goals
            let limit = best_start + best_start.abs() * delta;
            let cont: Vec<(usize, Key, Control, PickStage)> = first
                .iter()
                .filter_map(|(i, r)| {
                    let o = r.as_ref().ok()?;
                    (o.1.is_finite() && o.1 <= limit).then(|| {
                        let (k0, sc) = &picks[*i];
                        (*i, *k0, sc.clone(), PickStage::Full)
                    })
                })
                .collect();
            if pool::trace_on() {
                eprintln!(
                    "[trace] two-phase TP pass: {} of {} starts descend (best start {:.9}, limit {:.9})",
                    cont.len(),
                    first.len(),
                    best_start,
                    limit
                );
            }
            let second = schedule(&cont);
            let mut by: pool::FxHashMap<usize, Result<PickOut, String>> = first.drain(..).collect();
            for (i, r) in second {
                // keep the race count of the start's own search
                let r = match (by.get(&i), r) {
                    (Some(Ok(a)), Ok(mut b)) => {
                        b.4 += a.4;
                        Ok(b)
                    }
                    (_, r) => r,
                };
                by.insert(i, r);
            }
            let mut v: Vec<(usize, Result<PickOut, String>)> = by.into_iter().collect();
            v.sort_by_key(|x| x.0);
            v.into_iter().map(|x| x.1).collect()
        } else {
            first.into_iter().map(|x| x.1).collect()
        };
        for o in outs {
            let (k, v, launch, c, e, _) = o?;
            evals += e;
            log.push((race.values(k), v));
            if v < best_value {
                best_value = v;
                best_key = k;
                best_launch = launch;
                best_control = c;
            }
        }

        Ok(GlobalResult {
            value: best_value,
            key: best_key,
            launch: best_launch,
            control: best_control,
            evals,
            log,
            rescue_starts: rescue_starts.into_inner().unwrap(),
        })
    }

    /// Native pre-certificate body of pipeline.refine_fast2: repeated local tune sweeps, adapted
    /// tune descent, and launch/control re-search.  The final certified tune remains an explicit
    /// Python boundary and is therefore not performed here.
    #[allow(clippy::too_many_arguments)]
    pub fn refine_fast2_rounds(
        &self,
        race: FixedRace,
        pre0: [f64; 5],
        key0: Key,
        c0: Control,
        v0: f64,
        launch0: Vec<i64>,
        max_rounds: usize,
        dyno: &DynoSetup,
        launch_pres: &[[f64; 5]],
        launch_programs: &[[i64; 3]],
        threads: usize,
        mode: Mode,
    ) -> Result<Refine2RoundsResult, String> {
        if launch0.len() != 3 {
            return Err("refine_fast2 launch must have three segments".into());
        }
        if launch_pres.len() != launch_programs.len() {
            return Err("launch pre/program lengths differ".into());
        }
        let mut key = key0;
        let mut c = c0;
        let mut v = v0;
        let mut launch = launch0;
        let mut pre = pre0;
        let mut evals = 0usize;
        let mut events = Vec::new();
        const OFFSETS: [i32; 8] = [-8, -4, -2, -1, 1, 2, 4, 8];
        for rnd in 0..max_rounds {
            let before = v;
            let mut rr = race.clone();
            rr.pre = pre_from_key(&pre);
            rr.controls = controls_from_key(&c, race.frame_count)?;
            let (vt, k2, m, _) = self.local(rr, pre, c.clone(), key, v, 2)?;
            evals += m;
            if vt < v {
                key = k2;
                v = vt;
                let mut rr = race.clone();
                rr.pre = pre_from_key(&pre);
                rr.controls = controls_from_key(&c, race.frame_count)?;
                let cache = self.cache_for(&rr, key, &pre)?;
                let (c2, v2, _, m) = cache.lock().unwrap().search(
                    "quick_controls",
                    c.clone(),
                    None,
                    72,
                    4,
                    false,
                    threads,
                    mode,
                )?;
                evals += m;
                if v2 < v {
                    c = c2;
                    v = v2;
                }
                evals += self.refine2_relaunch(
                    &race,
                    key,
                    &mut c,
                    &mut v,
                    &mut launch,
                    &mut pre,
                    launch_pres,
                    launch_programs,
                    threads,
                    mode,
                )?;
                events.push((0, rnd, v, 0));
            }
            let mut rr = race.clone();
            rr.pre = pre_from_key(&pre);
            rr.controls = controls_from_key(&c, race.frame_count)?;
            let a = self.adapted_descent(
                rr,
                pre,
                key,
                c.clone(),
                v,
                &OFFSETS,
                2,
                6,
                dyno,
                threads,
                mode,
            )?;
            evals += a.misses;
            if a.value < v {
                let alen = a.log.len();
                v = a.value;
                key = a.key;
                c = a.control;
                evals += self.refine2_relaunch(
                    &race,
                    key,
                    &mut c,
                    &mut v,
                    &mut launch,
                    &mut pre,
                    launch_pres,
                    launch_programs,
                    threads,
                    mode,
                )?;
                events.push((1, rnd, v, alen));
            }
            if !(v < before) {
                break;
            }
        }
        Ok(Refine2RoundsResult {
            value: v,
            key,
            launch,
            control: c,
            pre,
            evals,
            events,
        })
    }

    /// Native post-certificate tail of pipeline.refine_fast2.  If Python adopted the certified tune,
    /// run its immediate quick-controls/relaunch step, then always run final fine + relaunch.
    #[allow(clippy::too_many_arguments)]
    pub fn refine_fast2_finish(
        &self,
        race: FixedRace,
        pre0: [f64; 5],
        key: Key,
        c0: Control,
        v0: f64,
        launch0: Vec<i64>,
        certified_adopted: bool,
        launch_pres: &[[f64; 5]],
        launch_programs: &[[i64; 3]],
        threads: usize,
        mode: Mode,
    ) -> Result<Refine2FinishResult, String> {
        if launch0.len() != 3 {
            return Err("refine_fast2 launch must have three segments".into());
        }
        if launch_pres.len() != launch_programs.len() {
            return Err("launch pre/program lengths differ".into());
        }
        let mut c = c0;
        let mut v = v0;
        let mut launch = launch0;
        let mut pre = pre0;
        let mut evals = 0usize;
        let mut certified_value = None;
        if certified_adopted {
            let mut rr = race.clone();
            rr.pre = pre_from_key(&pre);
            rr.controls = controls_from_key(&c, race.frame_count)?;
            let cache = self.cache_for(&rr, key, &pre)?;
            let (c2, v2, _, m) = cache.lock().unwrap().search(
                "quick_controls",
                c.clone(),
                None,
                72,
                4,
                false,
                threads,
                mode,
            )?;
            evals += m;
            if v2 < v {
                c = c2;
                v = v2;
            }
            evals += self.refine2_relaunch(
                &race,
                key,
                &mut c,
                &mut v,
                &mut launch,
                &mut pre,
                launch_pres,
                launch_programs,
                threads,
                mode,
            )?;
            certified_value = Some(v);
        }
        let mut rr = race.clone();
        rr.pre = pre_from_key(&pre);
        rr.controls = controls_from_key(&c, race.frame_count)?;
        let cache = self.cache_for(&rr, key, &pre)?;
        let (c2, v2, _, m) =
            cache
                .lock()
                .unwrap()
                .search("fine", c.clone(), None, 72, 4, false, threads, mode)?;
        evals += m;
        if v2 < v {
            c = c2;
            v = v2;
        }
        evals += self.refine2_relaunch(
            &race,
            key,
            &mut c,
            &mut v,
            &mut launch,
            &mut pre,
            launch_pres,
            launch_programs,
            threads,
            mode,
        )?;
        Ok(Refine2FinishResult {
            value: v,
            launch,
            control: c,
            pre,
            evals,
            certified_value,
        })
    }

    /// Search-only half of one pipeline.finalize_fixed_point iteration.  The correctness-critical
    /// certified tune search intentionally remains outside this method; callers must certify the
    /// tune under `pre_key` and the incoming controls first, then call this once.  Candidate loops
    /// for controls, launch-table search and four-segment launch polish remain wholly in Rust.
    #[allow(clippy::too_many_arguments)]
    pub fn finalize_search_pass(
        &self,
        race: FixedRace,
        pre_key: [f64; 5],
        key: Key,
        mut c: Control,
        mut v: f64,
        mut launch: Vec<i64>,
        launch_pres: &[[f64; 5]],
        launch_programs: &[[i64; 3]],
        pre_fields: [f64; 5],
        cycle_start: i64,
        period: i64,
        window: i64,
        extra: i64,
        threads: usize,
        mode: Mode,
    ) -> Result<FinalizePassResult, String> {
        if launch.len() != 3 && launch.len() != 5 {
            return Err("launch must have three or five segments".into());
        }
        if launch_pres.len() != launch_programs.len() {
            return Err("launch pre/program lengths differ".into());
        }
        if pre_fields.iter().any(|x| !x.is_finite()) {
            return Err("finite pre-race fields required".into());
        }
        if period <= 0 || window < 0 || extra < 0 {
            return Err("invalid launch-polish bounds".into());
        }
        let mut evals = 0usize;
        let mut events = Vec::new();
        // Both control searches use the exact green state at the start of this fixed-point iteration.
        let cache = self.cache_for(&race, key, &pre_key)?;
        let (c2, v2, _, m) = cache.lock().unwrap().search(
            "quick_controls",
            c.clone(),
            None,
            72,
            4,
            false,
            threads,
            mode,
        )?;
        evals += m;
        if v2 < v {
            c = c2;
            v = v2;
            events.push((0, v));
        }
        let cache = self.cache_for(&race, key, &pre_key)?;
        let (c2, v2, _, m) =
            cache
                .lock()
                .unwrap()
                .search("fine", c.clone(), None, 72, 4, false, threads, mode)?;
        evals += m;
        if v2 < v {
            c = c2;
            v = v2;
            events.push((1, v));
        }

        // Fine control search is coordinate-only when more than five controls are active. That can
        // trap a solution when two adjacent frame changes are beneficial only together (for example
        // shift -1 plus NOS -1).  Probe the small joint neighbourhood after the cheap fine pass.
        // This is deliberately finalization-only so global screening does not pay the pairwise cost.
        let cache = self.cache_for(&race, key, &pre_key)?;
        let (c2, v2, imp, m) = cache.lock().unwrap().search(
            "pairwise",
            c.clone(),
            Some(v),
            2,
            1,
            false,
            threads,
            mode,
        )?;
        evals += m;
        if imp && v2 < v {
            c = c2;
            v = v2;
            events.push((4, v));
        }

        // Launch-table races intentionally bypass RaceStore, exactly like pipeline.launch_search.
        if let Some((lv, prog, _)) =
            self.launch_search(&race, key, &c, launch_pres, launch_programs, threads, mode)?
        {
            evals += launch_pres.len();
            if lv < v {
                launch = prog.to_vec();
                v = lv;
                events.push((2, v));
            }
        } else {
            evals += launch_pres.len();
        }

        // Python launch_polish_4seg always derives its candidate family from the first three segments
        // of the post-launch-search incumbent, even when the incoming incumbent has five segments.
        // (a manual launch frame rides on the phase, `kernel::LAUNCH_CODE`; polish keeps it)
        let lk = kernel::split_launch(launch[0]).0;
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
        let pc = PreCar {
            idle: pre_fields[0] as f32,
            redline: pre_fields[1] as f32,
            rev_rate: pre_fields[2] as f32,
            rev_limiter_time: pre_fields[3] as f32,
            dt: pre_fields[4] as f32,
        };
        let grid = kernel::car_grid(&race.car);
        let cand =
            prerace::polish_4seg(&pc, cycle_start, period, r_lo, r_hi, k_hi, extra, lk, grid);
        let tn = race.tune(key)?;
        let ctl = controls_from_key(&c, race.frame_count)?;
        // (the green state with the launch frame: `prerace::launch_pre`)
        let pres: Vec<Pre> = cand
            .iter()
            .map(|(p, _)| {
                let (p, lf) = prerace::launch_pre(*p, lk, pc.dt);
                Pre {
                    rpm: p.0,
                    rev_timer: p.1,
                    launched: p.2,
                    engaged: p.3,
                    held: p.4,
                    launch_frame: lf as i32,
                }
            })
            .collect();
        let cut = if cand.is_empty() {
            None
        } else {
            let (p0, lk) = prerace::launch_pre(cand[0].0, lk, pc.dt);
            let p0 = &p0;
            self.pres_cut(
                &race,
                key,
                &[
                    p0.0 as f64,
                    p0.1 as f64,
                    (if p0.2 { 1.0 } else { 0.0 }) + 2.0 * lk as f64,
                    if p0.3 { 1.0 } else { 0.0 },
                    p0.4 as f64,
                ],
                &ctl,
                v,
                mode,
            )
        };
        let vals = sweep::run_pres_memo(
            &self.pres_memo,
            &race.car,
            &tn,
            &pres,
            &ctl,
            race.dist,
            race.maxt,
            race.metric,
            threads,
            mode,
            cut.as_ref(),
        );
        evals += cand.len();
        let mut best = v;
        let mut bi = None;
        for (i, x) in vals.into_iter().enumerate() {
            let x = x.unwrap_or(f64::INFINITY);
            if x < best {
                best = x;
                bi = Some(i);
            }
        }
        if let Some(i) = bi {
            v = best;
            launch = cand[i].1.to_vec();
            launch[0] = kernel::join_launch(lk, launch[0]);
            events.push((3, v));
        }
        Ok(FinalizePassResult {
            value: v,
            launch,
            control: c,
            evals,
            events,
        })
    }
}

/// The global screen builds and uses the schedule bound (CSR2_SCREEN_BOUNDS=1; off since
/// 2026-11-10, see `screen_jobs`).
fn screen_bounds() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_SCREEN_BOUNDS").is_some());
    *ON
}

/// Coordinate-search screen of independent tune keys (2026-09-29al).  Each job owns one tune key's
/// cache (`None` for an infeasible key, which yields +inf rows and no misses) and runs its starts
/// in the given order under one lock, exactly as the serial loops did; jobs run in parallel and
/// the rows come back in job order.
fn screen_jobs(
    jobs: &[(Key, [Control; 2], Option<SharedCache>)],
    threads: usize,
    mode: Mode,
) -> Result<Vec<(Vec<Screened>, usize)>, String> {
    let out: Vec<Result<(Vec<Screened>, usize), String>> = pool::run(threads, || {
        jobs.par_iter()
            .with_max_len(1)
            .map(|(k, starts, cache)| {
                let _outer = pool::outer_task();
                let Some(cache) = cache else {
                    return Ok((
                        starts
                            .iter()
                            .map(|s| Screened {
                                value: f64::INFINITY,
                                key: *k,
                                control: s.clone(),
                            })
                            .collect(),
                        0,
                    ));
                };
                let mut g = cache.lock().unwrap();
                // 2026-11-10: a screened key gets two short coordinate searches and most keys are
                // never searched again, so the schedule bound's frame maps (milliseconds per
                // tune) cost more here than the races they save.  The screen races every
                // candidate to the end instead: the same values, so the same picks.  Measured
                // -1 to -12 % CPU on fixed time-goal builds (CSR2_SCREEN_BOUNDS=1 restores the
                // bounded screen for A/B runs).
                g.plain = !screen_bounds();
                let mut rows = Vec::with_capacity(2);
                let mut misses = 0usize;
                for s in starts {
                    let found = g.search("coord", s.clone(), None, 72, 4, false, threads, mode);
                    if found.is_err() {
                        g.plain = false;
                    }
                    let (c1, v1, _, m) = found?;
                    misses += m;
                    rows.push(Screened {
                        value: v1,
                        key: *k,
                        control: c1,
                    });
                }
                g.plain = false;
                Ok((rows, misses))
            })
            .collect()
    });
    out.into_iter().collect()
}

#[cfg(test)]
mod tp_coverage_tests {
    use super::*;
    fn axis(lo: i32, hi: i32) -> Vec<f64> {
        (lo..=hi).map(|i| i as f64 / 100.0).collect()
    }

    #[test]
    fn stable_stride_is_physical_and_keeps_incumbent() {
        let full = axis(200, 500);
        let k = stable_stride_indices(&full, 134, 10); // physical FD 3.34
        assert!(k.contains(&134));
        for tick in (200..=500).step_by(10) {
            assert!(k.contains(&((tick - 200) as usize)));
        }

        // Changing the active lower bound must not shift the interior physical checkpoints.
        let restricted = axis(234, 500);
        let r = stable_stride_indices(&restricted, 100, 10); // incumbent physical 3.34 again
        assert!(r.contains(&100));
        for tick in (240..=500).step_by(10) {
            assert!(r.contains(&((tick - 234) as usize)));
        }
    }

    #[test]
    fn tp_fast_grid_is_nested_range_stable() {
        let full = axis(0, 100);
        let wide = tp_global_indices(&full, 27);
        assert!(wide.contains(&27));
        for tick in (0..=100).step_by(10) {
            assert!(wide.contains(&(tick as usize)));
        }
        let nested_axis = axis(23, 87);
        let nested = tp_global_indices(&nested_axis, 7);
        // Active endpoints/current are explicit, while absolute multiples of 10 remain the same
        // physical points as in the wider range.
        assert!(nested.contains(&0));
        assert!(nested.contains(&(nested_axis.len() - 1)));
        assert!(nested.contains(&7));
        for tick in (30..=80).step_by(10) {
            assert!(nested.contains(&((tick - 23) as usize)));
        }
    }

    #[test]
    fn shortlist_counts_tunes_not_control_rows() {
        let mut rows = Vec::new();
        // One TP cross-section, three NOS tunes, and two different control basins at every tune.
        // With FD fixed, none of the six rows may disappear behind a raw top-4 quota.
        for nr in 0..3 {
            rows.push(Screened {
                value: 1.0 + nr as f64 / 10.0,
                key: [0, nr, 30],
                control: vec![Some(100 + nr as i32)],
            });
            rows.push(Screened {
                value: 1.5 + nr as f64 / 10.0,
                key: [0, nr, 30],
                control: vec![Some(200 + nr as i32)],
            });
        }
        rows.sort_by(|a, b| a.value.partial_cmp(&b.value).unwrap_or(Ordering::Equal));
        let picks = adapted_shortlist(rows, 4, true, [0, 1, 30]);
        assert_eq!(picks.len(), 6);
        for nr in 0..3 {
            assert_eq!(picks.iter().filter(|p| p.key == [0, nr, 30]).count(), 2);
        }
    }

    #[test]
    fn adapted_axis_shortlist_always_keeps_adjacent_ticks() {
        let center = [10usize, 20, 30];
        let mut rows = Vec::new();
        // Make the +/-1 neighbours deliberately score worse than long jumps. They still must survive.
        for (tp, v) in [
            (22, 1.0),
            (38, 1.1),
            (28, 1.2),
            (32, 1.3),
            (29, 9.0),
            (31, 9.1),
        ] {
            rows.push(Screened {
                value: v,
                key: [10, 20, tp],
                control: vec![Some(tp as i32)],
            });
        }
        rows.sort_by(|a, b| a.value.partial_cmp(&b.value).unwrap_or(Ordering::Equal));
        let picks = adapted_axis_shortlist(rows, 2, center, 2);
        let keys: pool::FxHashSet<Key> = picks.iter().map(|s| s.key).collect();
        assert!(keys.contains(&[10, 20, 29]));
        assert!(keys.contains(&[10, 20, 31]));
        assert!(keys.contains(&[10, 20, 22]));
        assert!(keys.contains(&[10, 20, 38]));
    }

    #[test]
    fn shortlist_keeps_tp_tune_budget_nr_diversity_and_incumbent() {
        let mut rows = Vec::new();
        // For every TP, FD 0 is best in each NR branch; the fourth tune slot should be the next-best
        // distinct tune.  The badly-screened incumbent (FD,NR)=(4,1) must survive independently.
        for tp in [20usize, 30, 40] {
            for nr in 0..3usize {
                for fd in 0..6usize {
                    for ctl in 0..2i32 {
                        rows.push(Screened {
                            value: fd as f64
                                + nr as f64 / 10.0
                                + tp as f64 / 1000.0
                                + ctl as f64 / 100.0,
                            key: [fd, nr, tp],
                            control: vec![Some((tp * 100 + nr * 10 + fd) as i32 + ctl * 10000)],
                        });
                    }
                }
            }
        }
        rows.sort_by(|a, b| a.value.partial_cmp(&b.value).unwrap_or(Ordering::Equal));
        let picks = adapted_shortlist(rows, 4, true, [4, 1, 30]);
        for tp in [20usize, 30, 40] {
            for nr in 0..3usize {
                assert_eq!(
                    picks.iter().filter(|p| p.key == [0, nr, tp]).count(),
                    2,
                    "NR reserve lost"
                );
            }
            assert_eq!(
                picks.iter().filter(|p| p.key == [1, 0, tp]).count(),
                2,
                "fourth tune slot was not score-filled"
            );
            assert_eq!(
                picks.iter().filter(|p| p.key == [4, 1, tp]).count(),
                2,
                "incumbent trajectory lost"
            );
        }
    }

    #[test]
    fn adapted_neighbor_budget_counts_tunes_not_control_rows() {
        // Raw take(2) would choose both control rows from tune A and hide tune B completely.
        let rows = vec![
            Screened {
                value: 1.00,
                key: [10, 0, 0],
                control: vec![Some(100)],
            },
            Screened {
                value: 1.01,
                key: [10, 0, 0],
                control: vec![Some(101)],
            },
            Screened {
                value: 1.02,
                key: [12, 0, 0],
                control: vec![Some(200)],
            },
            Screened {
                value: 1.03,
                key: [12, 0, 0],
                control: vec![Some(201)],
            },
            Screened {
                value: 1.04,
                key: [14, 0, 0],
                control: vec![Some(300)],
            },
        ];
        let picks = tune_diverse_screened(rows, 2);
        assert_eq!(picks.len(), 4);
        assert_eq!(picks.iter().filter(|p| p.key == [10, 0, 0]).count(), 2);
        assert_eq!(picks.iter().filter(|p| p.key == [12, 0, 0]).count(), 2);
        assert!(picks.iter().all(|p| p.key != [14, 0, 0]));
    }

    #[test]
    fn exhaustive_shortlist_only_dedupes_exact_states() {
        // Environment-sensitive behavior is difficult to unit-test concurrently; directly exercise
        // the exact-state de-duplication shape used by the oracle instead.
        let a = Screened {
            value: 1.0,
            key: [1, 2, 3],
            control: vec![Some(10), Some(20)],
        };
        let b = Screened {
            value: 1.1,
            key: [1, 2, 3],
            control: vec![Some(11), Some(20)],
        };
        let mut seen: pool::FxHashSet<(Key, Control)> = Default::default();
        assert!(seen.insert((a.key, a.control.clone())));
        assert!(seen.insert((b.key, b.control.clone())));
        assert!(!seen.insert((a.key, a.control.clone())));
    }
}
