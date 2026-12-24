//! Car data of the game-data stages (fallback 2026-10-14, upcoming 2026-12-21), stored as deltas.
//!
//! `out/cars`, `out/index.json` and `out/curves.json` always hold the complete current car
//! bundle.  `out/fallback/` holds the previous (fallback) version and `out/upcoming/` a version in
//! preparation (`metadata::STAGES`), each:
//!
//! * `index.json`: its complete index (every car that version has, with its row);
//! * `cars/<car>.json`: only the cars whose data differs from the current data (or that the
//!   current bundle does not have); every other car is identical to its current file;
//! * `curves.json`: the curves those files use, named `fb:<id>` (fallback) or `up:<id>`
//!   (upcoming), so they never collide with the current bundle's curve ids (Unity path ids are per
//!   bundle).
//!
//! The data selection (`metadata::DataMode`, any set of stages) picks the view: a car comes from
//! the newest selected stage that has it.  A car that is in none of the stages is deleted.

use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::metadata::DataMode;

/// Curve-id prefix of the fallback stage.
pub const PREFIX: &str = "fb:";

fn prefix(stage: &str) -> &'static str {
    if stage == "upcoming" { "up:" } else { PREFIX }
}

/// The folder of a stage other than current (`fallback`, `upcoming`).
pub fn stage_dir(out: &Path, stage: &str) -> PathBuf {
    out.join(stage)
}

/// The fallback stage's folder.
pub fn dir(out: &Path) -> PathBuf {
    stage_dir(out, "fallback")
}

/// The curve files of the stages other than current that exist (the car loader adds their curves
/// to the current ones; the prefixes keep them apart).
pub fn curve_files(out: &Path) -> Vec<PathBuf> {
    ["fallback", "upcoming"]
        .iter()
        .map(|s| stage_dir(out, s).join("curves.json"))
        .filter(|p| p.is_file())
        .collect()
}

fn read_obj(path: &Path) -> Option<Map<String, Value>> {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| match v {
            Value::Object(o) => Some(o),
            _ => None,
        })
}

fn write_json(path: &Path, v: &Value, pretty: bool) -> Result<(), String> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let text = if pretty {
        serde_json::to_string_pretty(v)
    } else {
        serde_json::to_string(v)
    }
    .map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// A stage's index; None when that stage's car data is not installed.
pub fn stage_index(out: &Path, stage: &str) -> Option<Map<String, Value>> {
    read_obj(&stage_dir(out, stage).join("index.json"))
}

/// The fallback version's index; None when no fallback car data is installed.
pub fn fallback_index(out: &Path) -> Option<Map<String, Value>> {
    stage_index(out, "fallback")
}

/// Cars with their own fallback file.
pub fn fallback_files(out: &Path) -> BTreeSet<String> {
    stage_files(out, "fallback")
}

/// Cars with their own file in a stage.
pub fn stage_files(out: &Path, stage: &str) -> BTreeSet<String> {
    fs::read_dir(stage_dir(out, stage).join("cars"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_suffix(".json")
                .map(str::to_string)
        })
        .collect()
}

/// The car index of a data selection: every car of the selected stages, each with the row of the
/// newest stage that has it.  A stage car without its own file is identical to the current one,
/// so it is in the view only when the current file exists.
pub fn effective_index(out: &Path, mode: DataMode) -> Result<Map<String, Value>, String> {
    let current = read_obj(&out.join("index.json")).ok_or("index.json unreadable")?;
    let mut idx = Map::new();
    for stage in mode.stages() {
        if stage == "current" {
            for (k, row) in &current {
                idx.entry(k.clone()).or_insert_with(|| row.clone());
            }
            continue;
        }
        let Some(rows) = stage_index(out, stage) else {
            continue;
        };
        let files = stage_files(out, stage);
        for (k, row) in rows {
            if files.contains(&k) || out.join("cars").join(format!("{k}.json")).is_file() {
                idx.entry(k).or_insert(row);
            }
        }
    }
    // no selected stage installed: the current data
    Ok(if idx.is_empty() { current } else { idx })
}

/// The JSON file of a car in a data selection (None: the car is not in that view): the newest
/// selected stage that has the car; its own file, else the identical current one.
pub fn car_path(out: &Path, mode: DataMode, car: &str) -> Option<PathBuf> {
    let cur = out.join("cars").join(format!("{car}.json"));
    let mut any = false;
    for stage in mode.stages() {
        if stage == "current" {
            any = true;
            if cur.is_file() {
                return Some(cur);
            }
            continue;
        }
        let Some(index) = stage_index(out, stage) else {
            continue;
        };
        any = true;
        if index.contains_key(car) {
            let own = stage_dir(out, stage)
                .join("cars")
                .join(format!("{car}.json"));
            if own.is_file() {
                return Some(own);
            }
            if cur.is_file() {
                return Some(cur);
            }
        }
    }
    // no selected stage installed: the current data
    (!any && cur.is_file()).then_some(cur)
}

/// The curves of the fallback files (`fb:` ids).
pub fn fallback_curves(out: &Path) -> Map<String, Value> {
    stage_curves(out, "fallback")
}

/// The curves of a stage's files.
pub fn stage_curves(out: &Path, stage: &str) -> Map<String, Value> {
    read_obj(&stage_dir(out, stage).join("curves.json")).unwrap_or_default()
}

/// Curve ids a car references (string values that are curve ids).
fn curve_refs(car: &Value, curves: &Map<String, Value>, out: &mut BTreeSet<String>) {
    match car {
        Value::String(s) if curves.contains_key(s) => {
            out.insert(s.clone());
        }
        Value::Array(a) => a.iter().for_each(|x| curve_refs(x, curves, out)),
        Value::Object(o) => o.values().for_each(|x| curve_refs(x, curves, out)),
        _ => {}
    }
}

fn namespaced(car: &Value, ids: &BTreeSet<String>, pre: &str) -> Value {
    match car {
        Value::String(s) if ids.contains(s) => json!(format!("{pre}{s}")),
        Value::Array(a) => Value::Array(a.iter().map(|x| namespaced(x, ids, pre)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), namespaced(v, ids, pre)))
                .collect(),
        ),
        v => v.clone(),
    }
}

/// A car with every curve reference replaced by the curve itself: two bundles give the same
/// curve different ids (Unity path ids), so cars are compared by content.
fn resolved(car: &Value, curves: &Map<String, Value>) -> Value {
    match car {
        Value::String(s) => match curves.get(s) {
            Some(c) => json!({ "curve": c }),
            None => car.clone(),
        },
        Value::Array(a) => Value::Array(a.iter().map(|x| resolved(x, curves)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), resolved(v, curves)))
                .collect(),
        ),
        v => v.clone(),
    }
}

/// `fb` equals `cur` apart from object keys only `cur` has (fields a newer bundle added, such
/// as 6.8.0's `HypermodEnabledCar`, which the fallback version never had and never reads).
fn same_or_extended(fb: &Value, cur: &Value) -> bool {
    match (fb, cur) {
        (Value::Object(a), Value::Object(b)) => a
            .iter()
            .all(|(k, v)| b.get(k).is_some_and(|w| same_or_extended(v, w))),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_or_extended(x, y))
        }
        (x, y) => x == y,
    }
}

/// Whether a fallback car (with its curves) differs in content from the current one; fields only
/// the current car has do not count.
pub fn differs(
    fb_car: &Value,
    fb_curves: &Map<String, Value>,
    cur_car: Option<&Value>,
    cur_curves: &Map<String, Value>,
) -> bool {
    match cur_car {
        None => true,
        Some(c) => !same_or_extended(&resolved(fb_car, fb_curves), &resolved(c, cur_curves)),
    }
}

/// Store cars' fallback data (their JSON as of the fallback version, with the curves they use).
pub fn save(
    out: &Path,
    cars: &[(String, Value)],
    curves: &Map<String, Value>,
) -> Result<(), String> {
    save_to(out, "fallback", cars, curves)
}

/// Store cars' data in a stage (their JSON as of that version, with the curves they use).
fn save_to(
    out: &Path,
    stage: &str,
    cars: &[(String, Value)],
    curves: &Map<String, Value>,
) -> Result<(), String> {
    if cars.is_empty() {
        return Ok(());
    }
    let pre = prefix(stage);
    let d = stage_dir(out, stage);
    let mut sc = stage_curves(out, stage);
    for (car, data) in cars {
        let mut ids = BTreeSet::new();
        curve_refs(data, curves, &mut ids);
        for id in &ids {
            sc.insert(format!("{pre}{id}"), curves[id].clone());
        }
        write_json(
            &d.join("cars").join(format!("{car}.json")),
            &namespaced(data, &ids, pre),
            true,
        )?;
    }
    write_json(&d.join("curves.json"), &Value::Object(sc), false)
}

/// Install a complete car bundle as a stage other than current (2026-12-21: the upcoming version,
/// or a fallback that no previous current left): its index, and a file for each car whose data
/// differs from the installed current data (or that current lacks).  Replaces the stage.  Returns
/// the number of cars with their own file.
pub fn install_stage(
    out: &Path,
    stage: &str,
    cars: &std::collections::BTreeMap<String, Value>,
    curves: &Value,
    index: &Value,
) -> Result<usize, String> {
    let d = stage_dir(out, stage);
    if d.exists() {
        fs::remove_dir_all(&d).map_err(|e| e.to_string())?;
    }
    let curves = curves.as_object().cloned().unwrap_or_default();
    let cur_curves = read_obj(&out.join("curves.json")).unwrap_or_default();
    use rayon::prelude::*;
    let list: Vec<(&String, &Value)> = cars.iter().collect();
    let own: Vec<(String, Value)> = list
        .par_iter()
        .filter_map(|(k, car)| {
            let cur = read_obj(&out.join("cars").join(format!("{k}.json"))).map(Value::Object);
            differs(car, &curves, cur.as_ref(), &cur_curves).then(|| ((*k).clone(), (*car).clone()))
        })
        .collect();
    save_to(out, stage, &own, &curves)?;
    write_json(&d.join("index.json"), index, true)?;
    Ok(own.len())
}

/// Remove a stage's car data.
pub fn remove_stage(out: &Path, stage: &str) -> Result<(), String> {
    let d = stage_dir(out, stage);
    if d.exists() {
        fs::remove_dir_all(&d).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A new game version: the installed current car data becomes the fallback (index only; its
/// files are saved as they come to differ).  The old fallback is dropped.  Without installed car
/// data there is no previous version and no fallback is created.
pub fn rotate(out: &Path) -> Result<(), String> {
    let d = dir(out);
    if d.exists() {
        fs::remove_dir_all(&d).map_err(|e| e.to_string())?;
    }
    // no installed car data yet: there is no previous version, so no fallback is created
    let Some(idx) = read_obj(&out.join("index.json")).filter(|i| !i.is_empty()) else {
        return Ok(());
    };
    write_json(&d.join("index.json"), &Value::Object(idx), true)
}

/// Before the current car data is replaced: save the fallback data of every car the change
/// touches (removed, or different in content) that has no fallback file yet and is in the
/// fallback version.  `new_cars` / `new_curves` are the incoming bundle.
pub fn preserve(
    out: &Path,
    new_cars: &std::collections::BTreeMap<String, Value>,
    new_curves: &Value,
) -> Result<usize, String> {
    let Some(fb_idx) = fallback_index(out) else {
        return Ok(0);
    };
    let have = fallback_files(out);
    let old_curves = read_obj(&out.join("curves.json")).unwrap_or_default();
    let new_curves = new_curves.as_object().cloned().unwrap_or_default();
    // every fallback car is compared on its own: side by side (2026-11-16), in index order
    use rayon::prelude::*;
    let todo: Vec<&String> = fb_idx.keys().filter(|k| !have.contains(*k)).collect();
    let keep: Vec<(String, Value)> = todo
        .par_iter()
        .filter_map(|k| {
            let old = read_obj(&out.join("cars").join(format!("{k}.json"))).map(Value::Object)?;
            differs(&old, &old_curves, new_cars.get(*k), &new_curves).then(|| ((*k).clone(), old))
        })
        .collect();
    save(out, &keep, &old_curves)?;
    Ok(keep.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "motioncsr-fb-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(d.join("cars")).unwrap();
        d
    }

    fn install(out: &Path, cars: &[(&str, Value)], curves: Value) {
        let mut idx = Map::new();
        for (k, v) in cars {
            write_json(&out.join("cars").join(format!("{k}.json")), v, true).unwrap();
            idx.insert(k.to_string(), json!({"tier": 0}));
        }
        write_json(&out.join("index.json"), &Value::Object(idx), true).unwrap();
        write_json(&out.join("curves.json"), &curves, false).unwrap();
    }

    #[test]
    fn delta_views_and_curve_namespacing() {
        let out = tmp();
        // fallback version: a (curve 1 = [1]), b, gone
        install(
            &out,
            &[
                ("a", json!({"t": "1"})),
                ("b", json!({"x": 1})),
                ("gone", json!({"y": 1})),
            ],
            json!({"1": [1]}),
        );
        rotate(&out).unwrap();
        // the new current: a's curve 1 changes content, b unchanged, gone removed, new added
        let new_cars: BTreeMap<String, Value> = [
            ("a".to_string(), json!({"t": "1"})),
            ("b".to_string(), json!({"x": 1})),
            ("new".to_string(), json!({"z": 1})),
        ]
        .into();
        assert_eq!(preserve(&out, &new_cars, &json!({"1": [2]})).unwrap(), 2);
        let _ = fs::remove_file(out.join("cars/gone.json"));
        install(
            &out,
            &[
                ("a", json!({"t": "1"})),
                ("b", json!({"x": 1})),
                ("new", json!({"z": 1})),
            ],
            json!({"1": [2]}),
        );
        // fallback files only for a (curve changed) and gone (removed)
        assert_eq!(
            fallback_files(&out),
            ["a", "gone"].iter().map(|s| s.to_string()).collect()
        );
        let fa = read_obj(&dir(&out).join("cars/a.json")).unwrap();
        assert_eq!(fa["t"], "fb:1");
        assert_eq!(fallback_curves(&out)["fb:1"], json!([1]));
        // views
        let keys = |m| {
            effective_index(&out, m)
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(DataMode::parse("current").unwrap()), ["a", "b", "new"]);
        assert_eq!(keys(DataMode::DEFAULT), ["a", "b", "gone", "new"]);
        assert_eq!(
            keys(DataMode::parse("fallback").unwrap()),
            ["a", "b", "gone"]
        );
        assert!(
            car_path(&out, DataMode::parse("fallback").unwrap(), "a")
                .unwrap()
                .starts_with(dir(&out))
        );
        assert!(
            car_path(&out, DataMode::parse("fallback").unwrap(), "b")
                .unwrap()
                .starts_with(out.join("cars"))
        );
        assert!(car_path(&out, DataMode::parse("fallback").unwrap(), "new").is_none());
        assert!(
            car_path(&out, DataMode::DEFAULT, "gone")
                .unwrap()
                .starts_with(dir(&out))
        );
        assert!(car_path(&out, DataMode::parse("current").unwrap(), "gone").is_none());
        // a further change of b within the same version saves b's fallback data once
        let newer: BTreeMap<String, Value> = [
            ("a".to_string(), json!({"t": "1"})),
            ("b".to_string(), json!({"x": 2})),
            ("new".to_string(), json!({"z": 1})),
        ]
        .into();
        assert_eq!(preserve(&out, &newer, &json!({"1": [2]})).unwrap(), 1);
        assert_eq!(read_obj(&dir(&out).join("cars/b.json")).unwrap()["x"], 1);
        // a field only the newer car has does not make it differ
        assert!(!differs(
            &json!({"x": 1}),
            &Map::new(),
            Some(&json!({"x": 1, "new": 0})),
            &Map::new()
        ));
        assert!(differs(
            &json!({"x": 1, "old": 0}),
            &Map::new(),
            Some(&json!({"x": 1})),
            &Map::new()
        ));
        // no installed car data: no fallback
        let empty = tmp();
        rotate(&empty).unwrap();
        assert!(fallback_index(&empty).is_none() && !dir(&empty).exists());
        let _ = fs::remove_dir_all(&empty);
        // the next version: the fallback becomes today's current; old fallback-only cars go
        rotate(&out).unwrap();
        assert!(fallback_files(&out).is_empty());
        assert!(!fallback_index(&out).unwrap().contains_key("gone"));
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn upcoming_stage_newest_wins() {
        let out = tmp();
        // current: a (curve 1 = [1]), b; fallback: b differs, old only there
        install(
            &out,
            &[("a", json!({"t": "1"})), ("b", json!({"x": 1}))],
            json!({"1": [1]}),
        );
        save(
            &out,
            &[
                ("b".into(), json!({"x": 0})),
                ("old".into(), json!({"y": 0})),
            ],
            &Map::new(),
        )
        .unwrap();
        write_json(
            &dir(&out).join("index.json"),
            &json!({"a": {}, "b": {}, "old": {}}),
            true,
        )
        .unwrap();
        // upcoming: a's curve changes, b identical to current, new car
        let cars: BTreeMap<String, Value> = [
            ("a".to_string(), json!({"t": "7"})),
            ("b".to_string(), json!({"x": 1})),
            ("new".to_string(), json!({"z": 1})),
        ]
        .into();
        let n = install_stage(
            &out,
            "upcoming",
            &cars,
            &json!({"7": [2]}),
            &json!({"a": {"up": 1}, "b": {"up": 1}, "new": {"up": 1}}),
        )
        .unwrap();
        assert_eq!(n, 2); // a (curve content), new
        assert_eq!(
            stage_files(&out, "upcoming"),
            ["a", "new"].iter().map(|s| s.to_string()).collect()
        );
        assert_eq!(
            read_obj(&stage_dir(&out, "upcoming").join("cars/a.json")).unwrap()["t"],
            "up:7"
        );
        assert_eq!(stage_curves(&out, "upcoming")["up:7"], json!([2]));
        assert_eq!(curve_files(&out).len(), 2);
        let m = |s: &str| DataMode::parse(s).unwrap();
        let keys = |s: &str| {
            effective_index(&out, m(s))
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(keys("upcoming+current+fallback"), ["a", "b", "new", "old"]);
        assert_eq!(keys("upcoming"), ["a", "b", "new"]);
        assert_eq!(keys("upcoming+fallback"), ["a", "b", "new", "old"]);
        // rows of the newest stage
        assert_eq!(
            effective_index(&out, m("upcoming+current")).unwrap()["a"],
            json!({"up": 1})
        );
        // files: the newest stage's own, else the identical current one
        let from = |s: &str, car: &str| car_path(&out, m(s), car).unwrap();
        assert!(from("upcoming+current", "a").starts_with(stage_dir(&out, "upcoming")));
        assert!(from("upcoming+current", "b").starts_with(out.join("cars")));
        assert!(from("upcoming+fallback", "b").starts_with(out.join("cars"))); // upcoming's b = current
        assert!(from("current+fallback", "b").starts_with(out.join("cars")));
        assert!(from("fallback", "b").starts_with(dir(&out)));
        assert!(car_path(&out, m("current"), "new").is_none());
        remove_stage(&out, "upcoming").unwrap();
        assert!(stage_index(&out, "upcoming").is_none());
        // a stage that is not installed: nothing from it
        assert_eq!(keys("upcoming+current"), ["a", "b"]);
        let _ = fs::remove_dir_all(&out);
    }
}
