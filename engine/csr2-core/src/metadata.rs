//! Three-stage metadata (2026-12-21; two stages since 2026-10-14): the game data of up to three game
//! versions, newest first: `upcoming` (a release in preparation, when there is one), `current`
//! (the live game: the Google Play release, or its active OTA) and `fallback` (the version before
//! current).  A car's records come from the newest selected stage that has them; older stages
//! only fill in what newer ones lack; native defaults last.

use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub const TRACKER: &str = "versions.json";

/// The stages, newest first: the order their data is used in.
pub const STAGES: [&str; 3] = ["upcoming", "current", "fallback"];

/// The tracker `versions.json`: `current`, `fallback`, `upcoming` (the metadata version each stage
/// downloads, as the metadata service knows it; a stage that is not installed has none), `stages`
/// (per stage: `release`, the game version it stands for, e.g. 6.9.81 for 6.9.2's OTA_1, which the
/// service never serves; `metadata`; `branch` and `database`, its asset database), `hashes` (per
/// stage and block) and `data_mode`.  Without a tracker: `{}`.
pub fn versions(root: &Path) -> Result<Value, String> {
    let path = root.join(TRACKER);
    if !path.exists() {
        return Ok(json!({"hashes": {}}));
    }
    let v = read(&path)?;
    if !v.is_object() {
        return Err(format!("{}: not an object", path.display()));
    }
    Ok(v)
}

pub fn current_dir(root: &Path) -> PathBuf {
    if root.join("current").is_dir() || root.join(TRACKER).exists() {
        root.join("current")
    } else {
        root.to_path_buf() // Existing flat installations remain usable before the first refresh.
    }
}

pub fn read(path: &Path) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Fill missing *record groups*, never overwrite a current record or merge an old field into it.
/// Positional arrays and global physics/default values remain from the current block.
/// The fallback block is consumed: the rows it contributes are moved, not copied.
fn merge(current: &mut Value, fallback: Value, field: &str) {
    match (current, fallback) {
        (Value::Object(c), Value::Object(f)) => {
            for (key, value) in f {
                if let Some(existing) = c.get_mut(&key) {
                    merge(existing, value, &key);
                } else {
                    c.insert(key, value);
                }
            }
        }
        (Value::Array(c), Value::Array(f)) => {
            let key = match field {
                "CarFusionParts" | "CarTuningEntries" => "CarDBKey",
                "pricingList" => "id",
                "CarFusionProfiles" => "ProfileIndex",
                "Schemes" => "SchemeID",
                "RarityStarUpgradeSequence" => "Tier",
                _ => return,
            };
            // A row's identity is its key value; text keys are compared as they are (no copy),
            // anything else by its JSON form.  A missing or empty CarDBKey is the default group.
            enum Id<'a> {
                Text(&'a str),
                Other(String),
            }
            fn identity<'a>(row: &'a Value, key: &str) -> Id<'a> {
                match row.get(key) {
                    Some(Value::String(s)) if !(key == "CarDBKey" && s.is_empty()) => Id::Text(s),
                    None | Some(Value::Null) | Some(Value::String(_)) if key == "CarDBKey" => {
                        Id::Other(String::new())
                    }
                    Some(v) => Id::Other(v.to_string()),
                    None => Id::Other(Value::Null.to_string()),
                }
            }
            let mut texts: HashSet<&str> = HashSet::new();
            let mut others: HashSet<String> = HashSet::new();
            for row in c.iter() {
                match identity(row, key) {
                    Id::Text(s) => {
                        texts.insert(s);
                    }
                    Id::Other(s) => {
                        others.insert(s);
                    }
                }
            }
            // Keep all rows belonging to a missing car; a car's stage/grade/tuning rows are a group.
            let keep: Vec<Value> = f
                .into_iter()
                .filter(|row| match identity(row, key) {
                    Id::Text(s) => !texts.contains(s),
                    Id::Other(s) => !others.contains(&s),
                })
                .collect();
            for mut row in keep {
                if field == "CarFusionParts" {
                    row["_metadata_fallback"] = json!(true);
                }
                c.push(row);
            }
        }
        _ => {}
    }
}

/// The stages in use (2026-12-21: any non-empty set; before, one of three choices), chosen in the
/// web UI's Simulation settings and kept in the tracker as `data_mode`, e.g. "current+fallback"
/// (the default).  Data of a stage that is not installed is simply absent.  It never decides what
/// is deleted from the data cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataMode {
    pub upcoming: bool,
    pub current: bool,
    pub fallback: bool,
}

impl DataMode {
    /// Current, with the fallback filling in.
    pub const DEFAULT: DataMode = DataMode {
        upcoming: false,
        current: true,
        fallback: true,
    };
    /// Every stage (the fusion capability is computed for every car of every stage).
    pub const ALL: DataMode = DataMode {
        upcoming: true,
        current: true,
        fallback: true,
    };
    pub fn has(self, stage: &str) -> bool {
        match stage {
            "upcoming" => self.upcoming,
            "current" => self.current,
            "fallback" => self.fallback,
            _ => false,
        }
    }
    /// The selected stages, newest first.
    pub fn stages(self) -> impl Iterator<Item = &'static str> {
        STAGES.into_iter().filter(move |s| self.has(s))
    }
    /// "current+fallback" style (newest first); any order and "+" or "," separators are read.
    /// "both", the two-stage default (stored by earlier versions, sent by a web UI loaded from
    /// one), is current+fallback.
    pub fn parse(s: &str) -> Option<DataMode> {
        let mut m = DataMode {
            upcoming: false,
            current: false,
            fallback: false,
        };
        for part in s.split(['+', ',']).map(str::trim).filter(|p| !p.is_empty()) {
            match part {
                "upcoming" => m.upcoming = true,
                "current" => m.current = true,
                "fallback" => m.fallback = true,
                "both" => {
                    m.current = true;
                    m.fallback = true;
                }
                _ => return None,
            }
        }
        (m.upcoming || m.current || m.fallback).then_some(m)
    }
    pub fn name(self) -> String {
        self.stages().collect::<Vec<_>>().join("+")
    }
}

/// The data mode of a metadata root (tracker `data_mode`; default current+fallback).
pub fn data_mode(root: &Path) -> DataMode {
    versions(root)
        .ok()
        .and_then(|v| {
            v.get("data_mode")
                .and_then(Value::as_str)
                .and_then(DataMode::parse)
        })
        .unwrap_or(DataMode::DEFAULT)
}

/// The installed stages, newest first, with the release each stands for (`stages.<s>.release`,
/// e.g. 6.9.81 for an OTA; else the tracked version).  Reads only the tracker and the folders'
/// existence: cheap enough for the web UI's status poll.
pub fn installed_stages(root: &Path) -> Vec<(&'static str, String)> {
    let Ok(v) = versions(root) else {
        return Vec::new();
    };
    STAGES
        .into_iter()
        .filter_map(|stage| {
            let release = v["stages"][stage]["release"]
                .as_str()
                .or_else(|| v[stage].as_str())?;
            let dir = if stage == "current" {
                current_dir(root)
            } else {
                root.join(stage)
            };
            dir.is_dir().then(|| (stage, release.to_string()))
        })
        .collect()
}

/// Store the data mode in the tracker (written atomically; the updater keeps the field).
pub fn set_data_mode(root: &Path, mode: DataMode) -> Result<(), String> {
    let mut v = versions(root)?;
    v["data_mode"] = json!(mode.name());
    let path = root.join(TRACKER);
    let tmp = root.join(format!("{TRACKER}.tmp"));
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
}

/// A metadata block as the selected data mode sees it.
pub fn load(root: &Path, name: &str) -> Result<Value, String> {
    load_mode(root, name, data_mode(root))
}

fn load_mode(root: &Path, name: &str, mode: DataMode) -> Result<Value, String> {
    let file = format!("{name}.meta");
    let path = |stage: &str| {
        if stage == "current" {
            current_dir(root).join(&file)
        } else {
            root.join(stage).join(&file)
        }
    };
    // the selected stages that have the block, newest first; with none of them, any stage
    let mut files: Vec<PathBuf> = mode.stages().map(path).filter(|p| p.exists()).collect();
    if files.is_empty() {
        files = STAGES
            .into_iter()
            .map(path)
            .filter(|p| p.exists())
            .collect();
        files.truncate(1);
    }
    let Some(first) = files.first() else {
        return Err(format!("{name}: in no installed stage"));
    };
    if files.len() == 1 {
        return read(first);
    }
    // the stages are parsed side by side (2026-11-10: they were most of the start-up time)
    let parsed: Vec<Result<Value, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = files.iter().map(|f| s.spawn(move || read(f))).collect();
        handles
            .into_iter()
            .zip(&files)
            .map(|(h, f)| {
                h.join()
                    .unwrap_or_else(|_| Err(format!("{}: reader failed", f.display())))
            })
            .collect()
    });
    let mut parsed = parsed.into_iter();
    let mut value = parsed.next().expect("one stage")?;
    for older in parsed {
        merge(&mut value, older?, "");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_car_uses_fallback_but_current_records_and_defaults_win() {
        let mut c = json!({"CarTuningEntries": [
            {"CarDBKey":null,"WeightPercentage":10}, {"CarDBKey":"new","WeightPercentage":20}
        ], "pricingList":[{"id":"new","specialRarity":0}], "positional":[1,2]});
        let f = json!({"CarTuningEntries": [
            {"CarDBKey":null,"WeightPercentage":99}, {"CarDBKey":"new","WeightPercentage":99},
            {"CarDBKey":"ota","WeightPercentage":30}, {"CarDBKey":"ota","WeightPercentage":40}
        ], "pricingList":[{"id":"new","specialRarity":5},{"id":"ota","specialRarity":4}], "positional":[3,4,5]});
        merge(&mut c, f, "");
        assert_eq!(c["CarTuningEntries"].as_array().unwrap().len(), 4);
        assert_eq!(c["CarTuningEntries"][0]["WeightPercentage"], 10);
        assert_eq!(c["CarTuningEntries"][1]["WeightPercentage"], 20);
        assert_eq!(c["pricingList"][0]["specialRarity"], 0);
        assert_eq!(c["pricingList"][1]["id"], "ota");
        assert_eq!(c["positional"], json!([1, 2]));
    }

    #[test]
    fn data_mode_names() {
        assert_eq!(DataMode::DEFAULT.name(), "current+fallback");
        assert_eq!(DataMode::ALL.name(), "upcoming+current+fallback");
        assert_eq!(
            DataMode::parse("fallback, upcoming").unwrap().name(),
            "upcoming+fallback"
        );
        assert_eq!(DataMode::parse("current+fallback"), Some(DataMode::DEFAULT));
        assert_eq!(DataMode::parse(""), None);
        assert_eq!(DataMode::parse("both"), Some(DataMode::DEFAULT));
        assert_eq!(DataMode::parse("current+nope"), None);
    }

    #[test]
    fn newest_selected_stage_wins_older_ones_fill_in() {
        let root = std::env::temp_dir().join(format!("mcsr-meta-stages-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let block = |stage: &str, rows: Value| {
            fs::create_dir_all(root.join(stage)).unwrap();
            fs::write(
                root.join(stage).join("CarPricing.meta"),
                json!({"CarPricing": {"pricingList": rows}}).to_string(),
            )
            .unwrap();
        };
        block(
            "fallback",
            json!([{"id": "a", "v": "fb"}, {"id": "old", "v": "fb"}]),
        );
        block(
            "current",
            json!([{"id": "a", "v": "cur"}, {"id": "b", "v": "cur"}]),
        );
        block(
            "upcoming",
            json!([{"id": "b", "v": "up"}, {"id": "new", "v": "up"}]),
        );
        fs::write(root.join(TRACKER), "{}").unwrap();
        let rows = |m: &str| {
            let v = load_mode(&root, "CarPricing", DataMode::parse(m).unwrap()).unwrap();
            let mut r: Vec<String> = v["CarPricing"]["pricingList"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| format!("{}={}", r["id"].as_str().unwrap(), r["v"].as_str().unwrap()))
                .collect();
            r.sort();
            r.join(" ")
        };
        assert_eq!(rows("current+fallback"), "a=cur b=cur old=fb");
        assert_eq!(
            rows("upcoming+current+fallback"),
            "a=cur b=up new=up old=fb"
        );
        assert_eq!(rows("upcoming+fallback"), "a=fb b=up new=up old=fb");
        assert_eq!(rows("fallback"), "a=fb old=fb");
        assert_eq!(rows("upcoming"), "b=up new=up");
        // a stage that is not installed: the others
        fs::remove_dir_all(root.join("upcoming")).unwrap();
        assert_eq!(rows("upcoming+current"), "a=cur b=cur");
        let _ = fs::remove_dir_all(&root);
    }
}
