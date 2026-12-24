//! Car metadata for the Web UI (2026-10-01ay): the car list and, per car state, everything the
//! constraint form needs (legal stages, fusion slots, E.C. range, restoration, tuning unlocks).

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::build_domain::{BuildRestrictions, GOALS};
use crate::car_repository::CarDataRepository;
use crate::fusion::{CATEGORY_COUNT, category_name};
use crate::optimizer_context::{AXIS_NAMES, AXIS_TICKS};

/// "MercedesAMG_GTBlackSeriesReward_2020" -> "MercedesAMG GT Black Series Reward 2020".
pub fn pretty_name(crdb: &str) -> String {
    let mut out = String::new();
    for (i, part) in crdb.split('_').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let chars: Vec<char> = part.chars().collect();
        for (j, &c) in chars.iter().enumerate() {
            // split lower->Upper boundaries in model names (not inside the manufacturer token)
            if i > 0 && j > 0 && c.is_uppercase() && chars[j - 1].is_lowercase() {
                out.push(' ');
            }
            out.push(c);
        }
    }
    out
}

/// Game names (`assets/car_names.json`, from Localisation_EN.ASTC): crdb -> {short, medium, long}.
fn game_names(repo: &CarDataRepository) -> Value {
    let real =
        std::fs::canonicalize(repo.out_path()).unwrap_or_else(|_| repo.out_path().to_path_buf());
    let Some(data_root) = real.parent() else {
        return Value::Null;
    };
    let path = data_root.join("assets").join("car_names.json");
    if !path.exists() {
        let dirs = crate::game_assets::DataDirs {
            out: repo.out_path().to_path_buf(),
            meta: PathBuf::new(),
            assets: data_root.join("assets"),
        };
        let _ = crate::game_assets::refresh_names(&dirs);
    }
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

/// Community world records (`assets/world_records.json`, CSR2WorldRecordsDB, 2026-10-10):
/// crdb -> {"base"?, "ec"?, "ur"?}, each {driver?, time, link?, note?, ec?} for the records with a
/// time and a driver or a shift-pattern link (driver null: the record holder is offline).  The list keeps one row per car state: "<crdb>" (E.C. level 0),
/// "<crdb>_EC" (E.C. level from "Ingame Name Clarification", e.g. "(E.C. Level 50)") and
/// "<crdb>_UR" (unrestored).
fn world_records(repo: &CarDataRepository) -> std::collections::HashMap<String, Value> {
    let mut out: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let real =
        std::fs::canonicalize(repo.out_path()).unwrap_or_else(|_| repo.out_path().to_path_buf());
    let Some(path) = real
        .parent()
        .map(|p| p.join("assets").join("world_records.json"))
    else {
        return out;
    };
    let Some(rows) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return out;
    };
    let text = |r: &Value, k: &str| {
        r.get(k)
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string())
            })
            .filter(|s| !s.is_empty() && s != "n.A." && s != "null")
    };
    for r in rows.as_array().into_iter().flatten() {
        let (Some(id), Some(time)) = (text(r, "DB Name"), text(r, "WR-BEST ET")) else {
            continue;
        };
        let driver = text(r, "WR-DRIVER");
        if !time.parse::<f64>().is_ok_and(|t| t > 0.0) {
            continue;
        }
        let (car, state) = match (id.strip_suffix("_EC"), id.strip_suffix("_UR")) {
            (Some(c), _) => (c.to_string(), "ec"),
            (_, Some(c)) => (c.to_string(), "ur"),
            _ => (id.clone(), "base"),
        };
        let link = text(r, "SHIFT Links")
            .filter(|l| l.starts_with("https://") || l.starts_with("http://"));
        if driver.is_none() && link.is_none() {
            continue;
        }
        let note = text(r, "WR Addon").filter(|n| n != "Maxed Out");
        // "Aston Martin DB5 (E.C. Level 50)" -> 50
        let ec = text(r, "Ingame Name Clarification").and_then(|n| {
            let tail = n.split("E.C. Level").nth(1)?;
            tail.trim()
                .split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse::<i64>()
                .ok()
        });
        let rec = json!({"driver": driver, "time": time, "link": link, "note": note, "ec": ec});
        let slot = out.entry(car).or_insert_with(|| json!({}));
        slot[state] = rec;
    }
    out
}

/// CarPricing rarity: crdb -> (specialRarity stars, super rare).  Super rare is the pricing flag or
/// a high-stakes prize car (`prize_cars`: the game gives those with a super-rare car source).
fn rarity_table(
    repo: &CarDataRepository,
) -> std::collections::HashMap<String, (Option<i64>, bool)> {
    let mut out = std::collections::HashMap::new();
    let Some(meta_dir) = repo.meta_path() else {
        return out;
    };
    let Ok(v) = crate::metadata::load(meta_dir, "CarPricing") else {
        return out;
    };
    let prizes = crate::prize_cars::load(Some(meta_dir));
    for r in v["CarPricing"]["pricingList"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(id) = r["id"].as_str()
            && r.get("garageCash").is_some()
        {
            out.insert(
                id.to_string(),
                (
                    r.get("specialRarity").and_then(Value::as_i64),
                    r["SuperRare"].as_bool().unwrap_or(false) || prizes.contains(id),
                ),
            );
        }
    }
    out
}

/// `index.json` rows reduced to what the car picker shows, sorted by name.
pub fn car_list(repo: &CarDataRepository) -> Result<Value, String> {
    let mode = crate::metadata::data_mode(repo.meta_path().unwrap_or(repo.out_path()));
    let idx = Value::Object(crate::car_fallback::effective_index(repo.out_path(), mode)?);
    let obj = idx.as_object().ok_or("index.json must be an object")?;
    let data = repo.progression_data().ok();
    let names = game_names(repo);
    let rarity = rarity_table(repo);
    let records = world_records(repo);
    let new_cars = repo
        .meta_path()
        .map(crate::new_cars::load)
        .unwrap_or_default();
    let mut rows: Vec<Value> = obj.iter().map(|(k, v)| {
        let ec = data.as_ref().and_then(|d| d.max_ec_level(k).ok()).unwrap_or(0);
        let super_ec = data.as_ref().and_then(|d| d.super_rarity_level(k).ok()).flatten();
        let (stars, super_rare) = rarity.get(k).copied().unwrap_or((None, false));
        // no CarPricing row in any metadata stage: the car is in the car database but its game
        // metadata is not (yet) there (2026-12-16)
        let incomplete = !rarity.contains_key(k);
        let n = names.get(k);
        let pick = |key: &str| n.and_then(|n| n.get(key)).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let fallback = pretty_name(k);
        json!({
            "id": k, "name": pick("medium").unwrap_or_else(|| fallback.clone()),
            "names": {"short": pick("short").unwrap_or_else(|| fallback.clone()), "medium": pick("medium").unwrap_or_else(|| fallback.clone()),
                      "long": pick("long").unwrap_or_else(|| fallback.clone())},
            "stars": stars, "super_rare": super_rare,
            "super_rare_ec": super_ec.filter(|_| !super_rare),
            "tier": v.get("tier").and_then(Value::as_i64).map(|t| t + 1),
            "pp": v.get("pp").cloned().unwrap_or(Value::Null),
            "bhp": v.get("bhp").cloned().unwrap_or(Value::Null),
            "manufacturer": v.get("manufacturer").cloned().unwrap_or(Value::Null),
            "ev": v.get("isEV").and_then(Value::as_i64).unwrap_or(0) != 0,
            // an Elite Tuner car (the game's TNR cars)
            "tuner": v.get("isTuner").and_then(Value::as_i64).unwrap_or(0) != 0,
            "max_ec": ec,
            // the versions whose new-cars list names the car, newest first
            "new_in": new_cars.cars.get(k).cloned().unwrap_or_default(),
            "incomplete": incomplete,
            "wr": records.get(k).cloned().unwrap_or(Value::Null),
        })
    }).collect();
    rows.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
    });
    let goals: Vec<Value> = GOALS
        .iter()
        .map(|g| json!({"key": g.key, "unit": g.unit, "maximise": g.maximise}))
        .collect();
    Ok(
        json!({"cars": rows, "new_cars_versions": new_cars.versions, "goals": goals, "categories": (0..CATEGORY_COUNT).map(|c| category_name(c as u8)).collect::<Vec<_>>(),
               "track_conditions": crate::track_conditions::Tables::load(repo.meta_path())
                   .map(|t| crate::track_conditions::catalog(&t))
                   .unwrap_or_else(|_| json!([]))}),
    )
}

/// Constraint-form metadata of one car state: `{"car", "ec_level", "acquisition", "restoration"}`.
pub fn car_info(repo: &CarDataRepository, req: &Value) -> Result<Value, String> {
    let car = req
        .get("car")
        .and_then(Value::as_str)
        .ok_or("car-info needs \"car\"")?
        .to_string();
    let mut spec = Map::new();
    spec.insert("car".into(), json!(car));
    spec.insert("goal".into(), json!("quarter_mile"));
    for k in ["ec_level", "acquisition", "restoration"] {
        if let Some(v) = req.get(k) {
            spec.insert(k.into(), v.clone());
        }
    }
    let restrictions = BuildRestrictions::from_json(&Value::Object(spec))?;
    let domain = repo.resolve_build_domain(&restrictions)?;
    let info = repo.car_domain_info(&car)?;
    let rarity = rarity_table(repo);
    let incomplete = !rarity.contains_key(&car);
    let (base_stars, base_super) = rarity.get(&car).copied().unwrap_or((None, false));
    let state = (domain.ec_level > 0)
        .then(|| {
            repo.car_state_progression(&car, domain.ec_level, domain.acquisition)
                .ok()
        })
        .flatten();
    let stars = state.as_ref().map_or(base_stars, |s| Some(s.rarity_stars));
    let super_rare = base_super || state.as_ref().is_some_and(|s| s.super_rarity_achieved);
    let data = repo.progression_data()?;
    let max_ec = data.max_ec_level(&car).unwrap_or(0);
    let super_ec = data
        .super_rarity_level(&car)
        .ok()
        .flatten()
        .filter(|_| !base_super);

    let mut categories = Vec::new();
    for c in 0..CATEGORY_COUNT {
        let slots: Vec<Value> = domain
            .slots
            .iter()
            .filter(|s| s.category as usize == c)
            .map(|s| {
                json!({
                    "stage": s.stage, "grades": s.grades,
                })
            })
            .collect();
        categories.push(json!({
            "name": category_name(c as u8),
            "stages": domain.stage_options[c],
            "fusion_slots": slots,
        }));
    }
    let meta = repo.optimizer_metadata();
    let tuning: Vec<Value> = [(1, 0usize), (2, 1), (5, 2)].iter().map(|&(ty, axis)| {
        let crit = meta.criteria.iter().find(|c| c.tuning_type == ty);
        let (lo, hi) = AXIS_TICKS[axis];
        json!({
            "axis": AXIS_NAMES[axis],
            "unlock_category": crit.filter(|c| c.upgrade_type < CATEGORY_COUNT).map(|c| category_name(c.upgrade_type as u8)),
            "unlock_stage": crit.map(|c| c.upgrade_stage - 1),
            "min": if axis == 0 { lo as f64 / 100.0 } else { lo as f64 },
            "max": if axis == 0 { hi as f64 / 100.0 } else { hi as f64 },
            "step": if axis == 0 { 0.01 } else { 1.0 },
        })
    }).collect();
    Ok(json!({
        "car": car,
        "name": pretty_name(&car),
        "tier": info.tier1,
        "stars": stars,
        "super_rare": super_rare,
        "super_rare_ec": super_ec,
        "incomplete": incomplete,
        "ev": info.is_ev,
        "ec_level": domain.ec_level,
        "max_ec": max_ec,
        "acquisition": domain.acquisition.name(),
        "restoration": domain.restoration.name(),
        "restoration_options": info.restoration_options(),
        "tuning_allowed": domain.tuning_allowed,
        "profile_index": domain.profile_index,
        "categories": categories,
        "tuning": tuning,
    }))
}
