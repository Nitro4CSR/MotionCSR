//! Native ownership of upgrade-stage + fusion-prefix build search.
//!
//! This is the coarse search layer above `SearchContext`: candidate normalization, stable
//! neighbourhood generation, PP gating, warm screening, finalist policy and repeated
//! cold/warm optimizer continuation.  The current migration boundary deliberately receives the
//! already-resolved car-state fusion slot table/profile from the caller; Elite/acquisition source
//! decoding can move behind `CarDataRepository` independently without changing the search policy.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Instant;

use rayon::prelude::*;

use crate::car_repository::CarDataRepository;
use crate::control_search::Control;
use crate::fusion::{CATEGORY_COUNT, category_name};
use crate::pool;
use crate::search_context::{OptimizerRunResult, SearchContext, WarmScreenResult};
use crate::sweep::Mode;

pub type PrefixKey = (u8, usize);
pub type FusionConstraint = (u8, usize, usize);

#[derive(Clone, Debug)]
pub struct FusionStageSpec {
    pub category: u8,
    pub stage: usize,
    pub grades: Vec<i32>,
    /// `(grade, profile-unlock-level)` for each visible slot, in slot order.
    pub classes: Vec<(i32, i32)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BuildKey {
    pub stages: [i32; CATEGORY_COUNT],
    /// Only non-full fitted prefixes, sorted by Python tuple ordering of category name + stage.
    pub prefix: Vec<(u8, usize, usize)>,
}

#[derive(Clone, Debug)]
pub struct BuildSolution {
    /// Wall time of the pipeline call that produced this solution (progress text only).
    pub sec: f64,
    pub value: f64,
    pub tune: [f64; 3],
    pub launch: Vec<i64>,
    pub control: Control,
    pub certified_under_final: bool,
    pub origin: String,
}

#[derive(Clone, Debug)]
pub struct BuildHistoryRow {
    pub step: String,
    pub movement: Option<String>,
    pub build: String,
    pub value: f64,
}

#[derive(Clone, Debug)]
pub struct PipedBuildRow {
    pub build: BuildKey,
    pub value: f64,
}

#[derive(Clone, Debug)]
pub struct BuildSearchResult {
    pub build: BuildKey,
    pub solution: BuildSolution,
    pub pp: i32,
    pub evo: i32,
    pub evo_ok: bool,
    pub start_value: f64,
    pub builds_screened: usize,
    pub builds_piped: usize,
    pub piped: Vec<PipedBuildRow>,
    pub history: Vec<BuildHistoryRow>,
}

#[derive(Clone, Debug)]
pub struct BuildSearchConfig {
    pub finalists: usize,
    pub margin: f64,
    pub max_rounds: usize,
    pub outer: usize,
    pub fd_step: usize,
    pub screen_top: usize,
}

impl Default for BuildSearchConfig {
    fn default() -> Self {
        Self {
            finalists: 2,
            margin: 0.060,
            max_rounds: 8,
            outer: 3,
            fd_step: 20,
            screen_top: 2,
        }
    }
}

/// Progress observer of the native build search (2026-09-29aj).
///
/// `log` receives the same progress lines as the Python search loop (`build_search.search`), and
/// `update` is called at exactly the Python `_update(b, sol)` points: the start build's pipeline
/// result and every finalist that improves the incumbent.  An `Err` aborts the search, like an
/// exception raised by a Python callback.
pub trait BuildSearchObserver {
    /// Called once before the search starts, with the resolved space (build descriptions).
    fn begin(&mut self, _space: &BuildSearchSpace) -> Result<(), String> {
        Ok(())
    }
    fn log(&mut self, _line: &str) -> Result<(), String> {
        Ok(())
    }
    fn update(
        &mut self,
        _build: &BuildKey,
        _solution: &BuildSolution,
        _elapsed_sec: f64,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Observer that ignores every event (the historical silent native owner).
pub struct SilentObserver;
impl BuildSearchObserver for SilentObserver {}

#[derive(Clone, Debug)]
pub struct BuildSearchRequest {
    pub crdb: String,
    pub metric: i32,
    pub distance: f64,
    pub profile_index: i32,
    pub tuning_allowed: bool,
    /// User tune-search limits (2026-10-01ay); default = full axes.
    pub tune_limits: crate::optimizer_context::TuneLimits,
    pub evo_min: Option<i32>,
    pub evo_max: Option<i32>,
    pub pp_min: Option<i32>,
    pub pp_max: Option<i32>,
    pub frame_count: i32,
    pub max_time: f64,
    /// The 30 FPS input phase of the search (`kernel::car_grid`), None at 60 FPS (2026-10-31).
    pub input_grid: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct BuildSearchSpace {
    pub stage_options: [Vec<i32>; CATEGORY_COUNT],
    pub slots: Vec<FusionStageSpec>,
    pub required: HashSet<FusionConstraint>,
    pub forbidden: HashSet<FusionConstraint>,
    pub is_ev: bool,
}

#[inline]
fn prefix_sort_key(category: u8, stage: usize) -> (&'static str, usize) {
    (category_name(category), stage)
}

impl BuildSearchSpace {
    pub fn new(
        stage_options: [Vec<i32>; CATEGORY_COUNT],
        slots: Vec<FusionStageSpec>,
        required: HashSet<FusionConstraint>,
        forbidden: HashSet<FusionConstraint>,
        is_ev: bool,
    ) -> Result<Self, String> {
        if stage_options.iter().any(Vec::is_empty) {
            return Err("no legal build under these restrictions".into());
        }
        for stage in &slots {
            if stage.category as usize >= CATEGORY_COUNT {
                return Err(format!("invalid slot category {}", stage.category));
            }
            if stage.grades.len() != stage.classes.len() {
                return Err(format!(
                    "slot grade/class length mismatch for {} S{}",
                    category_name(stage.category),
                    stage.stage + 1
                ));
            }
        }
        Ok(Self {
            stage_options,
            slots,
            required,
            forbidden,
            is_ev,
        })
    }

    fn slot(&self, key: PrefixKey) -> Option<&FusionStageSpec> {
        self.slots
            .iter()
            .find(|s| s.category == key.0 && s.stage == key.1)
    }

    fn prefix_range(&self, category: u8, stage: usize, n: usize) -> Option<(usize, usize)> {
        let mut lo = 0usize;
        let mut hi = n;
        for &(c, s, slot) in &self.required {
            if c == category && s == stage {
                if slot >= n {
                    return None;
                }
                lo = lo.max(slot + 1);
            }
        }
        for &(c, s, slot) in &self.forbidden {
            if c == category && s == stage {
                if slot >= n {
                    return None;
                }
                hi = hi.min(slot);
            }
        }
        (lo <= hi).then_some((lo, hi))
    }

    pub fn normalise(
        &self,
        stages: [i32; CATEGORY_COUNT],
        prefix: &HashMap<PrefixKey, usize>,
    ) -> Option<BuildKey> {
        if !self
            .stage_options
            .iter()
            .zip(&stages)
            .all(|(options, stage)| options.contains(stage))
        {
            return None;
        }
        // Shipped EV rule: Transmission stock forces every other category to stock.
        if self.is_ev && stages[6] < 0 && stages[..6].iter().any(|&x| x >= 0) {
            return None;
        }
        for &(category, stage, _) in &self.required {
            if stage as i32 > stages[category as usize] {
                return None;
            }
        }

        let mut out = Vec::new();
        for spec in &self.slots {
            if spec.stage as i32 > stages[spec.category as usize] {
                continue;
            }
            let n = spec.grades.len();
            let (lo, hi) = self.prefix_range(spec.category, spec.stage, n)?;
            let mut p = prefix
                .get(&(spec.category, spec.stage))
                .copied()
                .unwrap_or(n);
            if p < lo {
                p = lo;
            }
            if p > hi {
                p = hi;
            }
            if p != n {
                out.push((spec.category, spec.stage, p));
            }
        }
        out.sort_by_key(|&(category, stage, _)| prefix_sort_key(category, stage));
        Some(BuildKey {
            stages,
            prefix: out,
        })
    }

    pub fn start_build(&self) -> Result<BuildKey, String> {
        let mut stages = [-1i32; CATEGORY_COUNT];
        for (category, stage) in stages.iter_mut().enumerate() {
            *stage = *self.stage_options[category].iter().max().ok_or_else(|| {
                format!("empty stage domain for {}", category_name(category as u8))
            })?;
        }
        self.normalise(stages, &HashMap::new())
            .ok_or_else(|| "max-stage start build is illegal".into())
    }

    pub fn prefix_map(build: &BuildKey) -> HashMap<PrefixKey, usize> {
        build.prefix.iter().map(|&(c, s, p)| ((c, s), p)).collect()
    }

    pub fn fusion_loadout(&self, build: &BuildKey) -> HashMap<(u8, usize, usize), i32> {
        let prefix = Self::prefix_map(build);
        let mut out = HashMap::new();
        for spec in &self.slots {
            if spec.stage as i32 > build.stages[spec.category as usize] {
                continue;
            }
            let p = prefix
                .get(&(spec.category, spec.stage))
                .copied()
                .unwrap_or(spec.grades.len());
            for (slot, &grade) in spec.grades.iter().take(p).enumerate() {
                out.insert((spec.category, spec.stage, slot), grade);
            }
        }
        out
    }

    /// Display name of an upgrade category in progress lines (EV cars use the game's EV names;
    /// request and result keys always use `category_name`).
    fn part_name(&self, category: u8) -> &'static str {
        match (self.is_ev, category) {
            (true, 0) => "MOTOR",
            (true, 1) => "BATTERY",
            (true, 2) => "INVERTER",
            (true, 3) => "OVERBOOST",
            _ => category_name(category),
        }
    }

    pub fn describe(&self, build: &BuildKey) -> String {
        // (EV cars: the game names these parts Motor, Battery, Inverter and Overboost)
        let abbrev = if self.is_ev {
            ["MOT", "BAT", "INV", "OVB", "BOD", "TYR", "TRA"]
        } else {
            ["ENG", "TUR", "INT", "NIT", "BOD", "TYR", "TRA"]
        };
        let stage_text = build
            .stages
            .iter()
            .enumerate()
            .map(|(i, &stage)| {
                if stage < 0 {
                    format!("{}-", abbrev[i])
                } else {
                    format!("{}{}", abbrev[i], stage + 1)
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        if build.prefix.is_empty() {
            return format!("{stage_text} | fully fused");
        }
        let mut parts = Vec::new();
        for &(category, stage, p) in &build.prefix {
            let n = self.slot((category, stage)).map_or(0, |s| s.grades.len());
            parts.push(format!(
                "{}S{}:{}/{}",
                abbrev[category as usize],
                stage + 1,
                p,
                n
            ));
        }
        format!("{stage_text} | {}", parts.join(" "))
    }

    /// Stable Python-order neighbourhood before PP filtering.
    pub fn neighbours(&self, build: &BuildKey) -> Vec<(String, BuildKey)> {
        let mut out = Vec::new();
        let prefix = Self::prefix_map(build);

        // Stage sweeps: canonical upgrade-category order, authored legal-option order.
        for category in 0..CATEGORY_COUNT {
            for &option in &self.stage_options[category] {
                if option == build.stages[category] {
                    continue;
                }
                let mut stages = build.stages;
                stages[category] = option;
                let kept: HashMap<PrefixKey, usize> = prefix
                    .iter()
                    .filter_map(|(&(c, s), &p)| {
                        (c as usize != category || s as i32 <= option).then_some(((c, s), p))
                    })
                    .collect();
                if let Some(candidate) = self.normalise(stages, &kept) {
                    let label = format!(
                        "{} -> {}",
                        self.part_name(category as u8),
                        if option < 0 {
                            "stock".to_string()
                        } else {
                            format!("S{}", option + 1)
                        }
                    );
                    out.push((label, candidate));
                }
            }
        }

        // Fusion moves: canonical category order, same class/remove/add policy as Python.
        for category in 0..CATEGORY_COUNT {
            let mut fitted: Vec<&FusionStageSpec> = self
                .slots
                .iter()
                .filter(|s| {
                    s.category as usize == category && s.stage as i32 <= build.stages[category]
                })
                .collect();
            if fitted.is_empty() {
                continue;
            }
            fitted.sort_by_key(|s| s.stage);
            let current = |s: &FusionStageSpec| {
                prefix
                    .get(&(s.category, s.stage))
                    .copied()
                    .unwrap_or(s.grades.len())
            };

            if fitted.iter().any(|s| current(s) > 0) {
                let mut p = prefix.clone();
                for s in &fitted {
                    p.insert((s.category, s.stage), 0);
                }
                if let Some(candidate) = self.normalise(build.stages, &p)
                    && candidate != *build
                {
                    out.push((
                        format!("{} fusions all off", self.part_name(category as u8)),
                        candidate,
                    ));
                }
            }
            if fitted.iter().any(|s| current(s) < s.grades.len()) {
                let p: HashMap<PrefixKey, usize> = prefix
                    .iter()
                    .filter_map(|(&k, &v)| (k.0 as usize != category).then_some((k, v)))
                    .collect();
                if let Some(candidate) = self.normalise(build.stages, &p)
                    && candidate != *build
                {
                    out.push((
                        format!("{} fusions all on", self.part_name(category as u8)),
                        candidate,
                    ));
                }
            }

            let mut classes = BTreeSet::new();
            for s in &fitted {
                for &class in &s.classes {
                    classes.insert(class);
                }
            }
            for class in classes {
                // Remove one from the highest stage whose last filled slot belongs to this class.
                for s in fitted.iter().rev() {
                    let p0 = current(s);
                    if p0 > 0 && s.classes[p0 - 1] == class {
                        let mut p = prefix.clone();
                        p.insert((s.category, s.stage), p0 - 1);
                        if let Some(candidate) = self.normalise(build.stages, &p)
                            && candidate != *build
                        {
                            out.push((
                                format!(
                                    "{} -1 fusion g{}L{} (S{})",
                                    self.part_name(category as u8),
                                    class.0,
                                    class.1,
                                    s.stage + 1
                                ),
                                candidate,
                            ));
                        }
                        break;
                    }
                }
                // Add one to the lowest stage whose next empty slot belongs to this class.
                for s in &fitted {
                    let p0 = current(s);
                    if p0 < s.grades.len() && s.classes[p0] == class {
                        let mut p = prefix.clone();
                        p.insert((s.category, s.stage), p0 + 1);
                        if let Some(candidate) = self.normalise(build.stages, &p)
                            && candidate != *build
                        {
                            out.push((
                                format!(
                                    "{} +1 fusion g{}L{} (S{})",
                                    self.part_name(category as u8),
                                    class.0,
                                    class.1,
                                    s.stage + 1
                                ),
                                candidate,
                            ));
                        }
                        break;
                    }
                }
            }
        }

        let mut seen = HashSet::new();
        let mut unique = Vec::new();
        for (label, candidate) in out {
            if seen.insert(candidate.clone()) {
                unique.push((label, candidate));
            }
        }
        unique
    }
}

fn solution_from_run(
    context: &SearchContext,
    out: OptimizerRunResult,
    origin: &str,
) -> BuildSolution {
    let tune = [
        context.optimizer.axes[0][out.key[0]],
        context.optimizer.axes[1][out.key[1]],
        context.optimizer.axes[2][out.key[2]],
    ];
    BuildSolution {
        sec: 0.0,
        value: out.value,
        tune,
        launch: out.launch,
        control: out.control,
        certified_under_final: out.certified_under_final,
        origin: origin.to_string(),
    }
}

fn solution_from_screen(context: &SearchContext, out: WarmScreenResult) -> BuildSolution {
    let tune = [
        context.optimizer.axes[0][out.key[0]],
        context.optimizer.axes[1][out.key[1]],
        context.optimizer.axes[2][out.key[2]],
    ];
    BuildSolution {
        sec: 0.0,
        value: out.value,
        tune,
        launch: out.launch,
        control: out.control,
        certified_under_final: false,
        origin: "screen".into(),
    }
}

/// Persistent cold-pipeline cache (2026-10-14).  A build's cold pipeline depends only on the
/// car, the game data, the engine, the request's context inputs and the build itself, not on the
/// rest of the build search, so it is stored per build ("cold" entries of the result cache) and
/// reused by any later search that reaches the same build: an open search after a narrower one,
/// a search with other PP or fusion limits, a repeated search with a changed constraint.  A hit
/// is replayed exactly before use; a mismatch is a miss.
pub struct ColdCache {
    pub cache: crate::result_cache::ResultCache,
    /// Key components of the request's car: `CarDataRepository::performance_fingerprint` and
    /// `result_cache::SHARED_CAR` (cars of one performance share their cold entries).
    pub data: String,
    pub car: String,
}

fn cold_payload(
    cc: &ColdCache,
    request: &BuildSearchRequest,
    loadout: &HashMap<(u8, usize, usize), i32>,
    build: &BuildKey,
) -> serde_json::Value {
    let mut fused: Vec<_> = loadout
        .iter()
        .map(|(&(c, st, sl), &lv)| (c, st, sl, lv))
        .collect();
    fused.sort();
    let limits: Vec<serde_json::Value> = request
        .tune_limits
        .ticks
        .iter()
        .map(|t| {
            t.map_or(serde_json::Value::Null, |(lo, hi)| {
                serde_json::json!([lo, hi])
            })
        })
        .collect();
    let context = serde_json::json!({
        "crdb": request.crdb,
        "metric": request.metric,
        "distance": request.distance,
        "profile_index": request.profile_index,
        "tuning_allowed": request.tuning_allowed,
        "tune_limits": limits,
        "evo_min": request.evo_min,
        "evo_max": request.evo_max,
        "frame_count": request.frame_count,
        "max_time": request.max_time,
        "shift_guard": crate::kernel::shift_guard(),
        "manual_launch": crate::kernel::manual_launch(),
        "stages": build.stages.to_vec(),
        "loadout": fused,
    });
    crate::result_cache::key_payload("cold", &cc.data, &cc.car, &context, request.input_grid)
}

fn run_to_json(r: &OptimizerRunResult) -> serde_json::Value {
    serde_json::json!({
        "value": r.value,
        "key": r.key.to_vec(),
        "launch": r.launch,
        "control": r.control,
        "certified_under_final": r.certified_under_final,
        "evals": r.evals,
        "tune_stage_value": r.tune_stage_value,
        "finalize_iters": r.finalize_iters,
    })
}

fn run_from_json(v: &serde_json::Value) -> Option<OptimizerRunResult> {
    let key: Vec<usize> = serde_json::from_value(v.get("key")?.clone()).ok()?;
    Some(OptimizerRunResult {
        value: v.get("value")?.as_f64()?,
        key: key.try_into().ok()?,
        launch: serde_json::from_value(v.get("launch")?.clone()).ok()?,
        control: serde_json::from_value(v.get("control")?.clone()).ok()?,
        certified_under_final: v.get("certified_under_final")?.as_bool()?,
        evals: v.get("evals")?.as_u64()? as usize,
        tune_stage_value: v.get("tune_stage_value")?.as_f64()?,
        finalize_iters: v.get("finalize_iters")?.as_u64()? as usize,
    })
}

struct Runner<'a> {
    repo: &'a CarDataRepository,
    request: &'a BuildSearchRequest,
    space: &'a BuildSearchSpace,
    config: &'a BuildSearchConfig,
    threads: usize,
    mode: Mode,
    pp_cache: HashMap<[i32; CATEGORY_COUNT], i32>,
    cold_cache: Option<&'a ColdCache>,
}

impl Runner<'_> {
    fn context(&self, build: &BuildKey) -> Result<SearchContext, String> {
        let loadout = self.space.fusion_loadout(build);
        self.repo.search_context(
            &self.request.crdb,
            self.request.metric,
            self.request.distance,
            Some(build.stages),
            Some(self.request.profile_index),
            true,
            true,
            Some(&loadout),
            crate::optimizer_context::TuneScope {
                allowed: self.request.tuning_allowed,
                limits: self.request.tune_limits,
            },
            self.request.evo_min,
            self.request.evo_max,
            self.request.frame_count,
            self.request.max_time,
            self.request.input_grid,
        )
    }

    fn pp(&mut self, stages: [i32; CATEGORY_COUNT]) -> Result<i32, String> {
        if let Some(&hit) = self.pp_cache.get(&stages) {
            return Ok(hit);
        }
        let context = self.repo.optimizer_context(
            &self.request.crdb,
            Some(stages),
            None,
            false,
            true,
            None,
            self.request.tuning_allowed,
            None,
            None,
        )?;
        let pp = context.displayed_pp()?;
        self.pp_cache.insert(stages, pp);
        Ok(pp)
    }

    fn pp_ok(&mut self, stages: [i32; CATEGORY_COUNT]) -> Result<bool, String> {
        if self.request.pp_min.is_none() && self.request.pp_max.is_none() {
            return Ok(true);
        }
        let pp = self.pp(stages)?;
        Ok(self.request.pp_min.is_none_or(|lo| pp >= lo)
            && self.request.pp_max.is_none_or(|hi| pp <= hi))
    }

    fn neighbours(&mut self, build: &BuildKey) -> Result<Vec<(String, BuildKey)>, String> {
        let mut out = Vec::new();
        for (label, candidate) in self.space.neighbours(build) {
            if self.pp_ok(candidate.stages)? {
                out.push((label, candidate));
            }
        }
        Ok(out)
    }

    fn pp_feasible_start(
        &mut self,
        mut build: BuildKey,
        observer: &mut dyn BuildSearchObserver,
    ) -> Result<BuildKey, String> {
        for _ in 0..64 {
            if self.pp_ok(build.stages)? {
                let pp = self.pp(build.stages)?;
                observer.log(&format!(
                    "PP-feasible start: {} PP {pp}",
                    self.space.describe(&build)
                ))?;
                return Ok(build);
            }
            let pp = self.pp(build.stages)?;
            let want_down = self.request.pp_max.is_some_and(|hi| pp > hi);
            let mut best: Option<(f64, i32, [i32; CATEGORY_COUNT])> = None;
            for category in 0..CATEGORY_COUNT {
                for &option in &self.space.stage_options[category] {
                    if option == build.stages[category]
                        || ((option < build.stages[category]) != want_down)
                    {
                        continue;
                    }
                    let mut stages = build.stages;
                    stages[category] = option;
                    let q = self.pp(stages)?;
                    let gain = if want_down { pp - q } else { q - pp };
                    if gain <= 0 {
                        continue;
                    }
                    let cost = (option - build.stages[category]).abs();
                    let ratio = (cost as f64) / (gain as f64);
                    if best
                        .as_ref()
                        .is_none_or(|&(r, c, _)| ratio < r || (ratio == r && cost < c))
                    {
                        best = Some((ratio, cost, stages));
                    }
                }
            }
            let Some((_, _, stages)) = best else {
                break;
            };
            build = self
                .space
                .normalise(stages, &BuildSearchSpace::prefix_map(&build))
                .ok_or_else(|| "PP repair produced an illegal build".to_string())?;
        }
        Err("no PP-feasible build found from the start build".into())
    }

    fn screen(&self, build: &BuildKey, warm: &BuildSolution) -> Result<BuildSolution, String> {
        // Screens race without bounds (2026-10-13): their warm searches are short, so building
        // the bounds cost more than the abandoned races saved (9800X3D, summed screen time: Emira
        // i4 open 59.4 s with bounds, 42.7 s without abandonment; Huracan EC50 open 19.7 / 15.1 s).
        // Bounds never change a value, so screen results are unchanged.
        let context = if std::env::var_os("CSR2_SCREEN_BOUNDS").is_some() {
            self.context(build)?
        } else {
            self.context(build)?.without_bounds()
        };
        let out = context.screen_warm(
            warm.tune,
            warm.launch.clone(),
            warm.control.clone(),
            self.config.fd_step,
            self.config.screen_top,
            true,
            self.threads,
            self.mode,
        )?;
        Ok(solution_from_screen(&context, out))
    }

    fn pipeline(
        &self,
        build: &BuildKey,
        warm: Option<&BuildSolution>,
        cold: bool,
    ) -> Result<BuildSolution, String> {
        let context = self.context(build)?;
        let warm_tuple = warm.map(|w| (w.value, w.tune, w.launch.clone(), w.control.clone()));
        let payload = match (cold, self.cold_cache) {
            (true, Some(cc)) => Some((
                cc,
                cold_payload(cc, self.request, &self.space.fusion_loadout(build), build),
            )),
            _ => None,
        };
        if let Some((cc, p)) = &payload
            && let Some(hit) = cc.cache.get(p)
        {
            match run_from_json(&hit) {
                Some(r)
                    if context.tune_of_key(r.key).is_some_and(|tune| {
                        context
                            .replay_solution(tune, &r.launch, r.control.clone())
                            .is_ok_and(|v| v == r.value)
                    }) =>
                {
                    let (out, warm_won, _) = context.optimize_pipeline_after_cold(
                        r,
                        warm_tuple,
                        self.threads,
                        self.mode,
                    )?;
                    let origin = if warm_won { "warm" } else { "cold (cached)" };
                    return Ok(solution_from_run(&context, out, origin));
                }
                _ => cc.cache.remove(p),
            }
        }
        let (out, warm_won, cold_run) =
            context.optimize_pipeline(warm_tuple, cold, self.threads, self.mode)?;
        if let (Some((cc, p)), Some(c)) = (&payload, &cold_run)
            && !pool::finished_early()
        {
            cc.cache.put(p, &run_to_json(c));
        }
        let origin = if warm_won { "warm" } else { "cold" };
        Ok(solution_from_run(&context, out, origin))
    }
}

/// Run the heuristic build search entirely above native repository/search contexts.
///
/// Result caching and progress callbacks remain outside this boundary during migration.  All
/// build candidate decisions, PP gating, warm screens, finalist ordering and optimizer calls are
/// native here; Python only serializes the request/domain and final result until the repository
/// also owns Elite/acquisition state and persistent cache policy.
pub fn search_builds(
    repo: &CarDataRepository,
    request: &BuildSearchRequest,
    space: &BuildSearchSpace,
    config: &BuildSearchConfig,
    threads: usize,
    mode: Mode,
) -> Result<BuildSearchResult, String> {
    search_builds_observed(
        repo,
        request,
        space,
        config,
        threads,
        mode,
        &mut SilentObserver,
    )
}

/// `search_builds` with Python-compatible progress lines and incumbent updates (2026-09-29aj).
/// Observation never changes a search decision; only the callbacks' `Err` can stop the search.
pub fn search_builds_observed(
    repo: &CarDataRepository,
    request: &BuildSearchRequest,
    space: &BuildSearchSpace,
    config: &BuildSearchConfig,
    threads: usize,
    mode: Mode,
    observer: &mut dyn BuildSearchObserver,
) -> Result<BuildSearchResult, String> {
    search_builds_cached(repo, request, space, config, threads, mode, observer, None)
}

/// `search_builds_observed` with the persistent cold-pipeline cache (see `ColdCache`).
#[allow(clippy::too_many_arguments)]
pub fn search_builds_cached(
    repo: &CarDataRepository,
    request: &BuildSearchRequest,
    space: &BuildSearchSpace,
    config: &BuildSearchConfig,
    threads: usize,
    mode: Mode,
    observer: &mut dyn BuildSearchObserver,
    cold_cache: Option<&ColdCache>,
) -> Result<BuildSearchResult, String> {
    let t0 = Instant::now();
    observer.begin(space)?;
    let mut runner = Runner {
        repo,
        request,
        space,
        config,
        threads: threads.max(1),
        mode,
        pp_cache: HashMap::new(),
        cold_cache,
    };
    let mut b0 = space.start_build()?;
    if !runner.pp_ok(b0.stages)? {
        b0 = runner.pp_feasible_start(b0, observer)?;
    }
    let t_pipe = Instant::now();
    let mut inc = runner.pipeline(&b0, None, true)?;
    inc.sec = t_pipe.elapsed().as_secs_f64();
    let start_value = inc.value;
    observer.log(&format!(
        "start {}  pipeline {:.4}  ({:.0}s)",
        space.describe(&b0),
        inc.value,
        t0.elapsed().as_secs_f64()
    ))?;
    observer.update(&b0, &inc, t0.elapsed().as_secs_f64())?;

    let mut piped: HashMap<BuildKey, BuildSolution> = HashMap::new();
    let mut piped_order = Vec::new();
    piped.insert(b0.clone(), inc.clone());
    piped_order.push(b0.clone());
    let mut n_screens = 0usize;
    let mut best_build = b0.clone();
    let mut best = inc.clone();
    let mut history = vec![BuildHistoryRow {
        step: "start".into(),
        movement: None,
        build: space.describe(&b0),
        value: inc.value,
    }];

    for outer_i in 0..config.outer {
        if pool::finish_requested() {
            break;
        }
        let mut cur_build = best_build.clone();
        let mut cur = best.clone();
        let mut fresh: HashMap<BuildKey, BuildSolution> = HashMap::new();
        let mut fresh_order = vec![cur_build.clone()];
        fresh.insert(cur_build.clone(), cur.clone());

        for round_i in 0..config.max_rounds {
            if pool::finish_requested() {
                break;
            }
            let all_neighbours = runner.neighbours(&cur_build)?;
            let pending: Vec<(String, BuildKey)> = all_neighbours
                .iter()
                .filter(|(_, b)| !fresh.contains_key(b))
                .cloned()
                .collect();
            let t_round = Instant::now();
            let n_pending = pending.len();
            pool::trace_event(&format!(
                "outer {outer_i} round {round_i}: {n_pending} screens start"
            ));
            // 2026-09-29al: screens of one round are independent (each builds its own context from
            // the same warm incumbent), so they run in parallel; results are applied in the serial
            // order and the first error in that order is returned.
            let screened: Vec<Result<BuildSolution, String>> = {
                let r = &runner;
                let warm = &cur;
                pool::run(threads.max(1), || {
                    pending
                        .par_iter()
                        .with_max_len(1)
                        .map(|(_, b)| {
                            let _outer = pool::outer_task();
                            let t = Instant::now();
                            let out = r.screen(b, warm);
                            if pool::trace_on() {
                                pool::trace_event(&format!(
                                    "screen {} done in {:.3} s",
                                    r.space.describe(b),
                                    t.elapsed().as_secs_f64()
                                ));
                            }
                            out
                        })
                        .collect()
                })
            };
            for ((label, build), sol) in pending.into_iter().zip(screened) {
                let mut sol = sol?;
                sol.origin = label;
                n_screens += 1;
                if !fresh.contains_key(&build) {
                    fresh_order.push(build.clone());
                }
                fresh.insert(build, sol);
            }

            let mut candidates: Vec<(f64, String, BuildKey)> = Vec::new();
            for (label, build) in runner.neighbours(&cur_build)? {
                if let Some(sol) = fresh.get(&build) {
                    candidates.push((sol.value, label, build));
                }
            }
            candidates.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let best_text = candidates
                .first()
                .map_or("-".to_string(), |(v, label, _)| format!("{v:.4} ({label})"));
            observer.log(&format!("  outer {outer_i} round {round_i}: {n_pending} screened in {:.0}s; best {best_text} vs current {:.4}",
                                  t_round.elapsed().as_secs_f64(), cur.value))?;
            let Some((value, movement, next_build)) = candidates.first().cloned() else {
                break;
            };
            if !(value < cur.value - 1e-9) {
                break;
            }
            cur_build = next_build.clone();
            cur = fresh
                .get(&next_build)
                .cloned()
                .ok_or_else(|| "missing screened candidate".to_string())?;
            history.push(BuildHistoryRow {
                step: format!("o{outer_i}r{round_i}"),
                movement: Some(movement),
                build: space.describe(&cur_build),
                value: cur.value,
            });
        }

        let mut ranked: Vec<(f64, BuildKey)> = fresh_order
            .iter()
            .filter_map(|build| {
                let row = fresh.get(build)?;
                let keep = piped
                    .get(build)
                    .is_none_or(|old| row.value < old.value - 1e-9);
                keep.then_some((row.value, build.clone()))
            })
            .collect();
        ranked.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut finalists: Vec<BuildKey> = ranked
            .iter()
            .filter(|(value, _)| *value < best.value + config.margin)
            .take(config.finalists)
            .map(|(_, build)| build.clone())
            .collect();
        if let Some((_, stage_build)) = ranked.iter().find(|(value, build)| {
            *value < best.value + config.margin
                && build.stages != cur_build.stages
                && build.stages != best_build.stages
        }) && !finalists.contains(stage_build)
        {
            finalists.push(stage_build.clone());
        }
        if finalists.is_empty() || pool::finish_requested() {
            break;
        }

        let mut improved = false;
        let t_final = Instant::now();
        pool::trace_event(&format!(
            "outer {outer_i}: {} finalists start",
            finalists.len()
        ));
        // 2026-09-29al: finalist pipelines are independent (distinct builds, fresh contexts, cold
        // flags fixed before the loop), so they run in parallel; incumbent updates, progress
        // lines and the piped table are then applied in finalist order exactly as before.
        let jobs: Vec<(&BuildSolution, bool)> = finalists
            .iter()
            .map(|build| {
                let screened = fresh
                    .get(build)
                    .ok_or_else(|| "missing finalist screen".to_string())?;
                Ok((screened, !piped.contains_key(build)))
            })
            .collect::<Result<_, String>>()?;
        let outs: Vec<Result<BuildSolution, String>> = {
            let r = &runner;
            pool::run(threads.max(1), || {
                finalists
                    .par_iter()
                    .zip(jobs.par_iter())
                    .with_max_len(1)
                    .map(|(build, (screened, cold))| {
                        let _outer = pool::outer_task();
                        let t_pipe = Instant::now();
                        let mut result = r.pipeline(build, Some(*screened), *cold)?;
                        result.sec = t_pipe.elapsed().as_secs_f64();
                        if pool::trace_on() {
                            pool::trace_event(&format!(
                                "finalist {} done in {:.3} s",
                                r.space.describe(build),
                                result.sec
                            ));
                        }
                        Ok(result)
                    })
                    .collect()
            })
        };
        let screen_values: Vec<f64> = jobs.iter().map(|(s, _)| s.value).collect();
        for ((build, out), screen_value) in finalists.into_iter().zip(outs).zip(screen_values) {
            let mut result = out?;
            if let Some(old) = piped.get(&build) {
                if old.value <= result.value {
                    let sec = result.sec;
                    result = old.clone();
                    result.sec = sec;
                }
            } else {
                piped_order.push(build.clone());
            }
            piped.insert(build.clone(), result.clone());
            observer.log(&format!(
                "  finalist {}: screen {screen_value:.4} -> pipeline {:.4} ({}, {:.0}s)",
                space.describe(&build),
                result.value,
                result.origin,
                result.sec
            ))?;
            if result.value < best.value - 1e-9 {
                best_build = build;
                best = result;
                improved = true;
                observer.update(&best_build, &best, t0.elapsed().as_secs_f64())?;
            }
        }
        observer.log(&format!(
            "  finalists done in {:.0}s; incumbent {:.4}",
            t_final.elapsed().as_secs_f64(),
            best.value
        ))?;
        if !improved {
            break;
        }
        history.push(BuildHistoryRow {
            step: format!("o{outer_i}final"),
            movement: None,
            build: space.describe(&best_build),
            value: best.value,
        });
    }

    let final_context = runner.context(&best_build)?;
    let replay = final_context.replay_solution(best.tune, &best.launch, best.control.clone())?;
    if (replay - best.value).abs() >= 1e-9 {
        return Err(format!(
            "result does not replay: {} != {}",
            replay, best.value
        ));
    }
    let rating = final_context
        .displayed_rating(best.tune)?
        .ok_or_else(|| "winning tune has no displayable garage rating".to_string())?;
    let evo_ok = request.evo_min.is_none_or(|lo| rating.evo >= lo)
        && request.evo_max.is_none_or(|hi| rating.evo <= hi);
    let piped_rows = piped_order
        .iter()
        .filter_map(|build| {
            piped.get(build).map(|sol| PipedBuildRow {
                build: build.clone(),
                value: sol.value,
            })
        })
        .collect::<Vec<_>>();

    Ok(BuildSearchResult {
        build: best_build,
        solution: best,
        pp: rating.pp,
        evo: rating.evo,
        evo_ok,
        start_value,
        builds_screened: n_screens,
        builds_piped: piped.len(),
        piped: piped_rows,
        history,
    })
}
