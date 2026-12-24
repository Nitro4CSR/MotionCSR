//! Milestone schemes of event cars (2026-12-08).
//!
//! Since 6.9.0 the game ships the milestone scheme of an event car with the event's metadata
//! (`"CarMilestoneData": {"Schemes": [...]}` in, for example, `LEGENDSV4` and
//! `LEGENDSV4_NISSAN_SKYLINE2000GTRLPCLASSIC_1972`) and merges it into its milestone table.  The
//! `CarMilestoneData` block of the metadata service lacks those schemes, so the `SchemeID` of
//! the cars' `CarPricing` rows did not resolve: the Legends Forever cars
//! (Chevrolet_CorvetteC2StingrayLPClassic_1965, Nissan_SKYLINE2000GTRLPClassic_1972,
//! Dodge_ChargerRTLP_1969) had no milestone data.
//!
//! [`merge`] adds the event schemes of the game release
//! (`data/milestone_schemes/<version>/event_schemes.json`, extracted from the APK with
//! `tools/re/event_milestone_schemes.py`) to a `CarMilestoneData` root.  The block stays
//! authoritative: an event scheme is added only when the block has no scheme of that id.

use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

const BUILTIN: &str = include_str!("../data/milestone_schemes/6.9.0/event_schemes.json");

fn builtin() -> &'static [Value] {
    static SCHEMES: OnceLock<Vec<Value>> = OnceLock::new();
    SCHEMES.get_or_init(|| {
        serde_json::from_str::<Value>(BUILTIN)
            .ok()
            .and_then(|v| v.get("Schemes").and_then(Value::as_array).cloned())
            .unwrap_or_default()
    })
}

/// Append the event schemes that `root` (the object under the `CarMilestoneData` key) lacks.
/// Returns the ids added.
pub fn merge(root: &mut Value) -> Vec<String> {
    merge_from(root, builtin())
}

fn merge_from(root: &mut Value, extra: &[Value]) -> Vec<String> {
    let Some(obj) = root.as_object_mut() else {
        return Vec::new();
    };
    let schemes = obj
        .entry("Schemes")
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(list) = schemes.as_array_mut() else {
        return Vec::new();
    };
    let mut have: HashSet<String> = list
        .iter()
        .filter_map(|s| {
            s.get("SchemeID")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let mut added = Vec::new();
    for s in extra {
        let Some(id) = s.get("SchemeID").and_then(Value::as_str) else {
            continue;
        };
        if have.insert(id.to_string()) {
            list.push(s.clone());
            added.push(id.to_string());
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builtin_has_the_legends_forever_schemes() {
        let ids: Vec<&str> = builtin()
            .iter()
            .filter_map(|s| s["SchemeID"].as_str())
            .collect();
        for id in [
            "LegendsForever_Chevrolet_CorvetteC2StingrayLPClassic_1965",
            "LegendsForever_Nissan_SKYLINE2000GTRLPClassic_1972",
            "LegendsForever_Dodge_ChargerRTLP_1969",
        ] {
            assert!(ids.contains(&id), "{id}");
        }
        // every scheme is a full level-contiguous ladder with rewards
        for s in builtin() {
            let ms = s["Milestones"].as_array().unwrap();
            assert!(!ms.is_empty());
            for (i, m) in ms.iter().enumerate() {
                assert_eq!(m["Level"].as_i64(), Some(i as i64 + 1), "{}", s["SchemeID"]);
            }
        }
    }

    #[test]
    fn block_wins_and_missing_schemes_are_added() {
        let mut root = json!({"Schemes": [
            {"SchemeID": "A", "Milestones": [{"Level": 1, "Mark": "block"}]}
        ]});
        let extra = vec![
            json!({"SchemeID": "A", "Milestones": [{"Level": 1, "Mark": "event"}]}),
            json!({"SchemeID": "B", "Milestones": []}),
            json!({"SchemeID": "B", "Milestones": [{"Level": 1}]}),
        ];
        assert_eq!(merge_from(&mut root, &extra), ["B"]);
        let list = root["Schemes"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["Milestones"][0]["Mark"], "block");
        assert_eq!(list[1]["SchemeID"], "B");
        // no Schemes array yet
        let mut empty = json!({});
        assert_eq!(merge_from(&mut empty, &extra), ["A", "B"]);
    }
}
