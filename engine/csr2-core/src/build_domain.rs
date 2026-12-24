//! Native build-domain / car-state progression resolver (2026-09-29ai).
//!
//! This removes the last Python-owned input of the native build-search owner: instead of receiving
//! pre-resolved `stage_options / profile_index / slots` from Python `build_search.BuildSpace`, the
//! repository derives the legal domain directly from the *unresolved* user request:
//!
//! * legal stage options (`search_space.legal_build_stage_options`): authored stages, tier maximum
//!   stage, user stage caps, forced-top-stage cars and the EV Transmission-first rule;
//! * restoration / acquisition / Elite-Customisation level validation
//!   (`search_space.validate_restoration_state`, `progression_build.validate_*`);
//! * the car-state fusion profile and visible slot grades (`progression_build.state_slots`, which
//!   at E.C. > 0 is the binary-traced `elite_progression.cs_state` model including native
//!   `ValidateMilestoneRewards`, ForLevel float32 interpolation and round-robin slot allocation);
//! * per-slot fusion classes `(grade, profile unlock level)` (`Builder.fusion_slot_unlock_level`);
//! * required / forbidden fusion constraints, race goal -> native metric/distance, tuning lock for
//!   unrestored cars, PP/EVO limits.
//!
//! Every routine mirrors the Python oracle statement for statement, including evaluation order of
//! validation errors, first-definition-wins metadata loading and dictionary iteration order of the
//! resolved slot table.  Python remains the differential oracle
//! (`difftest_rust_build_domain_20260929ai.py`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::build_search::{
    BuildSearchRequest, BuildSearchSpace, FusionConstraint, FusionStageSpec,
};
use crate::fusion::{CATEGORY_COUNT, FusionResolver, category_code, category_name};

/// A fusion stage: (category code, stage index).
pub type StageKey = (u8, usize);
/// Slot count per fusion stage.
pub type StageSlotCounts = Vec<(StageKey, usize)>;
/// Slot grades per fusion stage.
pub type StageSlots = Vec<(StageKey, Vec<i32>)>;
/// `validated_reward_types`: the validated reward type of every milestone (None: no reward) and
/// the milestone levels whose reward was substituted.
type RewardTypes = (Vec<Option<i64>>, Vec<i64>);
/// (scheme id, tier, base profile, base rarity).
type RewardTypesKey = (String, i64, i64, i64);

pub const REWARD_FUSION_UPGRADE: i64 = 13;
pub const REWARD_FUSION_PROFILE_UPGRADE: i64 = 25;
pub const REWARD_RARITY_STAR_UPGRADE: i64 = 26;
pub const REWARD_FUSION_PROFILE_FULLY_UNLOCKED: i64 = 33;
pub const REWARD_SUPER_RARITY_STAR_UPGRADE: i64 = 36;

/// `sim.QUARTER_MILE` / `sim.HALF_MILE` (binary32 values widened to f64).
pub const QUARTER_MILE: f64 = 402.32501220703125;
pub const HALF_MILE: f64 = 804.6500244140625;
/// `suite_runner.FRAMES` / `suite_runner.MAX_TIME`.
pub const DEFAULT_FRAME_COUNT: i32 = 1800;
pub const DEFAULT_MAX_TIME: f64 = 30.0;

/// Shipped rule (user-confirmed 2026-09-24): Stage 6 force-fitted on every path, no lower stage.
pub const FORCED_TOP_STAGE_CARS: [&str; 5] = [
    "Toyota_86Boss_2014",
    "MercedesBenz_CLA45AMGShootingBrakeBoss_2015",
    "Ford_MustangGTPremiumBoss_2015",
    "Jaguar_Project7Boss_2016",
    "Koenigsegg_AgeraR_2013",
];

#[inline]
fn is_progress_reward(t: Option<i64>) -> bool {
    matches!(
        t,
        Some(REWARD_FUSION_PROFILE_UPGRADE)
            | Some(REWARD_RARITY_STAR_UPGRADE)
            | Some(REWARD_FUSION_PROFILE_FULLY_UNLOCKED)
            | Some(REWARD_SUPER_RARITY_STAR_UPGRADE)
    )
}

// ------------------------------------------------------------------------------------------------
// Python-compatible scalar coercions.

/// Python `int(v)` for JSON scalars (int, float truncation, bool, decimal string).
pub fn py_int(v: &Value, name: &str) -> Result<i64, String> {
    match v {
        Value::Bool(b) => Ok(*b as i64),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() {
                    Ok(f.trunc() as i64)
                } else {
                    Err(format!("cannot convert {f} to int ({name})"))
                }
            } else {
                Err(format!("integer out of range ({name})"))
            }
        }
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("invalid literal for int() with base 10: {s:?} ({name})")),
        Value::Null => Err(format!(
            "int() argument must be a number, not 'NoneType' ({name})"
        )),
        _ => Err(format!("int() argument must be a number ({name})")),
    }
}

/// Python truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python `int(v or 0)`.
fn py_int_or_zero(v: Option<&Value>, name: &str) -> Result<i64, String> {
    if truthy(v) {
        py_int(v.unwrap(), name)
    } else {
        Ok(0)
    }
}

/// Python `str(v)` for the JSON scalars that occur in identifiers.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key).ok_or_else(|| format!("missing field {key}"))
}

// ------------------------------------------------------------------------------------------------
// User request vocabulary.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Acquisition {
    Gacha,
    Shop,
}

impl Acquisition {
    pub fn name(self) -> &'static str {
        match self {
            Acquisition::Gacha => "gacha",
            Acquisition::Shop => "shop",
        }
    }

    /// String-level entry for bindings/CLI (`None` = not given).
    pub fn parse_str(v: Option<&str>) -> Result<Self, String> {
        let owned = v.map(|s| Value::String(s.to_string()));
        Self::parse(owned.as_ref())
    }

    /// `progression_build.validate_acquisition`: None / "" -> gacha.
    pub fn parse(v: Option<&Value>) -> Result<Self, String> {
        let s = match v {
            None | Some(Value::Null) => return Ok(Acquisition::Gacha),
            Some(Value::String(s)) if s.is_empty() => return Ok(Acquisition::Gacha),
            Some(other) => py_str(other),
        };
        match s.as_str() {
            "gacha" => Ok(Acquisition::Gacha),
            "shop" => Ok(Acquisition::Shop),
            _ => Err(format!(
                "acquisition must be one of ('gacha', 'shop'), got {}",
                python_repr(v.unwrap())
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Restoration {
    Restored,
    Unrestored,
}

impl Restoration {
    pub fn name(self) -> &'static str {
        match self {
            Restoration::Restored => "restored",
            Restoration::Unrestored => "unrestored",
        }
    }
}

fn python_repr(v: &Value) -> String {
    match v {
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

/// `race_evaluator.GOALS` joined with `tune_proof.GOAL_METRIC` / `DISTANCE_TIME_GOALS`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoalSpec {
    pub key: &'static str,
    pub result_key: &'static str,
    pub maximise: bool,
    pub run_distance: f64,
    pub unit: &'static str,
    pub metric: i32,
}

pub const GOALS: [GoalSpec; 6] = [
    GoalSpec {
        key: "quarter_mile",
        result_key: "quarterMileTime",
        maximise: false,
        run_distance: QUARTER_MILE,
        unit: "s",
        metric: 0,
    },
    GoalSpec {
        key: "half_mile",
        result_key: "halfMileTime",
        maximise: false,
        run_distance: HALF_MILE,
        unit: "s",
        metric: 1,
    },
    GoalSpec {
        key: "zero_to_60",
        result_key: "0-60mph",
        maximise: false,
        run_distance: QUARTER_MILE,
        unit: "s",
        metric: 3,
    },
    GoalSpec {
        key: "zero_to_100",
        result_key: "0-100mph",
        maximise: false,
        run_distance: HALF_MILE,
        unit: "s",
        metric: 4,
    },
    GoalSpec {
        key: "quarter_speed_trap",
        result_key: "speedAtQuarterMPH",
        maximise: true,
        run_distance: QUARTER_MILE,
        unit: "mph",
        metric: 5,
    },
    GoalSpec {
        key: "half_speed_trap",
        result_key: "speedAtHalfMPH",
        maximise: true,
        run_distance: HALF_MILE,
        unit: "mph",
        metric: 6,
    },
];

pub fn goal_spec(name: &str) -> Result<GoalSpec, String> {
    GOALS
        .iter()
        .copied()
        .find(|g| g.key == name)
        .ok_or_else(|| {
            let legal: Vec<&str> = GOALS.iter().map(|g| g.key).collect();
            format!("unknown race goal {name:?} (legal: {})", legal.join(", "))
        })
}

/// Unresolved build-search request: exactly the user-facing JSON fields that the Python
/// `BuildSpace(spec)` consumes (`build`, `stages`, `fusion_prefix`, `id`, `threads` are ignored).
#[derive(Clone, Debug)]
pub struct BuildRestrictions {
    pub crdb: String,
    pub goal: String,
    /// Raw `stage_caps` entries in request order; `None` = JSON null (no cap).
    pub stage_caps: Vec<(String, Option<i64>)>,
    pub ec_level: i64,
    pub acquisition: Acquisition,
    /// Raw restoration request (validated against the car later, like Scenario).
    pub restoration: Option<String>,
    pub restoration_repr: Option<String>,
    pub fusion_required: Vec<(String, i64, i64)>,
    pub fusion_forbidden: Vec<(String, i64, i64)>,
    pub pp_min: Option<i32>,
    pub pp_max: Option<i32>,
    pub evo_min: Option<i32>,
    pub evo_max: Option<i32>,
    /// `stage_mins` (2026-10-01ay): per-category minimum stage (-1 = stock .. 5 = S6).
    pub stage_mins: [Option<i32>; CATEGORY_COUNT],
    /// `tune_limits` (2026-10-01ay): inclusive slider-tick ranges per tune axis.
    pub tune_limits: crate::optimizer_context::TuneLimits,
    /// Acquisition validation is deferred to Scenario's position in the validation order.
    acquisition_error: Option<String>,
    ec_level_error: Option<String>,
}

fn optional_limit(spec: &Value, key: &str) -> Result<Option<i32>, String> {
    match spec.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let i = py_int(v, key)?;
            if let Some(f) = v.as_f64()
                && v.is_f64()
                && f.fract() != 0.0
            {
                return Err(format!("{key} must be an integer rating, got {f}"));
            }
            i32::try_from(i)
                .map(Some)
                .map_err(|_| format!("{key} out of range: {i}"))
        }
    }
}

fn parse_constraints(spec: &Value, key: &str) -> Result<Vec<(String, i64, i64)>, String> {
    let v = spec.get(key);
    if !truthy(v) {
        return Ok(Vec::new());
    }
    let rows = v
        .unwrap()
        .as_array()
        .ok_or_else(|| format!("{key} must be a list of [category, stage, slot]"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let items = row
            .as_array()
            .ok_or_else(|| format!("{key} entries must be [category, stage, slot]"))?;
        if items.len() != 3 {
            return Err(format!(
                "{key} entries must have exactly 3 items (category, stage, slot)"
            ));
        }
        let cat = items[0]
            .as_str()
            .ok_or_else(|| format!("{key} category must be a string"))?
            .to_string();
        let stage = py_int(&items[1], key)?;
        let slot = py_int(&items[2], key)?;
        out.push((cat, stage, slot));
    }
    Ok(out)
}

fn parse_stage_mins(spec: &Value) -> Result<[Option<i32>; CATEGORY_COUNT], String> {
    let mut out = [None; CATEGORY_COUNT];
    match spec.get("stage_mins") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                let code = match category_code(k) {
                    Some(c) if category_name(c) == k => c,
                    _ => {
                        return Err(format!(
                            "stage_mins: unknown upgrade category {k:?} (use one of ENGINE, TURBO, INTAKE, NITROUS, BODY, TYRES, TRANSMISSION)"
                        ));
                    }
                };
                if v.is_null() {
                    continue;
                }
                let st = py_int(v, "stage_mins")?;
                if !(-1..=5).contains(&st) {
                    return Err(format!(
                        "stage_mins.{k} must be -1 (stock) .. 5 (S6), got {st}"
                    ));
                }
                out[code as usize] = if st < 0 { None } else { Some(st as i32) };
            }
        }
        Some(_) => return Err("stage_mins must be an object {CATEGORY: stage}".into()),
    }
    Ok(out)
}

/// `tune_limits`: `{"final_drive": [2.5, 4.0], "nitrous": [0, 100], "tyre_pressure": [20, 80]}`.
/// Final drive is the in-game ratio (2 decimals), nitrous / tyre pressure the slider position 0..100.
fn parse_tune_limits(spec: &Value) -> Result<crate::optimizer_context::TuneLimits, String> {
    use crate::optimizer_context::{AXIS_NAMES, AXIS_TICKS, TuneLimits};
    let mut out = TuneLimits::default();
    match spec.get("tune_limits") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                let a = AXIS_NAMES.iter().position(|n| n == k).ok_or_else(|| {
                    format!(
                        "tune_limits: unknown axis {k:?} (use final_drive, nitrous, tyre_pressure)"
                    )
                })?;
                if v.is_null() {
                    continue;
                }
                let pair = v
                    .as_array()
                    .filter(|p| p.len() == 2)
                    .ok_or_else(|| format!("tune_limits.{k} must be [min, max]"))?;
                let scale = if a == 0 { 100.0 } else { 1.0 };
                let mut t = [0i32; 2];
                for i in 0..2 {
                    let x = pair[i]
                        .as_f64()
                        .ok_or_else(|| format!("tune_limits.{k} values must be numbers"))?;
                    let tick = (x * scale).round();
                    if (tick - x * scale).abs() > 1e-6 {
                        return Err(format!("tune_limits.{k}: {x} is not on the slider grid"));
                    }
                    t[i] = tick as i32;
                }
                let (lo, hi) = AXIS_TICKS[a];
                if t[0] > t[1] || t[0] < lo || t[1] > hi {
                    return Err(format!(
                        "tune_limits.{k} must satisfy {} <= min <= max <= {}",
                        lo as f64 / scale,
                        hi as f64 / scale
                    ));
                }
                out.ticks[a] = if (t[0], t[1]) == (lo, hi) {
                    None
                } else {
                    Some((t[0], t[1]))
                };
            }
        }
        Some(_) => return Err("tune_limits must be an object".into()),
    }
    Ok(out)
}

impl BuildRestrictions {
    /// Parse a JSON request text (bindings / CLI entrypoint).
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| format!("invalid request JSON: {e}"))?;
        Self::from_json(&value)
    }

    /// Parse the user-facing optimizer request JSON (`optimize.py` field names).
    pub fn from_json(spec: &Value) -> Result<Self, String> {
        let obj = spec
            .as_object()
            .ok_or_else(|| "request must be a JSON object".to_string())?;
        let crdb = match obj.get("car") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => py_str(other),
            None => return Err("request needs a \"car\" field".into()),
        };
        let goal = match obj.get("goal") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => py_str(other),
            None => return Err("request needs a \"goal\" field".into()),
        };
        let mut stage_caps = Vec::new();
        match obj.get("stage_caps") {
            None | Some(Value::Null) => {}
            Some(Value::Object(m)) => {
                for (k, v) in m {
                    let cap = match v {
                        Value::Null => None,
                        other => Some(py_int(other, "stage_caps")?),
                    };
                    stage_caps.push((k.clone(), cap));
                }
            }
            Some(v) if !truthy(Some(v)) => {}
            Some(_) => return Err("stage_caps must be an object {CATEGORY: stage}".into()),
        }
        // int(level or 0); an invalid literal is reported where Scenario validates E.C. level.
        let (ec_level, ec_level_error) = match py_int_or_zero(obj.get("ec_level"), "ec_level") {
            Ok(v) => (v, None),
            Err(e) => (0, Some(e)),
        };
        let (acquisition, acquisition_error) = match Acquisition::parse(obj.get("acquisition")) {
            Ok(a) => (a, None),
            Err(e) => (Acquisition::Gacha, Some(e)),
        };
        let (restoration, restoration_repr) = match obj.get("restoration") {
            None | Some(Value::Null) => (None, None),
            Some(v) => (
                Some(py_str(v)),
                Some(python_repr(&Value::String(py_str(v)))),
            ),
        };
        Ok(Self {
            crdb,
            goal,
            stage_caps,
            ec_level,
            acquisition,
            restoration,
            restoration_repr,
            fusion_required: parse_constraints(spec, "fusion_required")?,
            fusion_forbidden: parse_constraints(spec, "fusion_forbidden")?,
            pp_min: optional_limit(spec, "pp_min")?,
            pp_max: optional_limit(spec, "pp_max")?,
            evo_min: optional_limit(spec, "evo_min")?,
            evo_max: optional_limit(spec, "evo_max")?,
            stage_mins: parse_stage_mins(spec)?,
            tune_limits: parse_tune_limits(spec)?,
            acquisition_error,
            ec_level_error,
        })
    }

    /// `limits.get(cat)` of `dict(spec["stage_caps"])` (last duplicate key wins, like a dict).
    fn cap_for(&self, category: u8) -> Option<i64> {
        let name = category_name(category);
        self.stage_caps
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| *v)
    }
}

// ------------------------------------------------------------------------------------------------
// Immutable progression metadata (CarMilestoneData, CarPricing, AftermarketConfig, index.json).

#[derive(Clone, Debug)]
struct MilestoneRow {
    level: Result<i64, String>,
    first_reward: Result<Option<i64>, String>,
}

#[derive(Clone, Debug)]
struct SchemeDef {
    base: String,
    milestones: Vec<MilestoneRow>,
}

#[derive(Clone, Debug)]
struct PricingRow {
    scheme_id: Option<String>,
    special_profile: Result<i64, String>,
    special_rarity: Result<i64, String>,
}

#[derive(Debug)]
pub struct ProgressionData {
    schemes: HashMap<String, SchemeDef>,
    resolved: RwLock<HashMap<String, Arc<Vec<Option<i64>>>>>,
    /// `DefaultRewardSubstitutions` rows: (RewardToSubstitute, substitute reward type).
    substitutions: Vec<(i64, Option<Result<i64, String>>)>,
    /// First pricing row per id (progression_build._all_pricing).
    pricing: HashMap<String, PricingRow>,
    /// First pricing row per id among rows with a truthy SchemeID (EliteProgression.car_pricing).
    scheme_pricing: HashMap<String, PricingRow>,
    ladders: HashMap<i64, Vec<i64>>,
    index_tier0: HashMap<String, Result<i64, String>>,
    validated_types: RwLock<HashMap<RewardTypesKey, Arc<RewardTypes>>>,
}

fn first_reward_type(m: &Value) -> Result<Option<i64>, String> {
    let Some(rewards) = m
        .get("Rewards")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return Ok(None);
    };
    let info = rewards[0].get("RewardInfo");
    let value = match info {
        Some(Value::Object(o)) => o.get("rewardType"),
        _ => None,
    };
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => py_int(v, "rewardType").map(Some),
    }
}

fn pricing_row(row: &Value) -> PricingRow {
    PricingRow {
        scheme_id: row.get("SchemeID").filter(|v| truthy(Some(v))).map(py_str),
        special_profile: py_int_or_zero(
            row.get("specialFusingSlotProfileIndex"),
            "specialFusingSlotProfileIndex",
        ),
        special_rarity: py_int_or_zero(row.get("specialRarity"), "specialRarity"),
    }
}

impl ProgressionData {
    pub fn load(out_dir: &Path, meta_dir: &Path) -> Result<Self, String> {
        let milestone_root = crate::metadata::load(meta_dir, "CarMilestoneData")?;
        // plus the schemes the game ships with events (Legends Forever cars, 6.9.0)
        let mut milestone_root = field(&milestone_root, "CarMilestoneData")?.clone();
        crate::event_milestones::merge(&mut milestone_root);
        let milestone_root = &milestone_root;
        let mut substitutions = Vec::new();
        if let Some(rows) = milestone_root
            .get("DefaultRewardSubstitutions")
            .and_then(Value::as_array)
        {
            for row in rows {
                let to = match row.get("RewardToSubstitute") {
                    None => -1,
                    Some(v) => py_int(v, "RewardToSubstitute")?,
                };
                let reward = match row.get("Reward") {
                    None | Some(Value::Null) => None,
                    Some(r) => Some(
                        r.get("RewardInfo")
                            .and_then(|i| i.get("rewardType"))
                            .ok_or_else(|| {
                                "substitution reward without RewardInfo.rewardType".to_string()
                            })
                            .and_then(|v| py_int(v, "rewardType")),
                    ),
                };
                substitutions.push((to, reward));
            }
        }
        let mut schemes = HashMap::new();
        if let Some(rows) = milestone_root.get("Schemes").and_then(Value::as_array) {
            for scheme in rows {
                let id = py_str(field(scheme, "SchemeID")?);
                if schemes.contains_key(&id) {
                    continue; // native loader keeps the first definition
                }
                let base = match scheme.get("BaseSchemeID") {
                    Some(v) if truthy(Some(v)) => py_str(v),
                    _ => String::new(),
                };
                let milestones = scheme
                    .get("Milestones")
                    .and_then(Value::as_array)
                    .map(|ms| {
                        ms.iter()
                            .map(|m| MilestoneRow {
                                level: m
                                    .get("Level")
                                    .ok_or_else(|| "milestone without Level".to_string())
                                    .and_then(|v| py_int(v, "Level")),
                                first_reward: first_reward_type(m),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                schemes.insert(id, SchemeDef { base, milestones });
            }
        }

        let pricing_root = crate::metadata::load(meta_dir, "CarPricing")?;
        let rows = field(field(&pricing_root, "CarPricing")?, "pricingList")?
            .as_array()
            .ok_or_else(|| "CarPricing.pricingList is not an array".to_string())?;
        let mut pricing = HashMap::new();
        let mut scheme_pricing = HashMap::new();
        for row in rows {
            let id = py_str(field(row, "id")?);
            let parsed = pricing_row(row);
            if parsed.scheme_id.is_some() && !scheme_pricing.contains_key(&id) {
                scheme_pricing.insert(id.clone(), parsed.clone());
            }
            pricing.entry(id).or_insert(parsed);
        }

        let cfg = crate::metadata::load(meta_dir, "AftermarketConfig")?;
        let cfg = field(&cfg, "AftermarketConfig")?;
        let mut ladders = HashMap::new();
        if let Some(rows) = cfg
            .get("RarityStarUpgradeSequence")
            .and_then(Value::as_array)
        {
            for r in rows {
                let tier = py_int(field(r, "Tier")?, "Tier")?;
                let seq = field(r, "RarityStarSequence")?
                    .as_array()
                    .ok_or_else(|| "RarityStarSequence is not an array".to_string())?
                    .iter()
                    .map(|x| py_int(x, "RarityStarSequence"))
                    .collect::<Result<Vec<_>, _>>()?;
                ladders.insert(tier, seq);
            }
        }

        let index = Value::Object(crate::car_fallback::effective_index(
            out_dir,
            crate::metadata::data_mode(meta_dir),
        )?);
        let index = index
            .as_object()
            .ok_or_else(|| "index.json root is not an object".to_string())?;
        let mut index_tier0 = HashMap::with_capacity(index.len());
        for (k, row) in index {
            let tier = row
                .get("tier")
                .ok_or_else(|| format!("index.json[{k}] has no tier"))
                .and_then(|v| py_int(v, "tier"));
            index_tier0.insert(k.clone(), tier);
        }
        Ok(Self {
            schemes,
            resolved: RwLock::new(HashMap::new()),
            substitutions,
            pricing,
            scheme_pricing,
            ladders,
            index_tier0,
            validated_types: RwLock::new(HashMap::new()),
        })
    }

    /// Every progression input of one car as deterministic text (result-cache data fingerprint):
    /// reward substitutions, its pricing rows, its resolved milestone scheme, the rarity ladders
    /// and its `index.json` tier.
    pub fn car_inputs(&self, crdb: &str) -> String {
        let mut out = format!(
            "substitutions {:?}\npricing {:?}\nscheme_pricing {:?}\n",
            self.substitutions,
            self.pricing.get(crdb),
            self.scheme_pricing.get(crdb)
        );
        if let Some(sid) = self
            .scheme_pricing
            .get(crdb)
            .and_then(|r| r.scheme_id.as_deref())
        {
            out.push_str(&format!(
                "scheme {sid:?} defined={} {:?}\n",
                self.schemes.contains_key(sid),
                self.resolve_scheme(sid)
            ));
        }
        let mut tiers: Vec<&i64> = self.ladders.keys().collect();
        tiers.sort();
        for t in tiers {
            out.push_str(&format!("ladder {t} {:?}\n", self.ladders[t]));
        }
        out.push_str(&format!("index_tier {:?}\n", self.index_tier0.get(crdb)));
        out
    }

    fn index_tier1(&self, crdb: &str) -> Result<i64, String> {
        match self.index_tier0.get(crdb) {
            Some(Ok(t)) => Ok(t + 1),
            Some(Err(e)) => Err(e.clone()),
            None => Err(format!("KeyError: {crdb:?} not in out/index.json")),
        }
    }

    /// `EliteProgression.resolve_scheme` -> first reward type per milestone (index = level-1).
    fn resolve_scheme(&self, scheme_id: &str) -> Result<Arc<Vec<Option<i64>>>, String> {
        if let Some(hit) = self.resolved.read().unwrap().get(scheme_id).cloned() {
            return Ok(hit);
        }
        let rows = self.resolve_rows(scheme_id, &mut Vec::new())?;
        let mut types = Vec::with_capacity(rows.len());
        for (idx, m) in rows.iter().enumerate() {
            let level = m.level.clone()?;
            if level != idx as i64 + 1 {
                return Err(format!(
                    "scheme {scheme_id} is not level-contiguous at index {idx}"
                ));
            }
        }
        for m in rows.iter() {
            types.push(m.first_reward.clone()?);
        }
        let out = Arc::new(types);
        self.resolved
            .write()
            .unwrap()
            .entry(scheme_id.to_string())
            .or_insert_with(|| out.clone());
        Ok(out)
    }

    fn resolve_rows(
        &self,
        scheme_id: &str,
        stack: &mut Vec<String>,
    ) -> Result<Vec<MilestoneRow>, String> {
        if stack.iter().any(|s| s == scheme_id) {
            return Err(format!(
                "cyclic milestone scheme inheritance: {stack:?} -> {scheme_id}"
            ));
        }
        let scheme = self
            .schemes
            .get(scheme_id)
            .ok_or_else(|| format!("KeyError: milestone scheme {scheme_id:?}"))?;
        let rows = if !scheme.base.is_empty() {
            stack.push(scheme_id.to_string());
            let mut milestones = self.resolve_rows(&scheme.base, stack)?;
            stack.pop();
            // Python validates the base chain (level contiguity) while resolving it.
            for (idx, m) in milestones.iter().enumerate() {
                if m.level.clone()? != idx as i64 + 1 {
                    return Err(format!(
                        "scheme {} is not level-contiguous at index {idx}",
                        scheme.base
                    ));
                }
            }
            for child in &scheme.milestones {
                let idx = child.level.clone()? - 1;
                if idx < 0 || idx as usize >= milestones.len() {
                    return Err(format!(
                        "derived milestone level {} outside base {}",
                        idx + 1,
                        scheme.base
                    ));
                }
                milestones[idx as usize] = child.clone();
            }
            milestones
        } else {
            scheme.milestones.clone()
        };
        Ok(rows)
    }

    fn substitution_for(&self, reward_type: i64) -> Option<&Option<Result<i64, String>>> {
        self.substitutions
            .iter()
            .find(|(t, _)| *t == reward_type)
            .map(|(_, r)| r)
    }

    /// `progression_build.has_progression`.
    pub fn has_progression(&self, crdb: &str) -> bool {
        let Some(row) = self.scheme_pricing.get(crdb) else {
            return false;
        };
        let Some(sid) = &row.scheme_id else {
            return false;
        };
        self.schemes.contains_key(sid) && self.index_tier0.contains_key(crdb)
    }

    /// `progression_build.max_ec_level`.
    pub fn max_ec_level(&self, crdb: &str) -> Result<i64, String> {
        if !self.has_progression(crdb) {
            return Ok(0);
        }
        let row = &self.scheme_pricing[crdb];
        self.index_tier1(crdb)?;
        Ok(self
            .resolve_scheme(row.scheme_id.as_deref().unwrap())?
            .len() as i64)
    }

    /// The E.C. level whose milestone makes the car super rare (a SuperRarityStarUpgrade reward,
    /// type 36), None when its scheme has none.  The reward is never substituted
    /// (`validated_reward_types` only replaces rarity-star and profile rewards).
    pub fn super_rarity_level(&self, crdb: &str) -> Result<Option<i64>, String> {
        if !self.has_progression(crdb) {
            return Ok(None);
        }
        let row = &self.scheme_pricing[crdb];
        Ok(self
            .resolve_scheme(row.scheme_id.as_deref().unwrap())?
            .iter()
            .position(|t| *t == Some(REWARD_SUPER_RARITY_STAR_UPGRADE))
            .map(|i| i as i64 + 1))
    }

    /// `progression_build.base_profile_index`.
    pub fn base_profile_index(&self, crdb: &str, acquisition: Acquisition) -> Result<i64, String> {
        if acquisition == Acquisition::Shop {
            return Ok(0);
        }
        match self.pricing.get(crdb) {
            Some(row) => row.special_profile.clone(),
            None => Ok(0),
        }
    }

    /// `progression_build.validate_ec_level`.
    pub fn validate_ec_level(
        &self,
        crdb: &str,
        level: i64,
        restoration: Restoration,
    ) -> Result<i64, String> {
        if level == 0 {
            return Ok(0);
        }
        if !self.has_progression(crdb) {
            return Err(format!(
                "{crdb} has no Elite Customisation scheme (E.C. level must be 0)"
            ));
        }
        let max = self.max_ec_level(crdb)?;
        if !(0 < level && level <= max) {
            return Err(format!("E.C. level {level} outside 0..{max} for {crdb}"));
        }
        if restoration == Restoration::Unrestored {
            return Err(format!(
                "{crdb}: unrestored cars cannot progress E.C. levels (requires 100% restoration)"
            ));
        }
        Ok(level)
    }
}

// ------------------------------------------------------------------------------------------------
// Car-state progression (elite_progression.cs_*), on the repository's decoded profile table.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarStateProgression {
    pub crdb: String,
    pub acquisition: Acquisition,
    pub milestone_level: i64,
    pub completed_progress_events: i64,
    pub target_slot_count: i64,
    pub profile_upgrade_level: i64,
    pub profile_index: i64,
    /// Visible slot count per (category, source stage) in UPGRADE_TYPES x stage order.
    pub stage_slot_counts: StageSlotCounts,
    pub rarity_stars: i64,
    pub rarity_upgrades: i64,
    /// A SuperRarityStarUpgrade milestone (reward type 36) is completed: the game's
    /// `CarGarageInstance::UpgradeToSuperRarityStar` sets `IsSuperRarityAchieved`, and
    /// `get_IsSuperRare` is then true whatever the base rarity (2026-10-27).
    pub super_rarity_achieved: bool,
    pub substituted_levels: Vec<i64>,
}

struct Ctx {
    tier1: i64,
    scheme_id: String,
    base_profile: i64,
    base_rarity: i64,
    max_level: i64,
}

#[inline]
fn stage_count_for_tier(tier1: i64) -> usize {
    if tier1 == 1 { 5 } else { 6 }
}

/// ARM single-precision lerp used by ForLevel, then FCVTZS (truncation toward zero).
pub fn trunc_float32_lerp(x: i64, x0: i64, x1: i64, y0: i64, y1: i64) -> i64 {
    let num = (x as f32) - (x0 as f32);
    let den = (x1 as f32) - (x0 as f32);
    let ratio = num / den;
    let dy = (y1 as f32) - (y0 as f32);
    let value = (ratio * dy) + (y0 as f32);
    value as i64
}

pub struct Progression<'a> {
    pub data: &'a ProgressionData,
    pub fusion: &'a FusionResolver,
}

impl Progression<'_> {
    fn profile_or_err(&self, index: i64) -> Result<&crate::fusion::FusionProfile, String> {
        i32::try_from(index)
            .ok()
            .and_then(|i| self.fusion.profile(i))
            .ok_or_else(|| format!("KeyError: fusion profile {index}"))
    }

    /// `EliteProgression.profile_index_at_level` (`int(UpgradeToIndex or -1)` semantics).
    fn profile_index_at_level(&self, root: i64, level: i64) -> Result<i64, String> {
        let mut cur = root;
        for _ in 0..level.max(0) {
            let p = self.profile_or_err(cur)?;
            let nxt = match p.upgrade_to {
                Some(x) if x != 0 => x as i64,
                _ => -1,
            };
            if nxt < 0 {
                return Ok(cur);
            }
            cur = nxt;
        }
        Ok(cur)
    }

    /// `EliteProgression.profile_stage_slot_grades` (first part of the category).
    fn stage_grades(
        &self,
        profile_index: i64,
        tier1: i64,
        category: u8,
        source_stage: usize,
    ) -> Result<Vec<i32>, String> {
        let profile = self.profile_or_err(profile_index)?;
        let Some(part) = profile.parts.iter().find(|p| p.category == category) else {
            return Ok(Vec::new());
        };
        let tier_idx = tier1 - 1;
        if tier_idx < 0 || tier_idx as usize >= part.tiers.len() {
            return Ok(Vec::new());
        }
        let stages = &part.tiers[tier_idx as usize];
        let runtime = source_stage + 1;
        Ok(stages.get(runtime).cloned().unwrap_or_default())
    }

    fn full_stage_slot_counts(
        &self,
        profile_index: i64,
        tier1: i64,
    ) -> Result<StageSlotCounts, String> {
        let n = stage_count_for_tier(tier1);
        let mut out = Vec::with_capacity(CATEGORY_COUNT * n);
        for cat in 0..CATEGORY_COUNT as u8 {
            for stage in 0..n {
                out.push((
                    (cat, stage),
                    self.stage_grades(profile_index, tier1, cat, stage)?.len(),
                ));
            }
        }
        Ok(out)
    }

    fn full_slot_count(&self, profile_index: i64, tier1: i64) -> Result<i64, String> {
        Ok(self
            .full_stage_slot_counts(profile_index, tier1)?
            .iter()
            .map(|(_, c)| *c as i64)
            .sum())
    }

    fn slots_at_level(&self, ctx: &Ctx, upgrade_level: i64) -> Result<i64, String> {
        let idx = self.profile_index_at_level(ctx.base_profile, upgrade_level)?;
        self.full_slot_count(idx, ctx.tier1)
    }

    fn context(&self, crdb: &str, acquisition: Acquisition) -> Result<Ctx, String> {
        let row = self
            .data
            .scheme_pricing
            .get(crdb)
            .ok_or_else(|| format!("KeyError: {crdb:?} has no milestone-scheme pricing row"))?;
        let tier1 = self.data.index_tier1(crdb)?;
        let (base_profile, base_rarity) = match acquisition {
            Acquisition::Gacha => (row.special_profile.clone()?, row.special_rarity.clone()?),
            Acquisition::Shop => (0, 0),
        };
        let scheme_id = row.scheme_id.clone().unwrap();
        let max_level = self.data.resolve_scheme(&scheme_id)?.len() as i64;
        Ok(Ctx {
            tier1,
            scheme_id,
            base_profile,
            base_rarity,
            max_level,
        })
    }

    fn max_rarity_upgrades(&self, tier1: i64, base_rarity: i64) -> i64 {
        match self.data.ladders.get(&tier1) {
            Some(l) if !l.is_empty() => match l.iter().position(|&x| x == base_rarity) {
                Some(i) => l.len() as i64 - 1 - i as i64,
                None => -1,
            },
            _ => -1,
        }
    }

    fn rarity_stars(&self, tier1: i64, base_rarity: i64, upgrades: i64) -> i64 {
        let mut stars = base_rarity;
        if upgrades >= 1
            && let Some(l) = self.data.ladders.get(&tier1).filter(|l| !l.is_empty())
            && let Some(i) = l.iter().position(|&x| x == base_rarity)
        {
            let j = (i as i64 + upgrades).min(l.len() as i64 - 1);
            stars = l[j as usize];
        }
        stars.min(5)
    }

    /// `_cs_for_level`: native ForLevel on a (substituted) first-reward-type list.
    fn for_level(&self, ctx: &Ctx, types: &[Option<i64>], ordinal: i64) -> Result<i64, String> {
        let base = self.slots_at_level(ctx, 0)?;
        let mut ords = vec![0i64];
        let mut slots = vec![base];
        let mut ordc = 1i64;
        let mut plevel = 1i64;
        for &t in types {
            if !is_progress_reward(t) {
                continue;
            }
            if t != Some(REWARD_FUSION_PROFILE_UPGRADE) {
                let s = self.slots_at_level(ctx, plevel)?;
                ords.push(ordc);
                slots.push(s);
                if ordinal == ordc {
                    return Ok(s);
                }
                plevel += 1;
            }
            ordc += 1;
        }
        if ordinal == 0 {
            return Ok(base);
        }
        for i in 0..ords.len().saturating_sub(1) {
            if ords[i] < ordinal && ordinal < ords[i + 1] {
                return Ok(trunc_float32_lerp(
                    ordinal,
                    ords[i],
                    ords[i + 1],
                    slots[i],
                    slots[i + 1],
                ));
            }
        }
        Ok(base)
    }

    fn slots_at_milestone(
        &self,
        ctx: &Ctx,
        types: &[Option<i64>],
        level: i64,
    ) -> Result<(i64, i64), String> {
        let mut ordinal = 0i64;
        for (i, &t) in types.iter().enumerate() {
            if i as i64 + 1 > level {
                break;
            }
            if is_progress_reward(t) {
                ordinal += 1;
            }
        }
        Ok((self.for_level(ctx, types, ordinal)?, ordinal))
    }

    /// `cs_validated_reward_types`: native ValidateMilestoneRewards passes 1 and 2.
    fn validated_reward_types(&self, ctx: &Ctx) -> Result<Arc<RewardTypes>, String> {
        let key = (
            ctx.scheme_id.clone(),
            ctx.tier1,
            ctx.base_profile,
            ctx.base_rarity,
        );
        if let Some(hit) = self.data.validated_types.read().unwrap().get(&key).cloned() {
            return Ok(hit);
        }
        let mut types: Vec<Option<i64>> =
            self.data.resolve_scheme(&ctx.scheme_id)?.as_ref().clone();
        let mut subst: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();
        if !self.data.substitutions.is_empty() {
            let stars: Vec<usize> = types
                .iter()
                .enumerate()
                .filter(|(_, t)| **t == Some(REWARD_RARITY_STAR_UPGRADE))
                .map(|(i, _)| i)
                .collect();
            if !stars.is_empty() {
                let excess =
                    stars.len() as i64 - self.max_rarity_upgrades(ctx.tier1, ctx.base_rarity);
                if let Some(Some(sub)) = self.data.substitution_for(REWARD_RARITY_STAR_UPGRADE)
                    && excess > 0
                {
                    let sub = sub.clone()?;
                    for &i in stars.iter().take(excess as usize) {
                        types[i] = Some(sub);
                        subst.insert(i as i64 + 1, REWARD_RARITY_STAR_UPGRADE);
                    }
                }
            }
            let slot_ms: Vec<usize> = types
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    matches!(
                        **t,
                        Some(REWARD_FUSION_PROFILE_UPGRADE)
                            | Some(REWARD_FUSION_PROFILE_FULLY_UNLOCKED)
                    )
                })
                .map(|(i, _)| i)
                .collect();
            if !slot_ms.is_empty() {
                let mut prev = self.slots_at_level(ctx, 0)?;
                let sub = self
                    .data
                    .substitution_for(REWARD_FUSION_PROFILE_UPGRADE)
                    .cloned()
                    .flatten();
                for i in slot_ms {
                    let (s, _) = self.slots_at_milestone(ctx, &types, i as i64 + 1)?;
                    if s <= prev
                        && let Some(sub) = &sub
                    {
                        let sub = sub.clone()?;
                        subst.insert(i as i64 + 1, types[i].unwrap_or(0));
                        types[i] = Some(sub);
                    }
                    prev = s;
                }
            }
        }
        let out = Arc::new((types, subst.keys().copied().collect::<Vec<_>>()));
        self.data
            .validated_types
            .write()
            .unwrap()
            .entry(key)
            .or_insert_with(|| out.clone());
        Ok(out)
    }

    /// `EliteProgression.profile_level_for_target` (legacy helper reused by cs_state).
    fn profile_level_for_target(&self, root: i64, tier1: i64, target: i64) -> Result<i64, String> {
        let at = |level: i64| -> Result<i64, String> {
            self.full_slot_count(self.profile_index_at_level(root, level)?, tier1)
        };
        let base = at(0)?;
        if target <= base {
            return Ok(0);
        }
        let mut previous = base;
        let mut cumulative = 0i64;
        let desired = target - base;
        let max_steps = self.fusion.profile_count() as i64 + 1;
        for level in 1..max_steps {
            let cur = at(level)?;
            let delta = cur - previous;
            if delta == 0 {
                return Ok(level);
            }
            cumulative += delta;
            if cumulative >= desired {
                return Ok(level);
            }
            previous = cur;
            if self.profile_index_at_level(root, level)?
                == self.profile_index_at_level(root, level + 1)?
            {
                return Ok(level);
            }
        }
        Err(format!("target {target} exceeds profile chain"))
    }

    fn round_robin(full_deltas: &[i64], slots_to_unlock: i64) -> Vec<i64> {
        let mut allocated = vec![0i64; full_deltas.len()];
        let mut need = slots_to_unlock.max(0);
        if need == 0 {
            return allocated;
        }
        let capacity: i64 = full_deltas.iter().map(|&x| x.max(0)).sum();
        if need > capacity {
            need = capacity;
        }
        let (mut idx, mut done) = (0usize, 0i64);
        while done < need {
            if allocated[idx] < full_deltas[idx] {
                allocated[idx] += 1;
                done += 1;
            }
            idx += 1;
            if idx >= full_deltas.len() {
                idx = 0;
            }
        }
        allocated
    }

    /// `EliteProgression.visible_stage_slot_counts`.
    fn visible_stage_slot_counts(
        &self,
        crdb: &str,
        root: i64,
        tier1: i64,
        profile_level: i64,
        target: i64,
    ) -> Result<StageSlotCounts, String> {
        let current_index = self.profile_index_at_level(root, profile_level)?;
        if profile_level <= 0 {
            return self.full_stage_slot_counts(current_index, tier1);
        }
        let previous_index = self.profile_index_at_level(root, profile_level - 1)?;
        let prev = self.full_stage_slot_counts(previous_index, tier1)?;
        let cur = self.full_stage_slot_counts(current_index, tier1)?;
        let prev_total: i64 = prev.iter().map(|(_, c)| *c as i64).sum();
        let unlock_count = (target - prev_total).max(0);
        let n = stage_count_for_tier(tier1);
        let mut full_cat_deltas = Vec::with_capacity(CATEGORY_COUNT);
        for cat in 0..CATEGORY_COUNT {
            let mut delta = 0i64;
            for stage in 0..n {
                let i = cat * n + stage;
                let d = cur[i].1 as i64 - prev[i].1 as i64;
                if d < 0 {
                    return Err(format!(
                        "non-monotone profile slot count {previous_index}->{current_index}: ({}, {stage}) {d}",
                        category_name(cat as u8)
                    ));
                }
                delta += d;
            }
            full_cat_deltas.push(delta);
        }
        let category_unlocks = Self::round_robin(&full_cat_deltas, unlock_count);
        let mut out = prev.clone();
        for (cat, &category_target) in category_unlocks.iter().enumerate() {
            let mut used = 0i64;
            for stage in 0..n {
                let i = cat * n + stage;
                let delta = cur[i].1 as i64 - prev[i].1 as i64;
                let take = delta.min((category_target - used).max(0));
                out[i].1 = (prev[i].1 as i64 + take) as usize;
                used += take;
                if used >= category_target {
                    break;
                }
            }
        }
        let total: i64 = out.iter().map(|(_, c)| *c as i64).sum();
        if total != target {
            return Err(format!(
                "slot allocation mismatch for {crdb}: got {total}, target {target}"
            ));
        }
        Ok(out)
    }

    /// `EliteProgression.cs_state`.
    pub fn cs_state(
        &self,
        crdb: &str,
        milestone_level: i64,
        acquisition: Acquisition,
    ) -> Result<CarStateProgression, String> {
        let ctx = self.context(crdb, acquisition)?;
        let level = milestone_level.min(ctx.max_level).max(0);
        let validated = self.validated_reward_types(&ctx)?;
        let (types, substituted) = (&validated.0, &validated.1);
        let (target, ordinal) = self.slots_at_milestone(&ctx, types, level)?;
        let plevel = self.profile_level_for_target(ctx.base_profile, ctx.tier1, target)?;
        let counts =
            self.visible_stage_slot_counts(crdb, ctx.base_profile, ctx.tier1, plevel, target)?;
        let ups = types
            .iter()
            .enumerate()
            .filter(|(i, t)| (*i as i64) < level && **t == Some(REWARD_RARITY_STAR_UPGRADE))
            .count() as i64;
        let super_rarity_achieved = types
            .iter()
            .take(level as usize)
            .any(|t| *t == Some(REWARD_SUPER_RARITY_STAR_UPGRADE));
        Ok(CarStateProgression {
            crdb: crdb.to_string(),
            acquisition,
            milestone_level: level,
            completed_progress_events: ordinal,
            target_slot_count: target,
            profile_upgrade_level: plevel,
            profile_index: self.profile_index_at_level(ctx.base_profile, plevel)?,
            stage_slot_counts: counts,
            rarity_stars: self.rarity_stars(ctx.tier1, ctx.base_rarity, ups),
            rarity_upgrades: ups,
            super_rarity_achieved,
            substituted_levels: substituted.clone(),
        })
    }

    /// `EliteProgression.cs_slot_grades` grouped per stage in `sorted(loadout.items())` order, as
    /// `progression_build._state_slots_cached` materialises it for E.C. > 0.
    fn ec_slots(&self, st: &CarStateProgression) -> Result<StageSlots, String> {
        let tier1 = self.data.index_tier1(&st.crdb)?;
        let mut out: StageSlots = Vec::new();
        for &((cat, stage), count) in &st.stage_slot_counts {
            if count == 0 {
                continue;
            }
            let grades = self.stage_grades(st.profile_index, tier1, cat, stage)?;
            if count > grades.len() {
                return Err(
                    "IndexError: visible count exceeds active-profile authored slots".into(),
                );
            }
            out.push(((cat, stage), grades[..count].to_vec()));
        }
        // sorted() over (category NAME, stage, slot) keys.
        out.sort_by(|a, b| (category_name(a.0.0), a.0.1).cmp(&(category_name(b.0.0), b.0.1)));
        Ok(out)
    }

    /// `search_space.visible_fusion_stages(B, prof, tier1, {c: top})` truncated to five slots,
    /// in profile-part order (the E.C. 0 branch of `_state_slots_cached`).
    fn base_slots(&self, profile_index: i64, tier1: i64) -> Result<StageSlots, String> {
        let top = max_upgrade_stage_index(tier1)?;
        let Some(profile) = i32::try_from(profile_index)
            .ok()
            .and_then(|i| self.fusion.profile(i))
        else {
            return Ok(Vec::new());
        };
        let tier_idx = tier1 - 1;
        let mut out: StageSlots = Vec::new();
        for part in &profile.parts {
            if tier_idx < 0 || tier_idx as usize >= part.tiers.len() {
                continue;
            }
            let stages = &part.tiers[tier_idx as usize];
            for stage_i in 0..=(top as usize) {
                let ps = stage_i + 1;
                if ps >= stages.len() {
                    break;
                }
                let grades: Vec<i32> = stages[ps].iter().take(5).copied().collect();
                let key = (part.category, stage_i);
                match out.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = grades,
                    None => out.push((key, grades)),
                }
            }
        }
        Ok(out)
    }

    /// `progression_build.state_slots(crdb, ec_level, acquisition)`.
    pub fn state_slots(
        &self,
        crdb: &str,
        ec_level: i64,
        acquisition: Acquisition,
    ) -> Result<(i64, StageSlots), String> {
        if ec_level != 0 {
            let st = self.cs_state(crdb, ec_level, acquisition)?;
            let slots = self.ec_slots(&st)?;
            return Ok((st.profile_index, slots));
        }
        let prof = self.data.base_profile_index(crdb, acquisition)?;
        let tier1 = self.data.index_tier1(crdb)?;
        Ok((prof, self.base_slots(prof, tier1)?))
    }
}

// ------------------------------------------------------------------------------------------------
// Stage-domain legality (search_space.py).

/// `search_space.max_upgrade_stage_index`.
pub fn max_upgrade_stage_index(tier1: i64) -> Result<i64, String> {
    if !(1..=5).contains(&tier1) {
        return Err(format!("tier must be in 1..5, got {tier1}"));
    }
    Ok(if tier1 == 1 { 4 } else { 5 })
}

/// Immutable raw-car facts the build domain needs (decoded once per car).
#[derive(Clone, Debug)]
pub struct CarDomainInfo {
    pub crdb: String,
    pub key: String,
    pub tier1: i64,
    pub is_ev: bool,
    pub needs_restoration: bool,
    /// Authored `UpgradeLevel`s per category, in source row order.
    pub authored: [Vec<i64>; CATEGORY_COUNT],
}

impl CarDomainInfo {
    pub fn from_raw(crdb: &str, raw: &Value) -> Result<Self, String> {
        let tier1 = py_int(field(raw, "BaseCarTier")?, "BaseCarTier")? + 1;
        let key = match raw.get("Key").filter(|v| truthy(Some(v))) {
            Some(v) => py_str(v),
            None => raw
                .get("m_Name")
                .filter(|v| truthy(Some(v)))
                .map(py_str)
                .unwrap_or_default(),
        };
        let mut authored: [Vec<i64>; CATEGORY_COUNT] = std::array::from_fn(|_| Vec::new());
        if let Some(rows) = raw.get("AvailableUpgradeData").and_then(Value::as_array) {
            for row in rows {
                let t = py_int(field(row, "UpgradeType")?, "UpgradeType")?;
                // Python list indexing: negative indexes wrap, out-of-range raises.
                let n = CATEGORY_COUNT as i64;
                if t >= n || t < -n {
                    return Err(format!(
                        "IndexError: UpgradeType {t} out of range for {crdb}"
                    ));
                }
                let cat = if t < 0 { (t + n) as usize } else { t as usize };
                authored[cat].push(py_int(field(row, "UpgradeLevel")?, "UpgradeLevel")?);
            }
        }
        Ok(Self {
            crdb: crdb.to_string(),
            key,
            tier1,
            is_ev: py_int_or_zero(raw.get("IsEVCar"), "IsEVCar")? != 0,
            needs_restoration: py_int_or_zero(raw.get("NeedsRestoration"), "NeedsRestoration")?
                != 0,
            authored,
        })
    }

    pub fn forced_top_stage(&self) -> bool {
        FORCED_TOP_STAGE_CARS.contains(&self.key.as_str())
    }

    /// `search_space.legal_build_stage_options(raw, limits)`.
    pub fn legal_stage_options(
        &self,
        caps: &dyn Fn(u8) -> Option<i64>,
    ) -> Result<[Vec<i32>; CATEGORY_COUNT], String> {
        let tier_cap = max_upgrade_stage_index(self.tier1)?;
        let mut out: [Vec<i32>; CATEGORY_COUNT] = std::array::from_fn(|_| Vec::new());
        for (cat, slot) in out.iter_mut().enumerate() {
            let cap = caps(cat as u8).map_or(tier_cap, |c| tier_cap.min(c));
            let mut levels: Vec<i64> = self.authored[cat]
                .iter()
                .copied()
                .filter(|&x| 0 <= x && x <= cap)
                .collect();
            levels.sort_unstable();
            levels.dedup();
            let mut v = vec![-1i32];
            v.extend(levels.into_iter().map(|x| x as i32));
            *slot = v;
        }
        if self.forced_top_stage() {
            for (cat, slot) in out.iter_mut().enumerate() {
                let forced = self.authored[cat]
                    .iter()
                    .copied()
                    .filter(|&x| 0 <= x && x <= tier_cap)
                    .max();
                let cap = caps(cat as u8);
                *slot = match forced {
                    None => Vec::new(),
                    Some(f) if cap.is_some_and(|c| c < f) => Vec::new(),
                    Some(f) => vec![f as i32],
                };
            }
        }
        let trans = &out[6];
        if self.is_ev && !trans.is_empty() && trans.iter().max().copied().unwrap_or(-1) < 0 {
            for v in out.iter_mut() {
                v.retain(|&x| x < 0);
            }
        }
        Ok(out)
    }

    pub fn restoration_options(&self) -> &'static [&'static str] {
        if self.needs_restoration {
            &["restored", "unrestored"]
        } else {
            &["restored"]
        }
    }

    /// `search_space.validate_restoration_state`.
    pub fn validate_restoration(
        &self,
        requested: Option<&str>,
        requested_repr: Option<&str>,
    ) -> Result<Restoration, String> {
        let st = requested.unwrap_or("restored");
        let opts = self.restoration_options();
        if !opts.contains(&st) {
            let legal = if opts.len() == 1 {
                format!("('{}',)", opts[0])
            } else {
                format!(
                    "({})",
                    opts.iter()
                        .map(|o| format!("'{o}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let shown = requested_repr
                .map(str::to_string)
                .unwrap_or_else(|| format!("'{st}'"));
            return Err(format!(
                "restoration state {shown} is not legal for {} (legal: {legal})",
                self.key
            ));
        }
        Ok(if st == "unrestored" {
            Restoration::Unrestored
        } else {
            Restoration::Restored
        })
    }
}

// ------------------------------------------------------------------------------------------------
// Resolved domain.

#[derive(Clone, Debug)]
pub struct ResolvedBuildDomain {
    pub crdb: String,
    pub tier1: i64,
    pub is_ev: bool,
    pub goal: GoalSpec,
    pub ec_level: i64,
    pub acquisition: Acquisition,
    pub restoration: Restoration,
    pub tuning_allowed: bool,
    pub stage_options: [Vec<i32>; CATEGORY_COUNT],
    pub profile_index: i64,
    /// `BuildSpace.slots` in Python dict order, with per-slot `(grade, unlock level)` classes.
    pub slots: Vec<FusionStageSpec>,
    /// `sorted(BuildSpace.required)` / `sorted(BuildSpace.forbidden)` (category NAME order).
    pub required: Vec<FusionConstraint>,
    pub forbidden: Vec<FusionConstraint>,
    pub pp_min: Option<i32>,
    pub pp_max: Option<i32>,
    pub evo_min: Option<i32>,
    pub evo_max: Option<i32>,
    pub tune_limits: crate::optimizer_context::TuneLimits,
    /// The 30 FPS input phase this request is solved on (`kernel::car_grid`; None = 60 FPS):
    /// not part of the build domain itself, set by the caller for each phase (2026-10-31).
    pub input_grid: Option<i32>,
}

impl ResolvedBuildDomain {
    /// Tuning permission plus the user's tune-search limits.
    pub fn tune_scope(&self) -> crate::optimizer_context::TuneScope {
        crate::optimizer_context::TuneScope {
            allowed: self.tuning_allowed,
            limits: self.tune_limits,
        }
    }

    pub fn request(&self, frame_count: i32, max_time: f64) -> Result<BuildSearchRequest, String> {
        Ok(BuildSearchRequest {
            crdb: self.crdb.clone(),
            metric: self.goal.metric,
            distance: self.goal.run_distance,
            profile_index: i32::try_from(self.profile_index)
                .map_err(|_| "profile index out of range".to_string())?,
            tuning_allowed: self.tuning_allowed,
            tune_limits: self.tune_limits,
            evo_min: self.evo_min,
            evo_max: self.evo_max,
            pp_min: self.pp_min,
            pp_max: self.pp_max,
            frame_count,
            max_time,
            input_grid: self.input_grid,
        })
    }

    pub fn space(&self) -> Result<BuildSearchSpace, String> {
        BuildSearchSpace::new(
            self.stage_options.clone(),
            self.slots.clone(),
            self.required.iter().copied().collect(),
            self.forbidden.iter().copied().collect(),
            self.is_ev,
        )
    }
}

fn constraint_codes(
    rows: &[(String, i64, i64)],
    key: &str,
) -> Result<Vec<FusionConstraint>, String> {
    let mut out = Vec::with_capacity(rows.len());
    for (cat, stage, slot) in rows {
        // Python keys fusion constraints by the canonical UPGRADE_TYPES names.
        let code = match category_code(cat) {
            Some(c) if category_name(c) == cat => c,
            _ => {
                return Err(format!(
                    "{key}: unknown upgrade category {cat:?} (use one of ENGINE, TURBO, INTAKE, NITROUS, BODY, TYRES, TRANSMISSION)"
                ));
            }
        };
        if *stage < 0 || *slot < 0 {
            return Err(format!(
                "{key}: stage and slot must be zero-based non-negative indexes, got [{cat}, {stage}, {slot}]"
            ));
        }
        out.push((code, *stage as usize, *slot as usize));
    }
    out.sort_by(|a, b| (category_name(a.0), a.1, a.2).cmp(&(category_name(b.0), b.1, b.2)));
    out.dedup();
    Ok(out)
}

/// Scenario hook run right after restoration validation (explicit fixed-build stage checks).
pub type StageHook<'a> = &'a dyn Fn(&[Vec<i32>; CATEGORY_COUNT]) -> Result<(), String>;

/// Resolve the full legal build domain of one unresolved request, in `BuildSpace(spec)` order.
pub fn resolve_build_domain(
    progression: &Progression<'_>,
    car: &CarDomainInfo,
    req: &BuildRestrictions,
) -> Result<ResolvedBuildDomain, String> {
    resolve_build_domain_with(progression, car, req, None)
}

/// `resolve_build_domain` with an optional Scenario-position hook for explicit fixed builds.
pub fn resolve_build_domain_with(
    progression: &Progression<'_>,
    car: &CarDomainInfo,
    req: &BuildRestrictions,
    stage_hook: Option<StageHook<'_>>,
) -> Result<ResolvedBuildDomain, String> {
    // Scenario: stage options (with user caps), feasibility, restoration, E.C. level, acquisition.
    let mut stage_options = car.legal_stage_options(&|c| req.cap_for(c))?;
    for (c, opts) in stage_options.iter_mut().enumerate() {
        if let Some(m) = req.stage_mins[c] {
            opts.retain(|&x| x >= m);
        }
    }
    let empty: Vec<&str> = (0..CATEGORY_COUNT)
        .filter(|&c| stage_options[c].is_empty())
        .map(|c| category_name(c as u8))
        .collect();
    if !empty.is_empty() {
        return Err(format!(
            "no legal build under these restrictions (no admissible stage for {})",
            empty.join(", ")
        ));
    }
    let restoration =
        car.validate_restoration(req.restoration.as_deref(), req.restoration_repr.as_deref())?;
    if let Some(hook) = stage_hook {
        hook(&stage_options)?;
    }
    if let Some(e) = &req.ec_level_error {
        return Err(e.clone());
    }
    let ec_level = progression
        .data
        .validate_ec_level(&req.crdb, req.ec_level, restoration)?;
    if let Some(e) = &req.acquisition_error {
        return Err(e.clone());
    }
    let acquisition = req.acquisition;
    let goal = goal_spec(&req.goal)?;

    // BuildSpace: car-state slots, constraints and per-slot fusion classes.
    let (profile_index, slot_table) = progression.state_slots(&req.crdb, ec_level, acquisition)?;
    let required = constraint_codes(&req.fusion_required, "fusion_required")?;
    let forbidden = constraint_codes(&req.fusion_forbidden, "fusion_forbidden")?;
    let tier_idx = car.tier1 - 1;
    let profile_i32 = i32::try_from(profile_index)
        .map_err(|_| format!("profile index {profile_index} out of range"))?;
    let mut slots = Vec::with_capacity(slot_table.len());
    for ((category, stage), grades) in slot_table {
        let classes = (0..grades.len())
            .map(|i| {
                let level = if tier_idx < 0 {
                    None
                } else {
                    progression.fusion.fusion_slot_unlock_level(
                        profile_i32,
                        category,
                        tier_idx as usize,
                        stage + 1,
                        i,
                    )
                };
                (grades[i], level.unwrap_or(-1))
            })
            .collect();
        slots.push(FusionStageSpec {
            category,
            stage,
            grades,
            classes,
        });
    }
    Ok(ResolvedBuildDomain {
        crdb: req.crdb.clone(),
        tier1: car.tier1,
        is_ev: car.is_ev,
        goal,
        ec_level,
        acquisition,
        restoration,
        tuning_allowed: restoration != Restoration::Unrestored,
        stage_options,
        profile_index,
        slots,
        required,
        forbidden,
        pp_min: req.pp_min,
        pp_max: req.pp_max,
        evo_min: req.evo_min,
        evo_max: req.evo_max,
        tune_limits: req.tune_limits,
        input_grid: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn float32_lerp_truncates_like_fcvtzs() {
        // ordinal 1 of 0..3 between 96 and 135 slots: 96 + 13 = 109 exactly representable.
        assert_eq!(trunc_float32_lerp(1, 0, 3, 96, 135), 109);
        assert_eq!(trunc_float32_lerp(2, 0, 3, 96, 135), 122);
        assert_eq!(trunc_float32_lerp(1, 0, 7, 10, 20), 11);
    }

    #[test]
    fn stage_options_follow_tier_caps_forced_and_ev_rules() {
        let mut car = CarDomainInfo {
            crdb: "X".into(),
            key: "X".into(),
            tier1: 1,
            is_ev: false,
            needs_restoration: false,
            authored: std::array::from_fn(|_| vec![0, 1, 2, 3, 4, 5]),
        };
        let none = |_c: u8| None;
        let opts = car.legal_stage_options(&none).unwrap();
        assert_eq!(opts[0], vec![-1, 0, 1, 2, 3, 4]);
        car.tier1 = 3;
        let caps = |c: u8| if c == 0 { Some(2) } else { None };
        let opts = car.legal_stage_options(&caps).unwrap();
        assert_eq!(opts[0], vec![-1, 0, 1, 2]);
        assert_eq!(opts[1], vec![-1, 0, 1, 2, 3, 4, 5]);
        car.key = "Koenigsegg_AgeraR_2013".into();
        let opts = car.legal_stage_options(&caps).unwrap();
        assert!(opts[0].is_empty());
        assert_eq!(opts[1], vec![5]);
        car.key = "X".into();
        car.is_ev = true;
        let caps = |c: u8| if c == 6 { Some(-1) } else { None };
        let opts = car.legal_stage_options(&caps).unwrap();
        assert!(opts.iter().all(|v| v == &vec![-1]));
    }

    #[test]
    fn stage_mins_and_tune_limits_parse() {
        let r = BuildRestrictions::from_json(&json!({
            "car": "X", "goal": "quarter_mile", "stage_mins": {"ENGINE": 3, "TURBO": -1, "BODY": null},
            "tune_limits": {"final_drive": [2.5, 4.0], "nitrous": [0, 100], "tyre_pressure": [20, 80]}
        })).unwrap();
        assert_eq!(r.stage_mins, [Some(3), None, None, None, None, None, None]);
        assert_eq!(
            r.tune_limits.ticks,
            [Some((250, 400)), None, Some((20, 80))]
        );
        let bad = |v: serde_json::Value| BuildRestrictions::from_json(&v).is_err();
        assert!(bad(
            json!({"car": "X", "goal": "quarter_mile", "stage_mins": {"MOTOR": 1}})
        ));
        assert!(bad(
            json!({"car": "X", "goal": "quarter_mile", "stage_mins": {"ENGINE": 6}})
        ));
        assert!(bad(
            json!({"car": "X", "goal": "quarter_mile", "tune_limits": {"final_drive": [4.0, 2.5]}})
        ));
        assert!(bad(
            json!({"car": "X", "goal": "quarter_mile", "tune_limits": {"final_drive": [1.5, 2.5]}})
        ));
        assert!(bad(
            json!({"car": "X", "goal": "quarter_mile", "tune_limits": {"nitrous": [0.5, 2]}})
        ));
        assert!(bad(
            json!({"car": "X", "goal": "quarter_mile", "tune_limits": {"boost": [0, 1]}})
        ));
    }

    #[test]
    fn request_parsing_mirrors_python_defaults() {
        let r = BuildRestrictions::from_json(&json!({
            "car": "Mini_CooperS_2014", "goal": "quarter_mile", "ec_level": null,
            "acquisition": "", "stage_caps": {"ENGINE": 2, "TURBO": null},
            "fusion_required": [["NITROUS", 5, 1]], "pp_max": 500
        }))
        .unwrap();
        assert_eq!(r.ec_level, 0);
        assert_eq!(r.acquisition, Acquisition::Gacha);
        assert_eq!(r.cap_for(0), Some(2));
        assert_eq!(r.cap_for(1), None);
        assert_eq!(r.pp_max, Some(500));
        assert_eq!(
            constraint_codes(&r.fusion_required, "x").unwrap(),
            vec![(3, 5, 1)]
        );
        let bad =
            BuildRestrictions::from_json(&json!({"car": "X", "goal": "q", "acquisition": "store"}))
                .unwrap();
        assert_eq!(
            bad.acquisition_error.as_deref(),
            Some("acquisition must be one of ('gacha', 'shop'), got 'store'")
        );
        assert!(goal_spec("q").is_err());
        assert_eq!(goal_spec("half_speed_trap").unwrap().metric, 6);
    }
}
