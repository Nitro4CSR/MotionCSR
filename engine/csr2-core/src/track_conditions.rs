//! Track conditions ("weather") and hypermods of CSR2 6.8.0 (2026-10-14); the tables and the
//! condition physics are unchanged in 6.9.0 and 6.9.1 (2026-11-28, research/6.9.0).
//!
//! The game resolves a race's condition in `RaceStateSetupHelper::SetupTrackDebuffData` /
//! `ResolveTrackDebuff` into a `TrackDebuffData` on the car's `CarPhysics`; the physics read it
//! in `CarPhysics::CalculateTrackDebuffForceModifier` (called by `IntegrateEuler` every frame),
//! `Engine::CalculateAcceleration` (end debuff), `Wheels::UpdateWheelSpin` (launch rpm of the
//! fake wheelspin graph) and `GearChangeLogic` (shift zones, durability penalties).  This module
//! is the same resolution, step for step and in the same binary32 operations, followed by the
//! reduction to the kernel's `Weather` (two force modifiers and a launch-rpm divisor).  The
//! derivation and the disassembly it follows are in `TRACK_CONDITIONS.md`.
//!
//! Tables: `TrackConditions`, `TrackConditionDebuffStatsConfig` and `HypermodConfig` from the
//! metadata directory (`<name>.meta`, the updater's format) when present there, else the copies
//! decoded from the 6.8.0 APK that are built into the binary.

use serde_json::{Value, json};
use std::path::Path;

use crate::kernel::Weather;

const BUILTIN: [(&str, &str); 3] = [
    (
        "TrackConditions",
        include_str!("../data/track_conditions/6.8.0/TrackConditions.json"),
    ),
    (
        "TrackConditionDebuffStatsConfig",
        include_str!("../data/track_conditions/6.8.0/TrackConditionDebuffStatsConfig.json"),
    ),
    (
        "HypermodConfig",
        include_str!("../data/track_conditions/6.8.0/HypermodConfig.json"),
    ),
];

/// The three tables a condition is resolved from.
#[derive(Clone, Debug)]
pub struct Tables {
    pub conditions: Value,
    pub debuff_stats: Value,
    pub hypermods: Value,
    /// where each table came from ("metadata" or "built-in 6.8.0")
    pub source: Vec<(String, String)>,
}

impl Tables {
    /// Metadata-directory copies first (`<meta>/current/<name>.meta` or `<meta>/<name>.meta`),
    /// else the built-in 6.8.0 tables.
    pub fn load(meta_dir: Option<&Path>) -> Result<Tables, String> {
        let mut got: Vec<Value> = Vec::new();
        let mut source = Vec::new();
        for (name, text) in BUILTIN {
            let mut found = None;
            if let Some(dir) = meta_dir {
                for d in [dir.join("current"), dir.to_path_buf()] {
                    let p = d.join(format!("{name}.meta"));
                    if p.is_file() {
                        found = Some((crate::metadata::read(&p)?, "metadata download".to_string()));
                        break;
                    }
                }
            }
            let (v, from) = match found {
                Some(x) => x,
                None => (
                    serde_json::from_str::<Value>(text)
                        .map_err(|e| format!("built-in {name}: {e}"))?,
                    "built-in 6.8.0".to_string(),
                ),
            };
            let v = v.get(name).cloned().unwrap_or(v);
            if !v.is_object() {
                return Err(format!("{name}: expected an object"));
            }
            got.push(v);
            source.push((name.to_string(), from));
        }
        let hypermods = got.pop().unwrap();
        let debuff_stats = got.pop().unwrap();
        let conditions = got.pop().unwrap();
        Ok(Tables {
            conditions,
            debuff_stats,
            hypermods,
            source,
        })
    }
}

/// `TrackDebuffData` as `ResolveTrackDebuff` fills it (field for field, same types).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackDebuff {
    pub initial_debuff_force: f32,
    pub initial_debuff_duration: f32,
    pub initial_force_variance_percent: f32,
    pub persistent_debuff_force: f32,
    pub end_debuff_force: f32,
    pub partial_end_debuff_force: f32,
    pub durability_threshold_for_partial_debuff_trigger: f32,
    pub durability_depression_rate: i32,
    pub durability_threshold_for_debuff_trigger: f32,
    pub durability_penalty_for_late_shift: i32,
    pub durability_penalty_for_red_line_rpm: i32,
    pub durability_meter_hit_points: i32,
    pub durability_meter_hit_points_benefit: i32,
    pub durability_meter_hit_points_benefit_possible: i32,
    pub initial_force_benefit: f32,
    pub initial_force_benefit_for_perfect_launch: f32,
    pub persistent_force_benefit: f32,
    pub end_force_benefit: f32,
    pub partial_end_force_benefit: f32,
    pub white_zone_width_multiplier: f32,
    pub zone_start_offset_in_white_zone: f32,
    pub perfect_shift_rpm_multiplier: f32,
    pub optimal_launch_rpm_multiplier: f32,
    pub rpm_multiplier_gear_count: i32,
    pub condition_intensity_index: i32,
}

/// The initial-phase variance roll (`Random.Range(-1, 2)` every 0.25 s of the initial phase,
/// `mInitialVarianceOffset = initialForceVariancePercent * roll`).  The game's generator state
/// cannot be known, so a race is optimised for one fixed roll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variance {
    /// roll -1 every time: the lowest penalty the game can deal (the best achievable race)
    Best,
    /// roll 0 every time (the middle)
    Zero,
    /// roll +1 every time (the highest penalty)
    Worst,
}

impl Variance {
    pub fn parse(v: Option<&Value>) -> Result<Variance, String> {
        match v.and_then(Value::as_str).unwrap_or("best") {
            "best" => Ok(Variance::Best),
            "zero" => Ok(Variance::Zero),
            "worst" => Ok(Variance::Worst),
            o => Err(format!(
                "track_variance must be \"best\", \"zero\" or \"worst\" (got {o:?})"
            )),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Variance::Best => "best",
            Variance::Zero => "zero",
            Variance::Worst => "worst",
        }
    }
    fn roll(self) -> i32 {
        match self {
            Variance::Best => -1,
            Variance::Zero => 0,
            Variance::Worst => 1,
        }
    }
}

/// A fitted hypermod (`FittedHypermod`: `HypermodId`, `Level`), in slot order.
#[derive(Clone, Debug, PartialEq)]
pub struct Fitted {
    pub id: String,
    pub level: i32,
}

/// JSON number as the game's `float` (the project's convention for metadata floats).
fn f32_of(v: &Value) -> Option<f32> {
    v.as_f64().map(|x| x as f32)
}
fn i32_of(v: &Value) -> Option<i32> {
    v.as_i64()
        .map(|x| x as i32)
        .or_else(|| v.as_f64().map(|x| x as i32))
}

/// `Mathf.Min(1, x)` / `Mathf.Max(0, x)` as compiled (operand order kept for NaN).
fn min1(x: f32) -> f32 {
    if 1.0f32 < x { 1.0 } else { x }
}
fn max0(x: f32) -> f32 {
    if 0.0f32 > x { 0.0 } else { x }
}

/// C# `Math.Round(double)` (to even), then `(int)` - the track power and max debuff numbers.
fn round_even(x: f64) -> i32 {
    let r = x.round();
    let r = if (x - x.trunc()).abs() == 0.5 && (r as i64) % 2 != 0 {
        r - x.signum()
    } else {
        r
    };
    r as i32
}

/// A resolved condition: the `TrackDebuffData` plus what the UI shows about it.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub id: String,
    pub condition: String,
    pub intensity: String,
    pub debuff: TrackDebuff,
    /// the hypermods that entered the sums (eligible, known, with a level row)
    pub applied: Vec<Fitted>,
    /// fitted entries the game skips, with the reason
    pub skipped: Vec<(Fitted, String)>,
    /// `HypermodTrackPowerCalculator::CalculateTotalTrackPower`
    pub track_power: i32,
    /// `HypermodTrackPowerCalculator::GetTrackConditionMaxDebuff`
    pub max_debuff: i32,
    pub meter: String,
    /// where each table came from (metadata download or built-in 6.8.0)
    pub tables: Vec<(String, String)>,
}

fn obj<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k).filter(|x| x.is_object())
}

/// The track conditions a race can have, for pickers (2026-11-05): `[{"id", "name",
/// "intensities"}]`, the intensity ids in the order of their `index` (6.8.0: `rain` with
/// `rain_1` … `rain_5`).  A race without a condition is dry; dry is not listed.  Conditions
/// without an intensity are left out (the game ignores an id without one).
pub fn catalog(t: &Tables) -> Value {
    let mut out = Vec::new();
    for (id, c) in t.conditions.as_object().into_iter().flatten() {
        let mut ints: Vec<(i64, &String)> = c
            .get("trackIntensities")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                (
                    v.get("index").and_then(Value::as_i64).unwrap_or(i64::MAX),
                    k,
                )
            })
            .collect();
        ints.sort();
        if ints.is_empty() {
            continue;
        }
        let mut name: Vec<char> = id.chars().collect();
        if let Some(f) = name.first_mut() {
            *f = f.to_ascii_uppercase();
        }
        out.push(json!({
            "id": id,
            "name": name.into_iter().collect::<String>(),
            "intensities": ints.into_iter().map(|(_, k)| k).collect::<Vec<_>>(),
        }));
    }
    Value::Array(out)
}

/// `TrackConditionsDatabase::GetConditionIdAndIntensity` + `ResolveTrackDebuff`.
/// `id` is a race's `TrackConditionId`: "<condition>:<intensity>", e.g. "rain:rain_3".
/// The car-specific track-condition input as deterministic text (performance fingerprint,
/// 2026-11-13): per condition, the hypermods the car is eligible for (`resolve`).  Everything else
/// in the tables is the same for every car.
pub fn car_inputs(t: &Tables, car_id: &str) -> String {
    let mut out = String::new();
    if let Some(conds) = t.conditions.as_object() {
        let mut ids: Vec<&String> = conds.keys().collect();
        ids.sort();
        for id in ids {
            let cond = &conds[id];
            let eligible = cond
                .get("eligibleHypermodIdsByCarIds")
                .and_then(|m| m.get(car_id))
                .or_else(|| cond.get("eligibleHypermodIds"));
            out.push_str(&format!(
                "{id:?} {}\n",
                eligible.map_or("-".into(), Value::to_string)
            ));
        }
    }
    out
}

pub fn resolve(t: &Tables, id: &str, car_id: &str, fitted: &[Fitted]) -> Result<Resolved, String> {
    let (cond_id, intensity) = id.split_once(':').ok_or_else(|| {
        format!("track_condition {id:?}: expected \"<condition>:<intensity>\" (e.g. \"rain:rain_3\"); the game ignores an id without an intensity")
    })?;
    let cond = obj(&t.conditions, cond_id).ok_or_else(|| {
        let known: Vec<&String> = t.conditions.as_object().unwrap().keys().collect();
        format!("unknown track condition {cond_id:?} (known: {known:?})")
    })?;
    let int = cond
        .get("trackIntensities")
        .and_then(|m| obj(m, intensity))
        .ok_or_else(|| format!("track condition {cond_id:?} has no intensity {intensity:?}"))?;
    let stats_id = int["trackConditionDebuffStatsId"].as_str().unwrap_or("");
    let stats = obj(&t.debuff_stats, stats_id);

    let mut d = TrackDebuff::default();
    // nullable reads: missing -> GetValueOrDefault (0), except where the game supplies a default
    let fo = |o: Option<&Value>, k: &str| o.and_then(|o| o.get(k)).and_then(f32_of);
    let io = |o: Option<&Value>, k: &str| o.and_then(|o| o.get(k)).and_then(i32_of);
    let st = |k: &str| stats.and_then(|s| obj(s, k));
    let ini = st("initialDebuffStats");
    let per = st("persistentDebuffStats");
    let end = st("endDebuffStats");
    let sd = st("shiftAndDialStats");
    d.initial_debuff_force = fo(ini, "forcePenalty").unwrap_or(0.0);
    d.initial_debuff_duration = fo(ini, "duration").unwrap_or(0.0);
    d.initial_force_variance_percent = fo(ini, "variancePercent").unwrap_or(0.0);
    d.persistent_debuff_force = fo(per, "forcePenalty").unwrap_or(0.0);
    d.end_debuff_force = fo(end, "forcePenalty").unwrap_or(0.0);
    d.partial_end_debuff_force = fo(end, "partialForcePenalty").unwrap_or(0.0);
    d.durability_depression_rate = io(end, "durabilityDepressionRate").unwrap_or(0);
    d.durability_threshold_for_debuff_trigger =
        fo(end, "durabilityThresholdForDebuffTrigger").unwrap_or(0.0);
    d.durability_threshold_for_partial_debuff_trigger =
        fo(end, "durabilityThresholdForPartialDebuffTrigger").unwrap_or(0.0);
    d.durability_penalty_for_late_shift = io(end, "durabilityPenaltyForLateShift").unwrap_or(0);
    d.durability_penalty_for_red_line_rpm = io(end, "durabilityPenaltyForRedLineRPM").unwrap_or(0);
    d.durability_meter_hit_points = io(end, "durabilityMeterHitPoints").unwrap_or(300);
    if stats.is_some() {
        d.white_zone_width_multiplier = fo(sd, "whiteZoneWidthMultiplier").unwrap_or(1.0);
        d.zone_start_offset_in_white_zone = fo(sd, "zoneStartOffsetInWhiteZone").unwrap_or(0.0);
        d.perfect_shift_rpm_multiplier = fo(sd, "perfectShiftRPMMultiplier").unwrap_or(1.0);
        d.optimal_launch_rpm_multiplier = fo(sd, "optimalLaunchRPMMultiplier").unwrap_or(1.0);
        d.rpm_multiplier_gear_count = io(sd, "rpmMultiplierGearCount").unwrap_or(0);
    } else {
        d.white_zone_width_multiplier = 1.0;
        d.perfect_shift_rpm_multiplier = 1.0;
        d.optimal_launch_rpm_multiplier = 1.0;
    }
    d.condition_intensity_index = int.get("index").and_then(i32_of).unwrap_or(0);

    // hypermods: GetEligibleHypermodIds(car) = eligibleHypermodIdsByCarIds[car] ?? eligible
    let eligible: Vec<String> = cond
        .get("eligibleHypermodIdsByCarIds")
        .and_then(|m| m.get(car_id))
        .or_else(|| cond.get("eligibleHypermodIds"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let hm_all = t.hypermods.get("hypermods").filter(|x| x.is_object());
    let level_row = |h: &Value, level: i32| -> Option<Value> {
        h.get("mitigationLevels")?
            .as_array()?
            .iter()
            .find(|r| r.get("level").and_then(i32_of) == Some(level))
            .cloned()
    };
    let tp_mult = t
        .hypermods
        .get("tpMultiplier")
        .and_then(f32_of)
        .unwrap_or(0.0);
    let mut applied = Vec::new();
    let mut skipped = Vec::new();
    let mut track_power = 0i32;
    for f in fitted {
        if f.id.is_empty() || !eligible.contains(&f.id) {
            skipped.push((f.clone(), "not eligible for this condition / car".into()));
            continue;
        }
        let Some(h) = hm_all.and_then(|m| obj(m, &f.id)) else {
            skipped.push((f.clone(), "unknown hypermod".into()));
            continue;
        };
        // the possible hit points come from the hypermod's maximum level
        if let Some(maxl) = h.get("maxLevel").and_then(i32_of)
            && let Some(r) = level_row(h, maxl)
        {
            let e = &r["mitigation"]["endBuffStats"];
            if e.is_object() {
                d.durability_meter_hit_points_benefit_possible += e
                    .get("durabilityMeterHitPointsBenefit")
                    .and_then(i32_of)
                    .unwrap_or(0);
            }
        }
        let Some(r) = level_row(h, f.level) else {
            skipped.push((f.clone(), format!("no level {} row", f.level)));
            continue;
        };
        let m = &r["mitigation"];
        if !m.is_object() {
            skipped.push((f.clone(), "no mitigation".into()));
            continue;
        }
        let g = |o: &Value, k: &str| o.get(k).and_then(f32_of).unwrap_or(0.0);
        let i = &m["initialBuffStats"];
        if i.is_object() {
            d.initial_force_benefit += g(i, "forceBenefit");
            d.initial_force_benefit_for_perfect_launch += g(i, "forceBenefitForPerfectLaunch");
        } else {
            d.initial_force_benefit += 0.0f32;
            d.initial_force_benefit_for_perfect_launch += 0.0f32;
        }
        let p = &m["persistedBuffStats"];
        d.persistent_force_benefit += if p.is_object() {
            g(p, "forceBenefit")
        } else {
            0.0
        };
        let e = &m["endBuffStats"];
        if e.is_object() {
            d.end_force_benefit += g(e, "forceBenefit");
            d.partial_end_force_benefit += g(e, "partialForceBenefit");
            d.durability_meter_hit_points_benefit += e
                .get("durabilityMeterHitPointsBenefit")
                .and_then(i32_of)
                .unwrap_or(0);
        } else {
            d.end_force_benefit += 0.0f32;
            d.partial_end_force_benefit += 0.0f32;
        }
        // HypermodConfigDatabase::GetHypermodTrackPower: round(tpReferencePercent * tpMultiplier)
        let tp = r.get("tpReferencePercent").and_then(f32_of).unwrap_or(0.0) * tp_mult;
        track_power += round_even(tp as f64);
        applied.push(f.clone());
    }
    let max_debuff = round_even(
        stats
            .and_then(|s| s.get("MaximumTotalForcePenalty"))
            .and_then(f32_of)
            .unwrap_or(0.0) as f64,
    );
    Ok(Resolved {
        id: id.to_string(),
        condition: cond_id.to_string(),
        intensity: intensity.to_string(),
        debuff: d,
        applied,
        skipped,
        track_power,
        max_debuff,
        meter: cond
            .get("meterType")
            .and_then(Value::as_str)
            .unwrap_or("None")
            .to_string(),
        tables: t.source.clone(),
    })
}

impl TrackDebuff {
    /// `CarPhysics::SetDurability`
    pub fn start_durability(&self) -> i32 {
        self.durability_meter_hit_points
            .wrapping_add(self.durability_meter_hit_points_benefit)
    }

    /// `(int)(threshold * hitPoints)` as `CalculateTrackDebuffForceModifier` /
    /// `IsEndDebuffActive` compute it.
    fn threshold(&self, frac: f32) -> i32 {
        let x = frac * (self.durability_meter_hit_points as f32);
        if x == f32::INFINITY {
            i32::MIN
        } else {
            x as i32
        }
    }

    /// The kernel's form of this debuff: valid when the modifier is the same on every frame of
    /// each phase.  That holds unless durability can change during the race or the perfect-launch
    /// bonus is non-zero (the shift ratings it depends on are not part of the kernel).
    pub fn weather(&self, variance: Variance) -> Result<Weather, String> {
        let mut unsupported = Vec::new();
        if self.durability_depression_rate >= 1 {
            unsupported.push("durability decays during the race (durabilityDepressionRate)");
        }
        if self.durability_penalty_for_late_shift >= 1
            || self.durability_penalty_for_red_line_rpm >= 1
        {
            unsupported.push("durability penalties for late shifts / the redline (shift ratings)");
        }
        if self.initial_force_benefit_for_perfect_launch != 0.0 {
            unsupported.push("a perfect-launch bonus (launch rating)");
        }
        let dur0 = self.start_durability();
        let end_static = dur0 < self.threshold(self.durability_threshold_for_debuff_trigger);
        if end_static {
            unsupported.push("an end debuff active from the start (engine cut)");
        }
        if !unsupported.is_empty() {
            return Err(format!(
                "track condition not modelled by the optimizer: {}",
                unsupported.join("; ")
            ));
        }
        // partial end debuff: with constant durability it is either on from the start or never
        let partial = self.durability_threshold_for_partial_debuff_trigger > 0.0f32
            && dur0 < self.threshold(self.durability_threshold_for_partial_debuff_trigger);

        // CalculateTrackDebuffForceModifier, in its order of operations
        let z = 0.0f32; // s10 starts at +0.0
        let pen_p = self.persistent_debuff_force + z;
        let ben_p = self.persistent_force_benefit + z;
        let offset = if self.initial_force_variance_percent > 0.0f32 {
            self.initial_force_variance_percent * (variance.roll() as f32)
        } else {
            0.0f32 // mInitialVarianceOffset keeps its reset value
        };
        let init = self.initial_debuff_force + offset;
        // perfect-launch term: + 0.0 (checked above), then the initial benefit
        let ben_i = ben_p + self.initial_force_benefit;
        let pen_i = pen_p + init;
        let tail = |pen: f32, ben: f32| -> (f32, f32) {
            if partial {
                (
                    pen + self.partial_end_debuff_force,
                    ben + self.partial_end_force_benefit,
                )
            } else {
                (pen, ben)
            }
        };
        let (pen_i, ben_i) = tail(pen_i, ben_i);
        let (pen_p, ben_p) = tail(pen_p, ben_p);
        let m_init = max0(min1(pen_i - ben_i));
        let m_pers = max0(min1(pen_p - ben_p));
        let launch_div =
            if self.rpm_multiplier_gear_count >= 1 && self.optimal_launch_rpm_multiplier > 0.0f32 {
                self.optimal_launch_rpm_multiplier
            } else {
                1.0f32
            };
        Ok(Weather {
            dur: self.initial_debuff_duration,
            m_init,
            m_pers,
            launch_div,
        })
    }
}

/// Request fields: `track_condition` ("rain:rain_3"), `hypermods` ([{"id", "level"}] or
/// [["id", level]], slot order) and `track_variance` ("best" | "zero" | "worst").  Returns None
/// for a dry race.
pub fn from_request(
    request: &Value,
    meta_dir: Option<&Path>,
    car_id: &str,
) -> Result<Option<(Resolved, Variance, Weather)>, String> {
    let id = match request.get("track_condition") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() || s == "none" || s == "dry" => return Ok(None),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("track_condition must be a string like \"rain:rain_3\"".into()),
    };
    let mut fitted = Vec::new();
    if let Some(list) = request.get("hypermods").filter(|v| !v.is_null()) {
        for e in list
            .as_array()
            .ok_or("hypermods must be a list of {\"id\", \"level\"}")?
        {
            let (hid, lvl) = if let Some(a) = e.as_array() {
                (a.first().cloned(), a.get(1).cloned())
            } else {
                (e.get("id").cloned(), e.get("level").cloned())
            };
            let hid = hid
                .and_then(|v| v.as_str().map(str::to_string))
                .ok_or("hypermod entry without an id")?;
            let lvl = lvl
                .and_then(|v| v.as_i64())
                .ok_or_else(|| format!("hypermod {hid}: level must be a whole number"))?;
            fitted.push(Fitted {
                id: hid,
                level: lvl as i32,
            });
        }
    }
    let variance = Variance::parse(request.get("track_variance"))?;
    let tables = Tables::load(meta_dir)?;
    let r = resolve(&tables, &id, car_id, &fitted)?;
    let w = r.debuff.weather(variance)?;
    Ok(Some((r, variance, w)))
}

/// Report block for a resolved condition.
pub fn describe(r: &Resolved, variance: Variance, w: &Weather) -> Value {
    let d = &r.debuff;
    json!({
        "id": r.id,
        "condition": r.condition,
        "intensity": r.intensity,
        "meter": r.meter,
        "variance": variance.name(),
        "hypermods": r.applied.iter().map(|f| json!({"id": f.id, "level": f.level})).collect::<Vec<_>>(),
        "hypermods_skipped": r.skipped.iter().map(|(f, why)| json!({"id": f.id, "level": f.level, "reason": why})).collect::<Vec<_>>(),
        "track_power": r.track_power,
        "tables": r.tables.iter().map(|(n, src)| json!({"name": n, "source": src})).collect::<Vec<_>>(),
        "max_debuff": r.max_debuff,
        "penalty": {
            "initial": d.initial_debuff_force,
            "initial_duration_s": d.initial_debuff_duration,
            "initial_variance": d.initial_force_variance_percent,
            "persistent": d.persistent_debuff_force,
        },
        "mitigation": {
            "initial": d.initial_force_benefit,
            "persistent": d.persistent_force_benefit,
        },
        "force_modifier": {"initial": w.m_init, "persistent": w.m_pers},
        "launch_rpm_divisor": w.launch_div,
        "shift_zones": {
            "white_zone_width_multiplier": d.white_zone_width_multiplier,
            "zone_start_offset_in_white_zone": d.zone_start_offset_in_white_zone,
            "perfect_shift_rpm_multiplier": d.perfect_shift_rpm_multiplier,
            "optimal_launch_rpm_multiplier": d.optimal_launch_rpm_multiplier,
            "rpm_multiplier_gear_count": d.rpm_multiplier_gear_count,
        },
    })
}

/// Cache-key form: the kernel's values, bit for bit.
pub fn cache_key(w: &Weather) -> Value {
    json!([
        w.dur.to_bits(),
        w.m_init.to_bits(),
        w.m_pers.to_bits(),
        w.launch_div.to_bits()
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> Tables {
        Tables::load(None).unwrap()
    }

    #[test]
    fn catalog_lists_rain_with_five_intensities() {
        let c = catalog(&tables());
        assert_eq!(
            c,
            json!([{"id": "rain", "name": "Rain",
                    "intensities": ["rain_1", "rain_2", "rain_3", "rain_4", "rain_5"]}])
        );
    }

    #[test]
    fn rain_levels_resolve() {
        let t = tables();
        for k in 1..=5 {
            let r = resolve(&t, &format!("rain:rain_{k}"), "X", &[]).unwrap();
            let w = r.debuff.weather(Variance::Zero).unwrap();
            // no mitigation: initial = persistent + initial penalty, persistent alone after
            assert_eq!(w.m_pers, r.debuff.persistent_debuff_force);
            assert_eq!(
                w.m_init,
                r.debuff.persistent_debuff_force + r.debuff.initial_debuff_force
            );
            assert_eq!(w.dur, 2.0);
            assert_eq!(w.launch_div, 0.8f32);
            assert_eq!(r.max_debuff, 15 * k);
        }
    }

    #[test]
    fn max_hypermods_cancel_rain() {
        let t = tables();
        let f = [
            Fitted {
                id: "hm_tyres_rain".into(),
                level: 25,
            },
            Fitted {
                id: "hm_body_rain".into(),
                level: 25,
            },
        ];
        let r = resolve(&t, "rain:rain_5", "X", &f).unwrap();
        assert_eq!(r.track_power, 100);
        let w = r.debuff.weather(Variance::Zero).unwrap();
        assert_eq!(w.m_pers, 0.0);
        // initial: 0.75 + 0.25 - (0.788 + 0.263) < 0 -> 0
        assert_eq!(w.m_init, 0.0);
        let w = r.debuff.weather(Variance::Worst).unwrap();
        assert!(w.m_init > 0.0 && w.m_init < 0.06);
    }

    #[test]
    fn variance_and_ineligible() {
        let t = tables();
        let f = [Fitted {
            id: "hm_nope".into(),
            level: 1,
        }];
        let r = resolve(&t, "rain:rain_1", "X", &f).unwrap();
        assert_eq!(r.applied.len(), 0);
        assert_eq!(r.skipped.len(), 1);
        let b = r.debuff.weather(Variance::Best).unwrap();
        let w = r.debuff.weather(Variance::Worst).unwrap();
        // 0.15 + (0.05 -/+ 0.1)
        assert_eq!(b.m_init, 0.15f32 + (0.05f32 + -0.1f32));
        assert_eq!(w.m_init, 0.15f32 + (0.05f32 + 0.1f32));
        assert!(resolve(&t, "rain", "X", &[]).is_err());
        assert!(resolve(&t, "snow:snow_1", "X", &[]).is_err());
    }

    #[test]
    fn round_to_even() {
        assert_eq!(round_even(2.5), 2);
        assert_eq!(round_even(3.5), 4);
        assert_eq!(round_even(70.0), 70);
        assert_eq!(round_even(-2.5), -2);
    }
}
