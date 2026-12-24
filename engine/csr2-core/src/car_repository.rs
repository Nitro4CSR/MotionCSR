//! Native source-data repository for car construction.
//!
//! This boundary removes Python JSON dictionaries from the recurring car-build path.  The
//! repository decodes the immutable source assets directly in Rust, owns the global sampled-curve
//! cache and fusion resolver, and lazily constructs one persistent `PersistentCarBuilder` per
//! CRDB key.  Python remains an oracle/fallback during migration, but is no longer required to
//! pack base/upgrades/curves into the native builder once this boundary is compiled.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::Value;

use crate::animation_curve::{AnimationKey, sample_animation_curve};
use crate::build_domain::{
    Acquisition, BuildRestrictions, CarDomainInfo, CarStateProgression, DEFAULT_FRAME_COUNT,
    DEFAULT_MAX_TIME, Progression, ProgressionData, ResolvedBuildDomain, StageHook,
    resolve_build_domain, resolve_build_domain_with,
};
use crate::build_search::{
    BuildSearchConfig, BuildSearchObserver, BuildSearchResult, SilentObserver,
    search_builds_observed,
};
use crate::car_data::{
    CarBaseSpec, CarBuildResult, CarUpgradeSpec, PersistentCarBuilder, SourceCurveData,
    UpgradeStageInput,
};
use crate::control_search::Control;
use crate::fusion::{
    FusionPartData, FusionProfile, FusionProfilePart, FusionResolver, category_code,
};
use crate::kernel::{self, Car, Curve, curve_u};
use crate::optimizer_context::{
    OptimizerContext, OptimizerMetadata, RatingConfig, TuningCriterion,
};
use crate::prerace::PreCar;
use crate::race_setup::RaceSetup;
use crate::search_context::{OptimizerRunResult, SearchContext};
use crate::sha256::{Sha256, sha256_hex};
use crate::sweep::Mode;
use crate::tune_setup::TuneSetup;

const TORQUE_SAMPLES: usize = 200;
const WHEEL_SAMPLES: usize = 100;

#[derive(Clone, Debug)]
pub struct CarTemplateSpec {
    pub crdb: String,
    pub tier1: i32,
    pub is_ev: bool,
    // Keep the complete historical template, including fields overwritten by build(), so the
    // resulting Python dict preserves insertion order as well as values during migration.
    pub mass: f64,
    pub cd: f64,
    pub width: f64,
    pub height: f64,
    pub wheel_radius: f64,
    pub rolling_friction_coefficient: f64,
    pub road_friction_coefficient: f64,
    pub grip: f64,
    pub tire_width: f64,
    pub front_driven: i64,
    pub rear_driven: i64,
    pub gear_ratios: Vec<f64>,
    pub final_drive: f64,
    pub clutch_delay: f64,
    pub clutch_delay_first: f64,
    pub effective_clutch_delay: f64,
    pub gear_shift_time: f64,
    pub redline: f64,
    pub physics_redline_rpm: f64,
    pub extra_rpm: f64,
    pub optimal_launch_rpm: f64,
    pub engine_rev_rate: f64,
    pub rev_limiter_time: f64,
    pub tplm: f64,
    pub nitrous_time: f64,
    pub nitrous_hp: f64,
    pub nitrous_continuous: bool,
    pub super_nitrous_time: f64,
    pub super_nitrous_hp: f64,
    pub super_nitrous_grip: f64,
    pub base_pp: i64,
}

#[derive(Debug)]
pub struct LoadedCarData {
    pub builder: Arc<PersistentCarBuilder>,
    pub template: CarTemplateSpec,
    /// Concrete 100-sample wheel curves, including Unity defaults when the authored reference is null.
    pub spin_curve: SourceCurveData,
    pub grip_curve: SourceCurveData,
}

/// Fully assembled native build state.  Unlike the migration-era Python dictionary this object
/// keeps the final torque samples and all immutable source scalars in Rust and can construct the
/// exact race-kernel `Car` and optimizer `TuneSetup` without a Python `Sim`/`SampledCurve` roundtrip.
#[derive(Clone, Debug)]
pub struct BuiltCar {
    pub template: CarTemplateSpec,
    /// Exact fitted zero-based source stages (-1 == stock) used for this assembled build.
    pub fitted_stages: [i32; crate::fusion::CATEGORY_COUNT],
    pub build: CarBuildResult,
    pub spin_curve: SourceCurveData,
    pub grip_curve: SourceCurveData,
}

#[inline]
fn peak_hp_exact(curve: &Curve, idle: f32, true_red: f32, redline: f32) -> f32 {
    // Sim.run / Engine::CalculatePeakHorsePower: scan the sampled curve in exact binary32 0.01
    // increments, keep the first strict peak not above the effective redline, then resample that
    // RPM and floor the final horsepower.  Keep the statement boundaries explicit.
    let step = 0.01f32;
    let mut u = 0.0f32;
    let mut peak_power = 0.0f32;
    let mut peak_rpm = 0.0f32;
    let span = true_red - idle;
    loop {
        let sample_rpm = (span * u) + idle;
        let sample_torque = curve_u(curve, u);
        let sample_power = (sample_rpm * sample_torque) / 5252.0f32;
        let keep_old = sample_power <= peak_power || sample_rpm > redline;
        u += step;
        if !keep_old {
            peak_rpm = sample_rpm;
            peak_power = sample_power;
        }
        if u > 1.0f32 {
            break;
        }
    }
    let mut norm = (peak_rpm - idle) / (true_red - idle);
    if norm < 0.0f32 {
        norm = 0.0f32;
    } else if norm > 1.0f32 {
        norm = 1.0f32;
    }
    let peak_torque = curve_u(curve, norm);
    let hp = (peak_rpm * peak_torque) / 5252.0f32;
    hp.floor()
}

impl LoadedCarData {
    /// Assemble a build while keeping the result and immutable template wholly native.
    pub fn build_native(
        &self,
        stages: Option<[i32; crate::fusion::CATEGORY_COUNT]>,
        profile_index: Option<i32>,
        fusions: bool,
        include_fusion_nitrous: bool,
        fusion_loadout: Option<&HashMap<(u8, usize, usize), i32>>,
    ) -> BuiltCar {
        let fitted_stages = self.builder.resolved_stages(stages);
        BuiltCar {
            template: self.template.clone(),
            fitted_stages,
            build: self.builder.build(
                Some(fitted_stages),
                profile_index,
                fusions,
                include_fusion_nitrous,
                fusion_loadout,
            ),
            spin_curve: self.spin_curve.clone(),
            grip_curve: self.grip_curve.clone(),
        }
    }
}

impl BuiltCar {
    /// Build the immutable Rust race-kernel car directly from the assembled car data.
    ///
    /// Torque, RPM-extra-wheelspin and wheelspin-vs-grip curves are repository-owned here;
    /// constructing the native race car no longer needs Python `SampledCurve` payloads.
    pub fn kernel_car(
        &self,
        rev_limiter_delta: f64,
        engine_dampening: f64,
        misfire: f64,
        limp: f64,
        multiplayer_idle_rpm_offset: f64,
    ) -> Result<Car, String> {
        let torque_data = self
            .build
            .torque
            .as_ref()
            .ok_or_else(|| format!("{} has no sampled torque curve", self.template.crdb))?;
        let torque = Curve::new(torque_data.values.clone())?;
        let idle = torque_data.min_x;
        let true_red = torque_data.max_x;
        let redline = (self.build.physics_redline_rpm + rev_limiter_delta) as f32;
        let engine_span = true_red - idle;
        let force_span = (((true_red as f64) - (idle as f64)).max(1.0)) as f32;
        let peak_hp = peak_hp_exact(&torque, idle, true_red, redline);

        let ngears = self.build.gear_ratios.len();
        if !(1..=kernel::MAX_GEARS).contains(&ngears) {
            return Err(format!("bad gear count {ngears}"));
        }

        let spin_min = self.spin_curve.min_x;
        let spin_span = self.spin_curve.max_x - spin_min;
        let spin = Some(Curve::new(self.spin_curve.values.clone())?);
        let grip_lo = self.grip_curve.min_x;
        let grip_span = self.grip_curve.max_x - grip_lo;
        let grip = Some(Curve::new(self.grip_curve.values.clone())?);

        let effective_clutch = if self.build.effective_clutch_delay < 0.1 {
            0.1
        } else {
            self.build.effective_clutch_delay
        };
        Ok(Car {
            ngears: ngears as i32,
            r: self.template.wheel_radius as f32,
            pi_f32: std::f32::consts::PI,
            redline,
            idle,
            engine_span,
            force_span,
            rev_rate: self.build.engine_rev_rate as f32,
            rev_limiter_time: self.template.rev_limiter_time as f32,
            cd_first: self.build.clutch_delay_first as f32,
            cd_other: effective_clutch as f32,
            peak_hp,
            tplm: self.build.tplm as f32,
            dampening: engine_dampening as f32,
            misfire: misfire as f32,
            limp: limp as f32,
            ft: 1.355_818_f32,
            hp2tq: 5252.0f32,
            mph: 2.236_f32,
            dt: (1.0f64 / 60.0f64) as f32,
            inv150: 0.014_906_667_f32,
            efric_max: 200.0f32,
            spin_max: 99999.9f32,
            eps_clutch: 0.0001f32,
            nos_gate: 0.400f32,
            quarter: 402.325_f32,
            half: 804.65_f32,
            mile: 1_609.3_f32,
            dt_d: 1.0f64 / 60.0f64,
            torque,
            spin,
            spin_min,
            spin_span,
            grip,
            grip_lo,
            grip_span,
            mult_after_launch_hold_offset: multiplayer_idle_rpm_offset as f32,
            shift_guard: crate::kernel::shift_guard(),
            // every frame; a 30 FPS search sets its grid (`OptimizerContext::set_input_grid`)
            input_phase: -1,
            goal_sm: 0,
            weather: crate::kernel::weather(),
        })
    }

    /// Persistent native race setup: final race-kernel car + optimizer TuneSetup + exact
    /// countdown/grid constants.  This removes Python car-dictionary/Sim reconstruction from
    /// launch-state generation and exact live-player race evaluation.
    pub fn race_setup(
        &self,
        weights: Vec<f64>,
        rev_limiter_delta: f64,
        engine_dampening: f64,
        misfire: f64,
        limp: f64,
        multiplayer_idle_rpm_offset: f64,
    ) -> Result<RaceSetup, String> {
        let car = self.kernel_car(
            rev_limiter_delta,
            engine_dampening,
            misfire,
            limp,
            multiplayer_idle_rpm_offset,
        )?;
        let tune_setup = self.tune_setup(weights)?;
        let torque = self
            .build
            .torque
            .as_ref()
            .ok_or_else(|| format!("{} has no sampled torque curve", self.template.crdb))?;
        let pre_car = PreCar {
            idle: torque.min_x,
            // Countdown physics uses physicsRedlineRPM, not the optional race-engine limiter delta.
            redline: self.build.physics_redline_rpm as f32,
            rev_rate: self.build.engine_rev_rate as f32,
            rev_limiter_time: self.template.rev_limiter_time as f32,
            dt: (1.0f64 / 60.0f64) as f32,
        };
        Ok(RaceSetup::new(car, tune_setup, pre_car))
    }

    /// Native optimizer tune setup for this build. This is the exact field order previously packed
    /// by `native_bridge.make_tune_setup` from a Python car dictionary.
    pub fn tune_setup(&self, weights: Vec<f64>) -> Result<TuneSetup, String> {
        let fields = vec![
            self.build.final_drive,
            self.build.mass,
            self.template.rolling_friction_coefficient,
            self.template.width,
            self.template.height,
            self.build.cd,
            self.template.road_friction_coefficient,
            self.build.grip,
            self.template.tire_width,
            self.template.rear_driven as f64,
            self.template.front_driven as f64,
            self.template.wheel_radius,
            self.build.nitrous_hp,
            self.build.nitrous_time,
            0.0, // consumableNitrousBodyFactor is absent from the current source build contract.
            self.build.physics_redline_rpm,
        ];
        TuneSetup::new(fields, self.build.gear_ratios.clone(), weights)
    }
}

#[derive(Debug, Clone)]
struct TuningWeightTable {
    first_by_tier: HashMap<i32, [Option<f32>; 6]>,
    by_car_tier: HashMap<(String, i32), [Option<f32>; 6]>,
}

impl TuningWeightTable {
    fn weights_for(&self, crdb: &str, tier1: i32) -> Vec<f64> {
        // Preserve the migration-era physics defaults for missing subtypes: only tyre-grip
        // subtype 4 defaults to 1.0; every other consumer defaults to zero.
        let mut out = [0.0f32, 0.0f32, 0.0f32, 1.0f32, 0.0f32, 0.0f32];
        if let Some(row) = self.first_by_tier.get(&tier1) {
            for (dst, src) in out.iter_mut().zip(row.iter()) {
                if let Some(v) = src {
                    *dst = *v;
                }
            }
        }
        if let Some(row) = self.by_car_tier.get(&(crdb.to_string(), tier1)) {
            for (dst, src) in out.iter_mut().zip(row.iter()) {
                if let Some(v) = src {
                    *dst = *v;
                }
            }
        }
        out.into_iter().map(|x| x as f64).collect()
    }
}

fn parse_tuning_weights(meta_dir: &Path) -> Result<TuningWeightTable, String> {
    let root = crate::metadata::load(meta_dir, "CarTuningData")?;
    let rows = field(field(&root, "CarTuningData")?, "CarTuningEntries")?
        .as_array()
        .ok_or_else(|| "CarTuningEntries is not an array".to_string())?;
    let mut first_by_tier: HashMap<i32, [Option<f32>; 6]> = HashMap::new();
    let mut by_car_tier: HashMap<(String, i32), [Option<f32>; 6]> = HashMap::new();
    for row in rows {
        // Python TuningWeights skips incomplete rows rather than failing the table load.
        let (Some(tier_v), Some(sub_v), Some(pct_v)) = (
            row.get("CarTier"),
            row.get("TuningSubType"),
            row.get("WeightPercentage"),
        ) else {
            continue;
        };
        if tier_v.is_null() || sub_v.is_null() || pct_v.is_null() {
            continue;
        }
        let tier = as_i32(tier_v, "CarTier")?;
        let sub = as_i32(sub_v, "TuningSubType")?;
        if !(1..=6).contains(&sub) {
            continue;
        }
        // CarTuningDatabase::ProcessDataFromJson: explicit binary32 percentage then division by
        // binary32 100.0, matching sim.f32(q(pct) / q(100.0)).
        let pct = as_f64(pct_v, "WeightPercentage")? as f32;
        let weight = pct / 100.0f32;
        let idx = (sub - 1) as usize;
        let fallback = first_by_tier.entry(tier).or_insert([None; 6]);
        if fallback[idx].is_none() {
            fallback[idx] = Some(weight);
        }
        match row.get("CarDBKey") {
            None | Some(Value::Null) => {}
            Some(Value::String(key)) if key.is_empty() => {}
            Some(Value::String(key)) => {
                let car = by_car_tier.entry((key.clone(), tier)).or_insert([None; 6]);
                if car[idx].is_none() {
                    car[idx] = Some(weight);
                }
            }
            Some(_) => return Err("CarDBKey in CarTuningData.meta is not a string/null".into()),
        }
    }
    Ok(TuningWeightTable {
        first_by_tier,
        by_car_tier,
    })
}

/// `CarDataRepository::optimize_pipeline`: the selected run and its tune, whether the warm
/// continuation was selected, and the cold run with its tune (when one ran).
pub type PipelineRun = (
    OptimizerRunResult,
    [f64; 3],
    bool,
    Option<(OptimizerRunResult, [f64; 3])>,
);

#[derive(Debug)]
pub struct CarDataRepository {
    out_dir: PathBuf,
    meta_dir: PathBuf,
    /// Milestone/pricing/aftermarket metadata for the native build-domain resolver, decoded on
    /// first use so ordinary car-build/optimizer calls do not pay for CarPricing parsing.
    progression: OnceLock<Result<Arc<ProgressionData>, String>>,
    domain_cars: RwLock<HashMap<String, Arc<CarDomainInfo>>>,
    /// Native result-cache fingerprints: car-scoped game data (2026-10-15), per-car JSON.
    data_fps: RwLock<HashMap<String, String>>,
    car_fps: RwLock<HashMap<String, String>>,
    perf_fps: RwLock<HashMap<String, String>>,
    global_fp: OnceLock<String>,
    track_tables: OnceLock<Result<crate::track_conditions::Tables, String>>,
    raw_curves: HashMap<String, Vec<AnimationKey>>,
    sampled_curves: RwLock<HashMap<String, SourceCurveData>>,
    sampled_wheel_curves: RwLock<HashMap<String, SourceCurveData>>,
    default_profiles: HashMap<String, i32>,
    fusion: Arc<FusionResolver>,
    optimizer_metadata: Arc<OptimizerMetadata>,
    tuning_weights: Arc<TuningWeightTable>,
    cars: RwLock<HashMap<String, Arc<LoadedCarData>>>,
}

/// Every string value of a JSON document (object keys excluded).
fn string_values<'a>(v: &'a Value, out: &mut std::collections::BTreeSet<&'a str>) {
    match v {
        Value::String(s) => {
            out.insert(s);
        }
        Value::Array(a) => a.iter().for_each(|x| string_values(x, out)),
        Value::Object(o) => o.values().for_each(|x| string_values(x, out)),
        _ => {}
    }
}

/// Car-JSON fields the engine never reads (2026-11-13): sound, livery, showroom and unlock flags,
/// debug rows, Unity bookkeeping, and the index-only display fields that `game_assets` copies
/// into `index.json` for the car list.  They are left out of the performance fingerprint, so cars
/// that differ only here share results.  `ignored_fields_are_never_read` fails if engine code
/// starts reading one of them.
pub const PERFORMANCE_IGNORED_FIELDS: [&str; 22] = [
    "_pathId",
    "CarEngineSound",
    "CarType",
    "CarUnlocksInSeason",
    "CarUnlocksWithGacha",
    "Classified",
    "CosmeticMass",
    "DebugChangeGearAtMPHEV",
    "DefaultCustomisationBundleNames",
    "DefaultLiveryBundleName",
    "DisableNumberPlate",
    "DriveType",
    "EcbValue",
    "EliteOverrideCarAssetID",
    "FlyWheelPower",
    "HypermodEnabledCar",
    "IsAvailableInShowroomAndUpgrade",
    "IsOpenTopCar",
    "IsTunerStarsCar",
    "ManufacturerName",
    "ModelPrefabString",
    "Size",
];

/// Placeholder for the car's own name in the performance fingerprint.
const SELF_NAME: &str = "@CAR";

/// The car JSON as the engine sees it, without the car's identity (`performance_fingerprint`):
/// ignored fields dropped, every curve reference (`..._id`) replaced by the parsed curve keys, a
/// curve's name dropped when its `_id` sibling is present (the engine resolves the id only), and
/// the car's own name in any string replaced by a placeholder.
fn performance_json(
    v: &Value,
    key: &str,
    crdb: &str,
    curves: &HashMap<String, Vec<AnimationKey>>,
) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, x)| {
                    !PERFORMANCE_IGNORED_FIELDS.contains(&k.as_str())
                        && !(x.is_string() && o.contains_key(&format!("{k}_id")))
                })
                .map(|(k, x)| (k.clone(), performance_json(x, k, crdb, curves)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| performance_json(x, "", crdb, curves))
                .collect(),
        ),
        Value::String(text) => match curves.get(text.as_str()) {
            Some(keys) if key.ends_with("_id") => Value::String(format!("curve {keys:?}")),
            _ => Value::String(text.replace(crdb, SELF_NAME)),
        },
        other => other.clone(),
    }
}

fn read_json(path: &Path) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key)
        .ok_or_else(|| format!("missing JSON field {key}"))
}

fn object_field<'a>(v: &'a Value, key: &str) -> Result<&'a serde_json::Map<String, Value>, String> {
    field(v, key)?
        .as_object()
        .ok_or_else(|| format!("JSON field {key} is not an object"))
}

fn array_field<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    field(v, key)?
        .as_array()
        .ok_or_else(|| format!("JSON field {key} is not an array"))
}

fn as_f64(v: &Value, name: &str) -> Result<f64, String> {
    v.as_f64()
        .ok_or_else(|| format!("JSON field {name} is not numeric"))
}

fn as_i32(v: &Value, name: &str) -> Result<i32, String> {
    let n = v
        .as_i64()
        .ok_or_else(|| format!("JSON field {name} is not an integer"))?;
    i32::try_from(n).map_err(|_| format!("JSON field {name} is out of i32 range"))
}

fn as_i64(v: &Value, name: &str) -> Result<i64, String> {
    v.as_i64()
        .ok_or_else(|| format!("JSON field {name} is not an integer"))
}

fn as_boolish(v: &Value, name: &str) -> Result<bool, String> {
    if let Some(b) = v.as_bool() {
        return Ok(b);
    }
    if let Some(n) = v.as_i64() {
        return Ok(n != 0);
    }
    Err(format!("JSON field {name} is not bool/int"))
}

fn as_string(v: &Value, name: &str) -> Result<String, String> {
    v.as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("JSON field {name} is not a string"))
}

fn optional_string(v: Option<&Value>, name: &str) -> Result<Option<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(x) => Ok(Some(as_string(x, name)?)),
    }
}

fn optional_f64(v: Option<&Value>, default: f64, name: &str) -> Result<f64, String> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(x) => as_f64(x, name),
    }
}

fn optional_i32(v: Option<&Value>, default: i32, name: &str) -> Result<i32, String> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(x) => as_i32(x, name),
    }
}

fn optional_boolish(v: Option<&Value>, default: bool, name: &str) -> Result<bool, String> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(x) => as_boolish(x, name),
    }
}

fn parse_f64_array(v: &Value, name: &str) -> Result<Vec<f64>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("JSON field {name} is not an array"))?;
    arr.iter().map(|x| as_f64(x, name)).collect()
}

fn parse_curves(path: &Path) -> Result<HashMap<String, Vec<AnimationKey>>, String> {
    let root = read_json(path)?;
    let obj = root
        .as_object()
        .ok_or_else(|| "curves.json root is not an object".to_string())?;
    let mut out = HashMap::with_capacity(obj.len());
    for (curve_id, curve) in obj {
        let keys = array_field(curve, "keys")?;
        let mut parsed = Vec::with_capacity(keys.len());
        for key in keys {
            let sort_t = as_f64(field(key, "t")?, "curve.t")?;
            parsed.push(AnimationKey {
                sort_t,
                t: sort_t as f32,
                v: as_f64(field(key, "v")?, "curve.v")? as f32,
                in_tangent: as_f64(field(key, "in")?, "curve.in")? as f32,
                out_tangent: as_f64(field(key, "out")?, "curve.out")? as f32,
                weighted_mode: optional_i32(key.get("wm"), 0, "curve.wm")? as i64,
            });
        }
        out.insert(curve_id.clone(), parsed);
    }
    Ok(out)
}

fn parse_fusion(meta_dir: &Path) -> Result<FusionResolver, String> {
    let profile_root = crate::metadata::load(meta_dir, "CarFusionProfileData")?;
    let profiles_value = field(
        field(&profile_root, "CarFusionProfileData")?,
        "CarFusionProfiles",
    )?;
    let profile_rows = profiles_value
        .as_array()
        .ok_or_else(|| "CarFusionProfiles is not an array".to_string())?;
    let mut profiles = Vec::with_capacity(profile_rows.len());
    for profile in profile_rows {
        let index = as_i32(field(profile, "ProfileIndex")?, "ProfileIndex")?;
        let upgrade_to = match profile.get("UpgradeToIndex") {
            None | Some(Value::Null) => None,
            Some(v) => Some(as_i32(v, "UpgradeToIndex")?),
        };
        let mut parts = Vec::new();
        for part in array_field(profile, "Parts")? {
            let part_name = as_string(field(part, "PartName")?, "PartName")?;
            let category = category_code(&part_name)
                .ok_or_else(|| format!("unknown fusion profile part category: {part_name}"))?;
            let mut tiers = Vec::new();
            for tier in array_field(part, "Tiers")? {
                let mut stages = Vec::new();
                for stage in array_field(tier, "Stages")? {
                    let slots = array_field(stage, "Slots")?
                        .iter()
                        .map(|v| as_i32(v, "fusion slot grade"))
                        .collect::<Result<Vec<_>, _>>()?;
                    stages.push(slots);
                }
                tiers.push(stages);
            }
            parts.push(FusionProfilePart { category, tiers });
        }
        profiles.push(FusionProfile {
            index,
            upgrade_to,
            parts,
        });
    }

    let part_root = crate::metadata::load(meta_dir, "CarFusionData")?;
    let parts_value = field(field(&part_root, "CarFusionData")?, "CarFusionParts")?;
    let part_rows = parts_value
        .as_array()
        .ok_or_else(|| "CarFusionParts is not an array".to_string())?;
    let mut parts = Vec::with_capacity(part_rows.len());
    for row in part_rows {
        let category_name = as_string(field(row, "UpgradeType")?, "UpgradeType")?;
        let category = category_code(&category_name)
            .ok_or_else(|| format!("unknown fusion row category: {category_name}"))?;
        let mut effects = Vec::with_capacity(3);
        for n in 1..=3 {
            let type_key = format!("UpgradeEffectType{n}");
            let mult_key = format!("UpgradeEffectMultiplier{n}");
            let effect = row
                .get(&type_key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mult = optional_f64(row.get(&mult_key), 0.0, &mult_key)? as f32;
            effects.push((effect, mult));
        }
        parts.push(FusionPartData {
            car_key: as_string(field(row, "CarDBKey")?, "CarDBKey")?,
            category,
            tier1: as_i32(field(row, "CarTier")?, "CarTier")?,
            grade: as_i32(field(row, "Grade")?, "Grade")?,
            profile_level: as_i32(
                field(row, "FusionProfileUpgradeLevel")?,
                "FusionProfileUpgradeLevel",
            )?,
            effects,
        });
    }
    let fallback_keys = part_rows
        .iter()
        .filter(|r| r["_metadata_fallback"] == true)
        .filter_map(|r| r["CarDBKey"].as_str().map(str::to_string))
        .collect();
    Ok(FusionResolver::new(profiles, parts).with_fallback_keys(fallback_keys))
}

fn parse_optimizer_metadata(meta_dir: &Path) -> Result<OptimizerMetadata, String> {
    let tuning_root = crate::metadata::load(meta_dir, "CarTuningData")?;
    let tuning = field(&tuning_root, "CarTuningData")?;
    let mut criteria = Vec::new();
    for row in array_field(tuning, "CarUnlockCriteria")? {
        let upgrade_type_i32 = as_i32(field(row, "UpgradeType")?, "UpgradeType")?;
        let upgrade_type = usize::try_from(upgrade_type_i32)
            .map_err(|_| format!("UpgradeType out of range: {upgrade_type_i32}"))?;
        if upgrade_type >= crate::fusion::CATEGORY_COUNT {
            return Err(format!("UpgradeType out of range: {upgrade_type}"));
        }
        criteria.push(TuningCriterion {
            tuning_type: as_i32(field(row, "TuningType")?, "TuningType")?,
            upgrade_type,
            upgrade_stage: as_i32(field(row, "UpgradeStage")?, "UpgradeStage")?,
        });
    }

    let physics_root = crate::metadata::load(meta_dir, "PhysicsMetadata")?;
    let physics = field(&physics_root, "PhysicsMetadata")?;
    let pp = field(physics, "CarPPData")?;
    let quarter_obj = object_field(pp, "QuarterMileTimes")?;
    let half_obj = object_field(pp, "HalfMileTimes")?;
    let mut quarter_times = [0.0f32; 9];
    let mut half_times = [0.0f32; 9];
    for (i, n) in (100..=900).step_by(100).enumerate() {
        let key = format!("PP{n}Time");
        quarter_times[i] = as_f64(
            quarter_obj
                .get(&key)
                .ok_or_else(|| format!("missing JSON field {key}"))?,
            &key,
        )? as f32;
        half_times[i] = as_f64(
            half_obj
                .get(&key)
                .ok_or_else(|| format!("missing JSON field {key}"))?,
            &key,
        )? as f32;
    }
    let mut evo_multipliers = [0.0f32; 5];
    for tier in 1..=5 {
        let key = format!("Tier{tier}EPIndexMultiplier");
        evo_multipliers[tier - 1] = as_f64(field(pp, &key)?, &key)? as f32;
    }
    Ok(OptimizerMetadata {
        criteria,
        rating: RatingConfig {
            quarter_times,
            half_times,
            evo_multipliers,
        },
    })
}

fn parse_capabilities(path: &Path) -> Result<HashMap<String, i32>, String> {
    let root = read_json(path)?;
    let obj = root
        .as_object()
        .ok_or_else(|| "car_fusion_capability.json root is not an object".to_string())?;
    let mut out = HashMap::with_capacity(obj.len());
    for (crdb, row) in obj {
        let fpin = match row.get("fpin") {
            None | Some(Value::Null) => 0,
            Some(v) => as_i32(v, "fpin")?,
        };
        out.insert(crdb.clone(), fpin);
    }
    Ok(out)
}

#[inline]
fn default_key(t: f32, v: f32) -> AnimationKey {
    AnimationKey {
        sort_t: t as f64,
        t,
        v,
        in_tangent: 0.0,
        out_tangent: 0.0,
        weighted_mode: 0,
    }
}

fn default_grip_curve() -> Result<SourceCurveData, String> {
    let xs = [
        0.0f32,
        f32::from_bits(0x3E4C_CCCD),
        f32::from_bits(0x3ECC_CCCD),
        f32::from_bits(0x3F19_999A),
        f32::from_bits(0x3F4C_CCCD),
        1.0f32,
    ];
    let keys = xs.into_iter().map(|x| default_key(x, 1.0f32)).collect();
    let (values, min_x, max_x) = sample_animation_curve(keys, WHEEL_SAMPLES)?;
    Ok(SourceCurveData {
        values,
        min_x,
        max_x,
    })
}

fn default_spin_curve() -> Result<SourceCurveData, String> {
    let tv = [
        (0.0f32, 0.0f32),
        (f32::from_bits(0x3DCC_CCCD), 0.0f32),
        (f32::from_bits(0x3E8D_AB9F), f32::from_bits(0x3CDD_2F1B)),
        (f32::from_bits(0x3EE9_374C), f32::from_bits(0x3D1E_ECC0)),
        (f32::from_bits(0x3F3B_4A23), f32::from_bits(0x3D79_DB23)),
        (f32::from_bits(0x3F6B_6AE8), f32::from_bits(0x3DA6_809D)),
        (1.0f32, f32::from_bits(0x3DED_C5D6)),
    ];
    let keys = tv.into_iter().map(|(t, v)| default_key(t, v)).collect();
    let (values, min_x, max_x) = sample_animation_curve(keys, WHEEL_SAMPLES)?;
    Ok(SourceCurveData {
        values,
        min_x,
        max_x,
    })
}

impl CarDataRepository {
    pub fn new(out_dir: impl Into<PathBuf>, meta_dir: impl Into<PathBuf>) -> Result<Self, String> {
        let out_dir = out_dir.into();
        let meta_dir = meta_dir.into();
        // The source files are independent, so they are decoded side by side (2026-11-10: read
        // one after the other they were most of a short request's start-up time).  The
        // progression tables are decoded here too; a failure is kept for the first caller, as
        // the lazy decode did.
        let lost = |_| "data loader thread failed".to_string();
        let (curves, default_profiles, fusion, optimizer_metadata, tuning_weights, progression) =
            std::thread::scope(|s| {
                let profiles =
                    s.spawn(|| parse_capabilities(&out_dir.join("car_fusion_capability.json")));
                let fusion = s.spawn(|| parse_fusion(&meta_dir));
                let optimizer = s.spawn(|| parse_optimizer_metadata(&meta_dir));
                let weights = s.spawn(|| parse_tuning_weights(&meta_dir));
                let progression =
                    s.spawn(|| ProgressionData::load(&out_dir, &meta_dir).map(Arc::new));
                let curves = (|| {
                    let mut raw = parse_curves(&out_dir.join("curves.json"))?;
                    // the curves of the fallback and upcoming files (`fb:` / `up:` ids, never
                    // colliding with the current ones)
                    for stage_curves in crate::car_fallback::curve_files(&out_dir) {
                        for (k, v) in parse_curves(&stage_curves)? {
                            raw.entry(k).or_insert(v);
                        }
                    }
                    Ok::<_, String>(raw)
                })();
                (
                    curves,
                    profiles.join().map_err(lost),
                    fusion.join().map_err(lost),
                    optimizer.join().map_err(lost),
                    weights.join().map_err(lost),
                    progression.join().map_err(lost),
                )
            });
        // errors are reported in the order the files were read before
        let raw_curves = curves?;
        let default_profiles = default_profiles??;
        let fusion = Arc::new(fusion??);
        let optimizer_metadata = Arc::new(optimizer_metadata??);
        let tuning_weights = Arc::new(tuning_weights??);
        let progression = OnceLock::from(progression?);
        Ok(Self {
            out_dir,
            meta_dir,
            progression,
            domain_cars: RwLock::new(HashMap::new()),
            data_fps: RwLock::new(HashMap::new()),
            car_fps: RwLock::new(HashMap::new()),
            perf_fps: RwLock::new(HashMap::new()),
            global_fp: OnceLock::new(),
            track_tables: OnceLock::new(),
            raw_curves,
            sampled_curves: RwLock::new(HashMap::new()),
            sampled_wheel_curves: RwLock::new(HashMap::new()),
            default_profiles,
            fusion,
            optimizer_metadata,
            tuning_weights,
            cars: RwLock::new(HashMap::new()),
        })
    }

    pub fn loaded_car_count(&self) -> usize {
        self.cars.read().unwrap().len()
    }

    pub fn source_curve_count(&self) -> usize {
        self.raw_curves.len()
    }

    /// Tuning unlock and PP/EVO tables parsed once from native metadata assets.
    pub fn optimizer_metadata(&self) -> Arc<OptimizerMetadata> {
        self.optimizer_metadata.clone()
    }

    /// Exact first-match CarTuningData weights for one car, already normalized to runtime f32
    /// fractions and widened to Python/Rust API f64.
    pub fn tuning_weights(&self, crdb: &str) -> Result<Vec<f64>, String> {
        let loaded = self.load_car(crdb)?;
        Ok(self.tuning_weights.weights_for(crdb, loaded.template.tier1))
    }

    /// Construct the coarse optimizer context directly from repository-owned source data.
    ///
    /// Tuning weights, tuning-unlock criteria and PP/EVO metadata are all resolved inside Rust;
    /// callers supply only the requested build and rating-domain choices.  This is the native
    /// context-factory boundary used by the Python-free optimizer path.
    #[allow(clippy::too_many_arguments)]
    pub fn optimizer_context(
        &self,
        crdb: &str,
        stages: Option<[i32; crate::fusion::CATEGORY_COUNT]>,
        profile_index: Option<i32>,
        fusions: bool,
        include_fusion_nitrous: bool,
        fusion_loadout: Option<&HashMap<(u8, usize, usize), i32>>,
        tuning_allowed: impl Into<crate::optimizer_context::TuneScope>,
        evo_min: Option<i32>,
        evo_max: Option<i32>,
    ) -> Result<OptimizerContext, String> {
        let loaded = self.load_car(crdb)?;
        let weights = self.tuning_weights.weights_for(crdb, loaded.template.tier1);
        let actual = loaded.build_native(
            stages,
            profile_index,
            fusions,
            include_fusion_nitrous,
            fusion_loadout,
        );
        let resolved = actual.fitted_stages;
        let reference = loaded.build_native(Some(resolved), None, false, true, None);
        let stock = loaded.build_native(
            Some([-1i32; crate::fusion::CATEGORY_COUNT]),
            None,
            false,
            true,
            None,
        );
        let metadata = self.optimizer_metadata.clone();
        OptimizerContext::new(
            actual,
            reference,
            stock,
            weights,
            metadata.criteria.clone(),
            metadata.rating.clone(),
            tuning_allowed,
            evo_min,
            evo_max,
        )
    }

    /// Construct the persistent native search context without any Python-owned car/tuning data.
    #[allow(clippy::too_many_arguments)]
    pub fn search_context(
        &self,
        crdb: &str,
        metric: i32,
        distance: f64,
        stages: Option<[i32; crate::fusion::CATEGORY_COUNT]>,
        profile_index: Option<i32>,
        fusions: bool,
        include_fusion_nitrous: bool,
        fusion_loadout: Option<&HashMap<(u8, usize, usize), i32>>,
        tuning_allowed: impl Into<crate::optimizer_context::TuneScope>,
        evo_min: Option<i32>,
        evo_max: Option<i32>,
        frame_count: i32,
        max_time: f64,
        input_grid: Option<i32>,
    ) -> Result<SearchContext, String> {
        let mut optimizer = self.optimizer_context(
            crdb,
            stages,
            profile_index,
            fusions,
            include_fusion_nitrous,
            fusion_loadout,
            tuning_allowed.into(),
            evo_min,
            evo_max,
        )?;
        // the input grid of this search (30 FPS, 2026-10-30), before the launch table is built
        optimizer.set_input_grid(input_grid);
        SearchContext::new(Arc::new(optimizer), metric, distance, frame_count, max_time)
    }

    /// Construct the full cold-search context and execute the optimizer in one repository call.
    ///
    /// This is the first top-level native optimizer entrypoint: no Python `Scenario`, tuning-weight
    /// mapping or intermediate search-context handle is required once request/build choices have
    /// crossed the API boundary.  The returned tune values are resolved before the temporary
    /// context is dropped, so callers do not need Python-owned tune axes either.
    #[allow(clippy::too_many_arguments)]
    pub fn optimize_cold(
        &self,
        crdb: &str,
        metric: i32,
        distance: f64,
        stages: Option<[i32; crate::fusion::CATEGORY_COUNT]>,
        profile_index: Option<i32>,
        fusions: bool,
        include_fusion_nitrous: bool,
        fusion_loadout: Option<&HashMap<(u8, usize, usize), i32>>,
        tuning_allowed: impl Into<crate::optimizer_context::TuneScope>,
        evo_min: Option<i32>,
        evo_max: Option<i32>,
        frame_count: i32,
        max_time: f64,
        input_grid: Option<i32>,
        threads: usize,
        mode: Mode,
    ) -> Result<(OptimizerRunResult, [f64; 3]), String> {
        let context = self.search_context(
            crdb,
            metric,
            distance,
            stages,
            profile_index,
            fusions,
            include_fusion_nitrous,
            fusion_loadout,
            tuning_allowed.into(),
            evo_min,
            evo_max,
            frame_count,
            max_time,
            input_grid,
        )?;
        let out = context.optimize_cold(threads, mode)?;
        let tune = [
            context.optimizer.axes[0][out.key[0]],
            context.optimizer.axes[1][out.key[1]],
            context.optimizer.axes[2][out.key[2]],
        ];
        Ok((out, tune))
    }

    /// Execute cold + optional warm finalist optimization in one repository-owned SearchContext.
    /// This keeps all race caches, evaluation accounting and sticky certificate state native across
    /// both candidate paths and returns whether the warm continuation was the selected result.
    #[allow(clippy::too_many_arguments)]
    pub fn optimize_pipeline(
        &self,
        crdb: &str,
        metric: i32,
        distance: f64,
        stages: Option<[i32; crate::fusion::CATEGORY_COUNT]>,
        profile_index: Option<i32>,
        fusions: bool,
        include_fusion_nitrous: bool,
        fusion_loadout: Option<&HashMap<(u8, usize, usize), i32>>,
        tuning_allowed: impl Into<crate::optimizer_context::TuneScope>,
        evo_min: Option<i32>,
        evo_max: Option<i32>,
        frame_count: i32,
        max_time: f64,
        input_grid: Option<i32>,
        warm: Option<(f64, [f64; 3], Vec<i64>, Control)>,
        cold: bool,
        threads: usize,
        mode: Mode,
    ) -> Result<PipelineRun, String> {
        let context = self.search_context(
            crdb,
            metric,
            distance,
            stages,
            profile_index,
            fusions,
            include_fusion_nitrous,
            fusion_loadout,
            tuning_allowed,
            evo_min,
            evo_max,
            frame_count,
            max_time,
            input_grid,
        )?;
        let (out, warm_won, cold_out) = context.optimize_pipeline(warm, cold, threads, mode)?;
        let tune = [
            context.optimizer.axes[0][out.key[0]],
            context.optimizer.axes[1][out.key[1]],
            context.optimizer.axes[2][out.key[2]],
        ];
        let cold_out = cold_out.map(|cold| {
            let cold_tune = [
                context.optimizer.axes[0][cold.key[0]],
                context.optimizer.axes[1][cold.key[1]],
                context.optimizer.axes[2][cold.key[2]],
            ];
            (cold, cold_tune)
        });
        Ok((out, tune, warm_won, cold_out))
    }

    /// Car-scoped game-data fingerprint (2026-10-15): SHA-256 over every value the engine derives
    /// from the global game data for this car.  It keyed the result cache until 2026-11-13
    /// (`performance_fingerprint` now covers the same inputs without the car's name) and is still
    /// printed by `--data-fingerprints` to show which cars an update touched.  The repository is
    /// the only reader of game data (`out/` and the metadata), and each input below is taken from
    /// its parsed form exactly as the engine consumes it, independent of file formatting, ordering
    /// or the data selection:
    /// * the curves (`out/curves.json`, fallback `fb:` curves) named by any string of the car JSON;
    /// * the car's fusion capability (`car_fusion_capability.json` `fpin`);
    /// * the CarTuningData weights of the car at its tier, and the tuning-unlock criteria plus the
    ///   PhysicsMetadata PP/EVO tables (`OptimizerMetadata`);
    /// * every fusion profile and the car's matching CarFusionData buckets (`FusionResolver`);
    /// * the car's progression inputs: pricing rows, resolved milestone scheme, reward
    ///   substitutions, rarity ladders and its `index.json` tier (`ProgressionData`).
    ///
    /// The car's own JSON is the separate `car_fingerprint`.  Any new reader of game data must add
    /// its car-scoped input here.
    pub fn data_fingerprint(&self, crdb: &str) -> Result<String, String> {
        if let Some(hit) = self.data_fps.read().unwrap().get(crdb).cloned() {
            return Ok(hit);
        }
        let car = read_json(&self.car_file(crdb)?)?;
        let loaded = self.load_car(crdb)?;
        let mut h = Sha256::new();
        let mut put = |tag: &str, text: &str| {
            h.update(tag.as_bytes());
            h.update(&[0]);
            h.update(&(text.len() as u64).to_le_bytes());
            h.update(text.as_bytes());
        };
        put("schema", "csr2-data-fingerprint-v3-per-car");
        let mut strings = std::collections::BTreeSet::new();
        string_values(&car, &mut strings);
        for id in strings {
            if let Some(keys) = self.raw_curves.get(id) {
                put("curve", &format!("{id:?} {keys:?}"));
            }
        }
        put(
            "fusion_capability",
            &format!("{:?}", self.default_profiles.get(crdb)),
        );
        put(
            "tuning_weights",
            &format!(
                "{:?}",
                self.tuning_weights.weights_for(crdb, loaded.template.tier1)
            ),
        );
        put(
            "optimizer_metadata",
            &format!("{:?}", self.optimizer_metadata),
        );
        put("fusion", &self.fusion.car_inputs(crdb));
        put(
            "progression",
            &match self.progression_data() {
                Ok(p) => p.car_inputs(crdb),
                Err(e) => format!("error {e}"),
            },
        );
        let fp = h.hex();
        self.data_fps
            .write()
            .unwrap()
            .insert(crdb.to_string(), fp.clone());
        Ok(fp)
    }

    /// Name-free performance fingerprint (2026-11-13): SHA-256 over every input the engine takes
    /// for this car, with the car's own identity removed: the car JSON as `performance_json`
    /// leaves it, and the car-scoped game data of `data_fingerprint` (fusion capability, tuning
    /// weights, PP/EVO tables, fusion buckets, progression inputs) with the car's name replaced by
    /// the same placeholder, and the car's hypermod eligibility in each track condition.  Two cars with the same fingerprint race identically for every build,
    /// tune and control, and have the same build domain, so every optimizer result of one is the
    /// result of the other (`--twins` lists them; the result cache is keyed by this fingerprint).
    pub fn performance_fingerprint(&self, crdb: &str) -> Result<String, String> {
        if let Some(hit) = self.perf_fps.read().unwrap().get(crdb).cloned() {
            return Ok(hit);
        }
        let car = read_json(&self.car_file(crdb)?)?;
        let loaded = self.load_car(crdb)?;
        let anon = |text: String| text.replace(crdb, SELF_NAME);
        let mut h = Sha256::new();
        let mut put = |tag: &str, text: &str| {
            h.update(tag.as_bytes());
            h.update(&[0]);
            h.update(&(text.len() as u64).to_le_bytes());
            h.update(text.as_bytes());
        };
        put("schema", "csr2-performance-fingerprint-v1");
        put(
            "car",
            &crate::result_cache::canonical_json(&performance_json(
                &car,
                "",
                crdb,
                &self.raw_curves,
            )),
        );
        put(
            "fusion_capability",
            &format!("{:?}", self.default_profiles.get(crdb)),
        );
        put(
            "tuning_weights",
            &anon(format!(
                "{:?}",
                self.tuning_weights.weights_for(crdb, loaded.template.tier1)
            )),
        );
        put(
            "global",
            self.global_fp
                .get_or_init(|| sha256_hex(format!("{:?}", self.optimizer_metadata).as_bytes())),
        );
        put("fusion", &anon(self.fusion.car_inputs(crdb)));
        put(
            "progression",
            &anon(match self.progression_data() {
                Ok(p) => p.car_inputs(crdb),
                Err(e) => format!("error {e}"),
            }),
        );
        put(
            "track_conditions",
            &match self
                .track_tables
                .get_or_init(|| crate::track_conditions::Tables::load(Some(&self.meta_dir)))
            {
                Ok(t) => crate::track_conditions::car_inputs(t, crdb),
                Err(e) => format!("error {e}"),
            },
        );
        let fp = h.hex();
        self.perf_fps
            .write()
            .unwrap()
            .insert(crdb.to_string(), fp.clone());
        Ok(fp)
    }

    /// Cars with identical performance (2026-11-13): the groups of two or more cars of the
    /// current data selection that share a `performance_fingerprint`, each sorted, by first name.
    /// Cars whose data does not load are left out (they have no results to share).
    pub fn performance_twins(&self) -> Result<Vec<Vec<String>>, String> {
        use rayon::prelude::*;
        let index = crate::car_fallback::effective_index(
            &self.out_dir,
            crate::metadata::data_mode(&self.meta_dir),
        )?;
        let cars: Vec<&String> = index.keys().collect();
        let fps: Vec<(String, &String)> = cars
            .par_iter()
            .filter_map(|c| self.performance_fingerprint(c).ok().map(|fp| (fp, *c)))
            .collect();
        let mut by: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for (fp, car) in fps {
            by.entry(fp).or_default().push(car.clone());
        }
        let mut groups: Vec<Vec<String>> = by
            .into_values()
            .filter(|g| g.len() > 1)
            .map(|mut g| {
                g.sort();
                g
            })
            .collect();
        groups.sort();
        Ok(groups)
    }

    /// SHA-256 of one car's source JSON (`out/cars/<crdb>.json`).
    pub fn car_fingerprint(&self, crdb: &str) -> Result<String, String> {
        if let Some(hit) = self.car_fps.read().unwrap().get(crdb).cloned() {
            return Ok(hit);
        }
        let path = self.car_file(crdb)?;
        let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let fp = sha256_hex(&bytes);
        self.car_fps
            .write()
            .unwrap()
            .insert(crdb.to_string(), fp.clone());
        Ok(fp)
    }

    /// Game metadata directory of this repository.
    pub fn meta_path(&self) -> Option<&std::path::Path> {
        Some(&self.meta_dir)
    }

    /// Game-data `out` directory of this repository.
    pub fn out_path(&self) -> &std::path::Path {
        &self.out_dir
    }

    /// Lazily decoded progression metadata (CarMilestoneData / CarPricing / AftermarketConfig /
    /// index.json).  A decoding failure is cached and reported on every build-domain call.
    pub fn progression_data(&self) -> Result<Arc<ProgressionData>, String> {
        self.progression
            .get_or_init(|| ProgressionData::load(&self.out_dir, &self.meta_dir).map(Arc::new))
            .clone()
    }

    /// Raw-car facts used by the build domain (authored stages, tier, EV/restoration flags).
    pub fn car_domain_info(&self, crdb: &str) -> Result<Arc<CarDomainInfo>, String> {
        if let Some(hit) = self.domain_cars.read().unwrap().get(crdb).cloned() {
            return Ok(hit);
        }
        let raw = read_json(&self.car_file(crdb)?)?;
        let info = Arc::new(CarDomainInfo::from_raw(crdb, &raw)?);
        Ok(self
            .domain_cars
            .write()
            .unwrap()
            .entry(crdb.to_string())
            .or_insert(info)
            .clone())
    }

    /// Native `elite_progression.cs_state` for one car state (diagnostics / differential tests).
    pub fn car_state_progression(
        &self,
        crdb: &str,
        milestone_level: i64,
        acquisition: Acquisition,
    ) -> Result<CarStateProgression, String> {
        let data = self.progression_data()?;
        Progression {
            data: &data,
            fusion: &self.fusion,
        }
        .cs_state(crdb, milestone_level, acquisition)
    }

    /// Native `progression_build.state_slots`: (profile index, visible slot grades per stage).
    pub fn state_slots(
        &self,
        crdb: &str,
        ec_level: i64,
        acquisition: Acquisition,
    ) -> Result<(i64, crate::build_domain::StageSlots), String> {
        let data = self.progression_data()?;
        Progression {
            data: &data,
            fusion: &self.fusion,
        }
        .state_slots(crdb, ec_level, acquisition)
    }

    /// Resolve the complete legal build domain of an unresolved user request.  This replaces the
    /// Python `build_search.BuildSpace` domain derivation for the native build-search owner.
    pub fn resolve_build_domain(
        &self,
        request: &BuildRestrictions,
    ) -> Result<ResolvedBuildDomain, String> {
        let car = self.car_domain_info(&request.crdb)?;
        let data = self.progression_data()?;
        resolve_build_domain(
            &Progression {
                data: &data,
                fusion: &self.fusion,
            },
            &car,
            request,
        )
    }

    /// `resolve_build_domain` with a Scenario-position hook (explicit fixed-build stage checks).
    pub fn resolve_build_domain_with(
        &self,
        request: &BuildRestrictions,
        stage_hook: StageHook<'_>,
    ) -> Result<ResolvedBuildDomain, String> {
        let car = self.car_domain_info(&request.crdb)?;
        let data = self.progression_data()?;
        resolve_build_domain_with(
            &Progression {
                data: &data,
                fusion: &self.fusion,
            },
            &car,
            request,
            Some(stage_hook),
        )
    }

    /// One-call native build search from the unresolved user request: domain resolution,
    /// candidate generation, PP gating, screens, finalists, optimizer runs and final replay.
    pub fn build_search_request(
        &self,
        request: &BuildRestrictions,
        config: &BuildSearchConfig,
        threads: usize,
        mode: Mode,
    ) -> Result<(ResolvedBuildDomain, BuildSearchResult), String> {
        self.build_search_request_observed(request, config, threads, mode, &mut SilentObserver)
    }

    /// `build_search_request` with progress lines / incumbent updates (2026-09-29ak CLI).
    pub fn build_search_request_observed(
        &self,
        request: &BuildRestrictions,
        config: &BuildSearchConfig,
        threads: usize,
        mode: Mode,
        observer: &mut dyn BuildSearchObserver,
    ) -> Result<(ResolvedBuildDomain, BuildSearchResult), String> {
        let domain = self.resolve_build_domain(request)?;
        let space = domain.space()?;
        let search_request = domain.request(DEFAULT_FRAME_COUNT, DEFAULT_MAX_TIME)?;
        let result = search_builds_observed(
            self,
            &search_request,
            &space,
            config,
            threads,
            mode,
            observer,
        )?;
        Ok((domain, result))
    }

    pub fn out_dir(&self) -> &Path {
        &self.out_dir
    }

    pub fn meta_dir(&self) -> &Path {
        &self.meta_dir
    }

    fn sampled_curve(&self, curve_id: &str) -> Result<Option<SourceCurveData>, String> {
        if let Some(hit) = self.sampled_curves.read().unwrap().get(curve_id).cloned() {
            return Ok(Some(hit));
        }
        let Some(keys) = self.raw_curves.get(curve_id) else {
            return Ok(None);
        };
        let (values, min_x, max_x) = sample_animation_curve(keys.clone(), TORQUE_SAMPLES)?;
        let sampled = SourceCurveData {
            values,
            min_x,
            max_x,
        };
        self.sampled_curves
            .write()
            .unwrap()
            .entry(curve_id.to_string())
            .or_insert_with(|| sampled.clone());
        Ok(Some(sampled))
    }

    fn sampled_wheel_curve(&self, curve_id: &str) -> Result<Option<SourceCurveData>, String> {
        if let Some(hit) = self
            .sampled_wheel_curves
            .read()
            .unwrap()
            .get(curve_id)
            .cloned()
        {
            return Ok(Some(hit));
        }
        let Some(keys) = self.raw_curves.get(curve_id) else {
            return Ok(None);
        };
        let (values, min_x, max_x) = sample_animation_curve(keys.clone(), WHEEL_SAMPLES)?;
        let sampled = SourceCurveData {
            values,
            min_x,
            max_x,
        };
        self.sampled_wheel_curves
            .write()
            .unwrap()
            .entry(curve_id.to_string())
            .or_insert_with(|| sampled.clone());
        Ok(Some(sampled))
    }

    /// The JSON file of a car in the selected data view (`car_fallback`).
    fn car_file(&self, crdb: &str) -> Result<PathBuf, String> {
        crate::car_fallback::car_path(
            &self.out_dir,
            crate::metadata::data_mode(&self.meta_dir),
            crdb,
        )
        .ok_or_else(|| {
            format!(
                "{crdb} is not in the selected game data ({})",
                crate::metadata::data_mode(&self.meta_dir).name()
            )
        })
    }

    pub fn load_car(&self, crdb: &str) -> Result<Arc<LoadedCarData>, String> {
        if let Some(hit) = self.cars.read().unwrap().get(crdb).cloned() {
            return Ok(hit);
        }

        let path = self.car_file(crdb)?;
        let car = read_json(&path)?;
        let tier1 = as_i32(field(&car, "BaseCarTier")?, "BaseCarTier")? + 1;
        let is_ev = optional_boolish(car.get("IsEVCar"), false, "IsEVCar")?;
        let ch = field(&car, "BaseChassisData")?;
        let gb = field(&car, "BaseGearBoxData")?;
        let ty = field(&car, "BaseTyreData")?;
        let ni = field(&car, "BaseNitrousData")?;
        let en = field(&car, "BaseEngineData")?;

        let gear_ratios = parse_f64_array(field(gb, "GearRatios")?, "GearRatios")?;
        let nitrous_continuous = optional_boolish(ni.get("IsContinuous"), false, "IsContinuous")?;
        let base_curve_id = optional_string(en.get("_BaseTorqueCurve_id"), "_BaseTorqueCurve_id")?;
        let base_curve_ev_id =
            optional_string(en.get("_BaseTorqueCurveEV_id"), "_BaseTorqueCurveEV_id")?;
        let grip_curve_id =
            optional_string(ty.get("_WheelSpinGripCurve_id"), "_WheelSpinGripCurve_id")?;
        let spin_curve_id = optional_string(
            ty.get("_RPMVsExtraWheelSpinCurve_id"),
            "_RPMVsExtraWheelSpinCurve_id",
        )?;
        let grip_curve = match grip_curve_id.as_deref() {
            Some(id) => self
                .sampled_wheel_curve(id)?
                .ok_or_else(|| format!("{crdb}: unresolved _WheelSpinGripCurve_id {id}"))?,
            None => default_grip_curve()?,
        };
        let spin_curve = match spin_curve_id.as_deref() {
            Some(id) => self
                .sampled_wheel_curve(id)?
                .ok_or_else(|| format!("{crdb}: unresolved _RPMVsExtraWheelSpinCurve_id {id}"))?,
            None => default_spin_curve()?,
        };

        let base = CarBaseSpec {
            mass: as_f64(field(ch, "Mass")?, "Mass")?,
            cd: as_f64(field(ch, "DragCoefficient")?, "DragCoefficient")?,
            grip: as_f64(field(ty, "TireGripMax")?, "TireGripMax")?,
            gear_ratios: gear_ratios.clone(),
            final_drive: as_f64(field(gb, "FinalGearRatio")?, "FinalGearRatio")?,
            clutch_delay: as_f64(field(gb, "ClutchDelay")?, "ClutchDelay")?,
            clutch_delay_first: as_f64(field(gb, "ClutchDelayFirstGear")?, "ClutchDelayFirstGear")?,
            engine_rev_rate: as_f64(field(en, "EngineRevRate")?, "EngineRevRate")?,
            nitrous_time: as_f64(field(ni, "Duration")?, "Duration")?,
            nitrous_hp: as_f64(field(ni, "HorsePowerIncrease")?, "HorsePowerIncrease")?,
            nitrous_continuous,
            transmission_loss: as_f64(field(&car, "TransmissionLoss")?, "TransmissionLoss")?,
            base_redline_rpm: as_f64(field(&car, "BaseRedlineRPM")?, "BaseRedlineRPM")?,
            optimal_launch_rpm: as_f64(field(&car, "OptimalLaunchRPM")?, "OptimalLaunchRPM")?,
            base_curve_id: base_curve_id.clone(),
            base_curve_ev_id: base_curve_ev_id.clone(),
        };

        let transmission_loss = as_f64(field(&car, "TransmissionLoss")?, "TransmissionLoss")?;
        let tplm = ((100.0f32 - transmission_loss as f32) / 100.0f32) as f64;
        let base_redline = as_f64(field(&car, "BaseRedlineRPM")?, "BaseRedlineRPM")?;
        let launch_rpm = as_f64(field(&car, "OptimalLaunchRPM")?, "OptimalLaunchRPM")?;
        let template = CarTemplateSpec {
            crdb: crdb.to_string(),
            tier1,
            is_ev,
            mass: as_f64(field(ch, "Mass")?, "Mass")?,
            cd: as_f64(field(ch, "DragCoefficient")?, "DragCoefficient")?,
            width: as_f64(field(ch, "Width")?, "Width")?,
            height: as_f64(field(ch, "Height")?, "Height")?,
            wheel_radius: as_f64(field(ty, "WheelRadius")?, "WheelRadius")?,
            rolling_friction_coefficient: as_f64(
                field(ty, "RollingFrictionCoefficient")?,
                "RollingFrictionCoefficient",
            )?,
            road_friction_coefficient: as_f64(
                field(ty, "RoadFrictionCoefficient")?,
                "RoadFrictionCoefficient",
            )?,
            grip: as_f64(field(ty, "TireGripMax")?, "TireGripMax")?,
            tire_width: as_f64(field(ty, "TireWidth")?, "TireWidth")?,
            front_driven: as_i64(field(ty, "FrontAxleDriven")?, "FrontAxleDriven")?,
            rear_driven: as_i64(field(ty, "RearAxleDriven")?, "RearAxleDriven")?,
            gear_ratios: gear_ratios.clone(),
            final_drive: as_f64(field(gb, "FinalGearRatio")?, "FinalGearRatio")?,
            clutch_delay: as_f64(field(gb, "ClutchDelay")?, "ClutchDelay")?,
            clutch_delay_first: as_f64(field(gb, "ClutchDelayFirstGear")?, "ClutchDelayFirstGear")?,
            effective_clutch_delay: as_f64(field(gb, "ClutchDelay")?, "ClutchDelay")?,
            gear_shift_time: 0.0,
            // Python explicitly widens these source integers to float before storing the template.
            redline: base_redline,
            physics_redline_rpm: base_redline,
            extra_rpm: 0.0,
            optimal_launch_rpm: launch_rpm,
            engine_rev_rate: as_f64(field(en, "EngineRevRate")?, "EngineRevRate")?,
            rev_limiter_time: as_f64(field(en, "RevLimiterTime")?, "RevLimiterTime")?,
            tplm,
            nitrous_time: as_f64(field(ni, "Duration")?, "Duration")?,
            nitrous_hp: as_f64(field(ni, "HorsePowerIncrease")?, "HorsePowerIncrease")?,
            nitrous_continuous,
            super_nitrous_time: as_f64(field(ni, "SuperNitrousDuration")?, "SuperNitrousDuration")?,
            super_nitrous_hp: as_f64(
                field(ni, "SuperNitrousHorsePowerIncrease")?,
                "SuperNitrousHorsePowerIncrease",
            )?,
            super_nitrous_grip: as_f64(
                field(ni, "SuperNitrousExtraTyreGrip")?,
                "SuperNitrousExtraTyreGrip",
            )?,
            base_pp: as_i64(field(&car, "BasePerformanceIndex")?, "BasePerformanceIndex")?,
        };

        let mut upgrades = Vec::new();
        let mut curve_ids: Vec<String> = Vec::new();
        if let Some(id) = &base_curve_id {
            curve_ids.push(id.clone());
        }
        if let Some(id) = &base_curve_ev_id {
            curve_ids.push(id.clone());
        }
        for row in array_field(&car, "AvailableUpgradeData")? {
            let upgrade_type = as_i32(field(row, "UpgradeType")?, "UpgradeType")?;
            if !(0..7).contains(&upgrade_type) {
                return Err(format!("invalid UpgradeType {upgrade_type} for {crdb}"));
            }
            let curve_id = optional_string(
                row.get("AssignedFromDataTorqueCurve_id"),
                "AssignedFromDataTorqueCurve_id",
            )?;
            if let Some(id) = &curve_id {
                curve_ids.push(id.clone());
            }
            let gear_ratios_ev = match row.get("GearRatiosEV") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => parse_f64_array(v, "GearRatiosEV")?,
            };
            upgrades.push(CarUpgradeSpec {
                category: upgrade_type as u8,
                level: as_i32(field(row, "UpgradeLevel")?, "UpgradeLevel")?,
                stage: UpgradeStageInput {
                    nitrous_time: optional_f64(row.get("NitrousTime"), 0.0, "NitrousTime")? as f32,
                    nitrous_hp: optional_f64(row.get("NitrousHPBoost"), 0.0, "NitrousHPBoost")?
                        as f32,
                    torque_curve_multiplier: optional_f64(
                        row.get("AssignedFromDataTorqueCurveMultiplier"),
                        0.0,
                        "AssignedFromDataTorqueCurveMultiplier",
                    )? as f32,
                    drag: optional_f64(row.get("DragCoeffDifference"), 0.0, "DragCoeffDifference")?
                        as f32,
                    weight: optional_f64(row.get("WeightDifference"), 0.0, "WeightDifference")?
                        as f32,
                    grip: optional_f64(row.get("GripDifference"), 0.0, "GripDifference")? as f32,
                    gear_shift_time: optional_f64(
                        row.get("GearShiftTimeDifference"),
                        0.0,
                        "GearShiftTimeDifference",
                    )? as f32,
                    transmission_loss_percentage: optional_f64(
                        row.get("TransmissionLossPercentage"),
                        0.0,
                        "TransmissionLossPercentage",
                    )? as f32,
                    engine_rev_rate: optional_f64(
                        row.get("EngineRevRateDifference"),
                        0.0,
                        "EngineRevRateDifference",
                    )? as f32,
                    extra_rpm: optional_i32(row.get("ExtraRPMAvailable"), 0, "ExtraRPMAvailable")?,
                    nitrous_continuous: optional_boolish(
                        row.get("IsNitrousContinuous"),
                        false,
                        "IsNitrousContinuous",
                    )?,
                    torque_curve_id: curve_id,
                    fusion_effects: Vec::new(),
                },
                show_ev_upgrade: optional_boolish(
                    row.get("ShowEVUpgrade"),
                    false,
                    "ShowEVUpgrade",
                )?,
                gear_ratios_ev,
                final_drive_ev: optional_f64(row.get("FinalGearRatioEV"), 0.0, "FinalGearRatioEV")?,
                clutch_delay_ev: optional_f64(row.get("ClutchDelayEV"), 0.0, "ClutchDelayEV")?,
                clutch_delay_first_ev: optional_f64(
                    row.get("ClutchDelayFirstGearEV"),
                    0.0,
                    "ClutchDelayFirstGearEV",
                )?,
                optimal_launch_rpm_diff_ev: optional_f64(
                    row.get("OptimalLaunchRPMDiffEV"),
                    0.0,
                    "OptimalLaunchRPMDiffEV",
                )? as f32,
            });
        }

        curve_ids.sort();
        curve_ids.dedup();
        let mut curves = HashMap::with_capacity(curve_ids.len());
        for curve_id in curve_ids {
            if let Some(sampled) = self.sampled_curve(&curve_id)? {
                curves.insert(curve_id, sampled);
            }
        }

        let default_profile = self.default_profiles.get(crdb).copied().unwrap_or(0);
        let builder = PersistentCarBuilder::new(
            crdb.to_string(),
            tier1,
            is_ev,
            default_profile,
            base,
            upgrades,
            curves,
            self.fusion.clone(),
        )?;
        let loaded = Arc::new(LoadedCarData {
            builder: Arc::new(builder),
            template,
            spin_curve,
            grip_curve,
        });

        let mut cars = self.cars.write().unwrap();
        Ok(cars
            .entry(crdb.to_string())
            .or_insert_with(|| loaded.clone())
            .clone())
    }
}

#[cfg(test)]
mod native_build_tests {
    use super::*;

    /// The fields the performance fingerprint leaves out are read by no engine code (test modules
    /// excluded).  `game_assets` may copy the car-list display fields into `index.json`; the
    /// engine reads none of them from there either (`webinfo` shows them in the car list).
    #[test]
    fn ignored_fields_are_never_read() {
        let index_writer = [
            "_pathId",
            "DriveType",
            "FlyWheelPower",
            "IsTunerStarsCar",
            "ManufacturerName",
        ];
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![];
        let mut dirs = vec![src];
        while let Some(d) = dirs.pop() {
            for e in fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    files.push(p);
                }
            }
        }
        assert!(files.len() > 20);
        for path in files {
            let text = fs::read_to_string(&path).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap();
            let name = path.file_name().unwrap().to_str().unwrap();
            for f in PERFORMANCE_IGNORED_FIELDS {
                let quoted = format!("\"{f}\"");
                let allowed = match name {
                    // the list itself
                    "car_repository.rs" => 1,
                    "game_assets.rs" if index_writer.contains(&f) => usize::MAX,
                    _ => 0,
                };
                let n = code.matches(&quoted).count();
                assert!(
                    n <= allowed,
                    "{name} reads the ignored car field {f} ({n}x)"
                );
            }
        }
    }

    /// Cars with identical performance (2026-11-13, checkout data): the three Revuelto variants
    /// differ only in their names, the IDs of their upgrade rows and the names of their (identical)
    /// curves; they share a fingerprint and race bit-identically.  The Elantra N Reward and its
    /// Recycled copy have the same car file but other fusion parts: not twins.
    #[test]
    fn performance_twins_share_a_fingerprint() {
        let root = crate::project_paths::discover().expect("checkout data");
        let repo =
            CarDataRepository::new(root.join("data/out"), root.join("data/metadata")).unwrap();
        let fp = |c: &str| repo.performance_fingerprint(c).unwrap();
        let ss1 = fp("Lamborghini_RevueltoSS1_2024");
        assert_eq!(ss1, fp("Lamborghini_RevueltoSS2_2024"));
        assert_eq!(ss1, fp("Lamborghini_RevueltoReward_2024"));
        assert_ne!(ss1, fp("Lamborghini_RevueltoSV_2027"));
        assert_ne!(
            fp("Hyundai_ElantraNReward_2022"),
            fp("Hyundai_ElantraNRewardRecycled_2022")
        );
        let sim = |car: &str| {
            let mut r = crate::optimizer_request::simulate(
                &repo,
                &serde_json::json!({"car": car, "goal": "half_mile",
                    "stages": {"ENGINE": 5, "TURBO": 5, "INTAKE": 5, "NITROUS": 5,
                               "BODY": 5, "TYRES": 5, "TRANSMISSION": 5},
                    "tune": [2.0, 1.0, 0.0]}),
            )
            .unwrap();
            // the whole answer, trace included, apart from the name in the replayable setup
            r["setup"].as_object_mut().unwrap().remove("car");
            r
        };
        assert_eq!(
            sim("Lamborghini_RevueltoSS1_2024"),
            sim("Lamborghini_RevueltoSS2_2024")
        );
        let groups = repo.performance_twins().unwrap();
        assert!(
            groups
                .iter()
                .any(|g| g.len() == 3 && g[0] == "Lamborghini_RevueltoReward_2024")
        );
    }

    /// Car-scoped data fingerprint (2026-10-15): formatting is irrelevant, a change to one car's
    /// metadata leaves other cars alone, a shared table changes every car.
    #[test]
    fn data_fingerprint_is_car_scoped() {
        let root = crate::project_paths::discover().expect("checkout data");
        let tmp = std::env::temp_dir().join(format!(
            "motioncsr-datafp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let (out, meta) = (tmp.join("out"), tmp.join("metadata"));
        let cars = ["Mini_CooperS_2014", "Abarth_500_2014"];
        fs::create_dir_all(out.join("cars")).unwrap();
        let src_out = root.join("data/out");
        let index = read_json(&src_out.join("index.json")).unwrap();
        let mut small = serde_json::Map::new();
        for car in cars {
            small.insert(car.to_string(), index[car].clone());
            fs::copy(
                src_out.join(format!("cars/{car}.json")),
                out.join(format!("cars/{car}.json")),
            )
            .unwrap();
        }
        fs::write(out.join("index.json"), Value::Object(small).to_string()).unwrap();
        for f in ["curves.json", "car_fusion_capability.json"] {
            fs::copy(src_out.join(f), out.join(f)).unwrap();
        }
        let stage = meta.join("current");
        fs::create_dir_all(&stage).unwrap();
        for e in fs::read_dir(root.join("data/metadata/current")).unwrap() {
            let e = e.unwrap();
            fs::copy(e.path(), stage.join(e.file_name())).unwrap();
        }
        fs::write(
            meta.join("versions.json"),
            r#"{"current":"t","data_mode":"current"}"#,
        )
        .unwrap();
        let fps = || {
            let repo = CarDataRepository::new(&out, &meta).unwrap();
            cars.map(|c| repo.data_fingerprint(c).unwrap())
        };
        let edit = |name: &str, f: &dyn Fn(&mut Value)| {
            let path = stage.join(format!("{name}.meta"));
            let mut v = read_json(&path).unwrap();
            f(&mut v);
            fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
        };
        let base = fps();
        assert_ne!(base[0], base[1]);
        // reformatting every file changes nothing
        for name in [
            "CarFusionProfileData",
            "CarFusionData",
            "CarTuningData",
            "PhysicsMetadata",
            "CarMilestoneData",
            "CarPricing",
            "AftermarketConfig",
        ] {
            edit(name, &|_| {});
        }
        assert_eq!(fps(), base);
        let fusion_row = |key: &str| {
            let key = key.to_string();
            move |v: &mut Value| {
                let rows = v["CarFusionData"]["CarFusionParts"].as_array_mut().unwrap();
                let mut row = rows[0].clone();
                row["CarDBKey"] = Value::String(key.clone());
                rows.push(row);
            }
        };
        // fusion rows of an unrelated car: no car changes
        edit("CarFusionData", &fusion_row("Zzz_Unrelated"));
        assert_eq!(fps(), base);
        // fusion rows matching only the Mini
        edit("CarFusionData", &fusion_row("Mini_Cooper"));
        let after = fps();
        assert_ne!(after[0], base[0]);
        assert_eq!(after[1], base[1]);
        // the Abarth's pricing row
        edit("CarPricing", &|v| {
            for r in v["CarPricing"]["pricingList"].as_array_mut().unwrap() {
                if r["id"] == "Abarth_500_2014" {
                    r["specialFusingSlotProfileIndex"] = serde_json::json!(2);
                }
            }
        });
        let after2 = fps();
        assert_eq!(after2[0], after[0]);
        assert_ne!(after2[1], after[1]);
        // a shared PP table: every car
        edit("PhysicsMetadata", &|v| {
            let t = &mut v["PhysicsMetadata"]["CarPPData"]["QuarterMileTimes"]["PP100Time"];
            *t = serde_json::json!(t.as_f64().unwrap() + 0.5);
        });
        let after3 = fps();
        assert_ne!(after3[0], after2[0]);
        assert_ne!(after3[1], after2[1]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tuning_uses_current_then_old_car_then_existing_defaults() {
        let root = std::env::temp_dir().join(format!(
            "motioncsr-tuning-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for stage in ["current", "fallback"] {
            fs::create_dir_all(root.join(stage)).unwrap();
        }
        let current = serde_json::json!({"CarTuningData":{"CarTuningEntries":[
            {"CarDBKey":null,"CarTier":1,"TuningSubType":1,"WeightPercentage":10},
            {"CarDBKey":"current","CarTier":1,"TuningSubType":1,"WeightPercentage":20}
        ]}});
        let fallback = serde_json::json!({"CarTuningData":{"CarTuningEntries":[
            {"CarDBKey":null,"CarTier":1,"TuningSubType":1,"WeightPercentage":99},
            {"CarDBKey":"current","CarTier":1,"TuningSubType":1,"WeightPercentage":99},
            {"CarDBKey":"ota","CarTier":1,"TuningSubType":1,"WeightPercentage":30}
        ]}});
        fs::write(root.join("current/CarTuningData.meta"), current.to_string()).unwrap();
        fs::write(
            root.join("fallback/CarTuningData.meta"),
            fallback.to_string(),
        )
        .unwrap();
        let weights = parse_tuning_weights(&root).unwrap();
        assert_eq!(
            weights.weights_for("current", 1)[0],
            (20.0f32 / 100.0) as f64
        );
        assert_eq!(weights.weights_for("ota", 1)[0], (30.0f32 / 100.0) as f64);
        assert_eq!(
            weights.weights_for("missing", 1)[0],
            (10.0f32 / 100.0) as f64
        );
        assert_eq!(
            weights.weights_for("missing", 2),
            vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn peak_hp_scan_matches_python_reference_vector() {
        let curve = Curve::new(vec![100.0f32, 200.0, 150.0, 300.0]).unwrap();
        let got = peak_hp_exact(&curve, 1000.0f32, 8000.0f32, 7600.0f32);
        assert_eq!(got.to_bits(), 394.0f32.to_bits());
    }
}
