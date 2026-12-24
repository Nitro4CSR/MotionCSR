//! The game's "new cars" lists (2026-12-23): the metadata block `NewCarsInThisAppVersionList`
//! (`{"CarDBKeys": [...]}`, read by the game's `NewCarsInThisAppVersionConfig`) names the cars that
//! are new in a game version.  Every game-data stage has its own; the car picker's "New cars" filter
//! uses those of the selected stages together, and tags each car with the versions that list it.
//!
//! The service can answer an older version with a newer list (6.9.0 and 6.9.2 both return the 19 cars
//! that came with 6.9.0's OTA_1), so a car can be in several lists: the oldest is the version that
//! brought it.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub const BLOCK: &str = "NewCarsInThisAppVersionList";

/// The version a stage stands for, as players name it: an OTA is its base release and number
/// (`6_9_0_Release_OTA_1`, release 6.9.81 -> "6.9.0 OTA1"), anything else the release itself.
pub fn version_label(release: &str, branch: Option<&str>) -> String {
    if let Some((x, y, z, ota)) = branch.and_then(crate::game_assets::branch_key)
        && ota > 0
    {
        return format!("{x}.{y}.{z} OTA{ota}");
    }
    // no branch known: X.Y.8N is OTA N of the X.Y release
    let n: Vec<u32> = release.split('.').map_while(|p| p.parse().ok()).collect();
    match n[..] {
        [x, y, z] if z > crate::game_assets::OTA_PATCH => {
            format!("{x}.{y}.0 OTA{}", z - crate::game_assets::OTA_PATCH)
        }
        _ => release.to_string(),
    }
}

/// The installed stages, newest first, with their version labels.
pub fn stage_labels(meta: &Path) -> Vec<(&'static str, String)> {
    let v = crate::metadata::versions(meta).unwrap_or(Value::Null);
    crate::metadata::installed_stages(meta)
        .into_iter()
        .map(|(s, r)| {
            let label = version_label(&r, v["stages"][s]["branch"].as_str());
            (s, label)
        })
        .collect()
}

/// The lists of the selected stages.
#[derive(Debug, Default, PartialEq)]
pub struct NewCars {
    /// The versions whose list is installed, newest first (none before the first update with it).
    pub versions: Vec<String>,
    /// Car -> the versions that list it, newest first.
    pub cars: BTreeMap<String, Vec<String>>,
}

pub fn load(meta: &Path) -> NewCars {
    let mode = crate::metadata::data_mode(meta);
    let mut out = NewCars::default();
    for (stage, label) in stage_labels(meta) {
        if !mode.has(stage) {
            continue;
        }
        let dir = if stage == "current" {
            crate::metadata::current_dir(meta)
        } else {
            meta.join(stage)
        };
        let Ok(v) = crate::metadata::read(&dir.join(format!("{BLOCK}.meta"))) else {
            continue;
        };
        let Some(keys) = v[BLOCK]["CarDBKeys"].as_array() else {
            continue;
        };
        for car in keys.iter().filter_map(Value::as_str) {
            let list = out.cars.entry(car.to_string()).or_default();
            if !list.contains(&label) {
                list.push(label.clone());
            }
        }
        if !out.versions.contains(&label) {
            out.versions.push(label);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ota_releases_are_named_after_their_base() {
        assert_eq!(
            version_label("6.9.81", Some("6_9_0_Release_OTA_1")),
            "6.9.0 OTA1"
        );
        assert_eq!(version_label("6.9.82", None), "6.9.0 OTA2");
        assert_eq!(
            version_label("6.9.81", Some("6_9_2_Release_OTA_1")),
            "6.9.2 OTA1"
        );
        assert_eq!(version_label("6.9.2", Some("6_9_2_Release")), "6.9.2");
        assert_eq!(version_label("6.10.0", Some("")), "6.10.0");
    }

    #[test]
    fn lists_follow_the_selected_stages() {
        let root = std::env::temp_dir().join(format!("mcsr-newcars-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (stage, cars) in [
            ("upcoming", json!(["C"])),
            ("current", json!(["A", "B"])),
            ("fallback", json!(["A", "Z"])),
        ] {
            std::fs::create_dir_all(root.join(stage)).unwrap();
            std::fs::write(
                root.join(stage).join(format!("{BLOCK}.meta")),
                json!({BLOCK: {"CarDBKeys": cars}}).to_string(),
            )
            .unwrap();
        }
        let tracker = json!({"stages": {
            "upcoming": {"release": "6.9.3", "branch": "6_9_3_Release"},
            "current": {"release": "6.9.2", "branch": "6_9_2_Release"},
            "fallback": {"release": "6.9.81", "branch": "6_9_0_Release_OTA_1"}
        }});
        std::fs::write(root.join(crate::metadata::TRACKER), tracker.to_string()).unwrap();
        let with = |m: &str| {
            crate::metadata::set_data_mode(&root, crate::metadata::DataMode::parse(m).unwrap())
                .unwrap();
            load(&root)
        };
        let all = with("upcoming+current+fallback");
        assert_eq!(all.versions, ["6.9.3", "6.9.2", "6.9.0 OTA1"]);
        assert_eq!(all.cars.keys().collect::<Vec<_>>(), ["A", "B", "C", "Z"]);
        assert_eq!(all.cars["A"], ["6.9.2", "6.9.0 OTA1"]);
        assert_eq!(all.cars["C"], ["6.9.3"]);
        let cur = with("current");
        assert_eq!(cur.cars.keys().collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!(cur.cars["A"], ["6.9.2"]);
        // a stage without the block (installed before it was downloaded)
        std::fs::remove_file(root.join("current").join(format!("{BLOCK}.meta"))).unwrap();
        assert_eq!(with("current"), NewCars::default());
        let _ = std::fs::remove_dir_all(&root);
    }
}
