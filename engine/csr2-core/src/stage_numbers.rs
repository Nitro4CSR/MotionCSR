//! Stage numbers of the external interface (2026-11-05).
//!
//! Requests and results count upgrades: `0` = Stock, `1` = S1 … `6` = S6, the number of upgrade
//! stages fitted.  Fusion slots name their stage the same way: `["ENGINE", 1, 0]` is the first
//! fusion slot of Engine S1 (Stock has no fusion slots).  The optimizer itself keeps its
//! zero-based stages (`-1` = Stock, `0` = S1 … `5` = S6); `csr2-optimize` converts every request
//! on the way in ([`request_in`]) and every answer on the way out ([`result_out`],
//! [`car_info_out`]), so the search, its caches and its results are unchanged.

use serde_json::Value;

/// Highest external stage (S6).
pub const MAX_STAGE: i64 = 6;
/// Stage-valued request maps: `{CATEGORY: stage}`.
const STAGE_MAPS: [&str; 3] = ["stages", "stage_caps", "stage_mins"];
/// Fusion-slot lists: `[[CATEGORY, stage, slot], ...]`.
const SLOT_LISTS: [&str; 3] = ["fusion_required", "fusion_forbidden", "fusions"];

/// A whole number given as a JSON integer or an integral float.
fn whole(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
}

/// External request -> internal request.  Stage values must lie in 0..=6 and fusion stages in
/// 1..=6; values of another JSON type are left as they are for the request parser to reject.
pub fn request_in(request: &Value) -> Result<Value, String> {
    let mut r = request.clone();
    let Some(obj) = r.as_object_mut() else {
        return Ok(r);
    };
    for key in STAGE_MAPS {
        let Some(map) = obj.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        for (cat, v) in map.iter_mut() {
            let Some(n) = whole(v) else { continue };
            if !(0..=MAX_STAGE).contains(&n) {
                return Err(format!(
                    "{key}[{cat}] must be 0 (Stock) to {MAX_STAGE} (S{MAX_STAGE}), got {n}"
                ));
            }
            *v = Value::from(n - 1);
        }
    }
    for key in SLOT_LISTS {
        let Some(list) = obj.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for entry in list.iter_mut() {
            let Some(stage) = entry.as_array_mut().and_then(|a| a.get_mut(1)) else {
                continue;
            };
            let Some(n) = whole(stage) else { continue };
            if !(1..=MAX_STAGE).contains(&n) {
                return Err(format!(
                    "{key}: fusion slot stage must be 1 (S1) to {MAX_STAGE} (S{MAX_STAGE}), got {n}"
                ));
            }
            *stage = Value::from(n - 1);
        }
    }
    Ok(r)
}

fn shift_map(v: Option<&mut Value>) {
    if let Some(map) = v.and_then(Value::as_object_mut) {
        for x in map.values_mut() {
            if let Some(n) = x.as_i64() {
                *x = Value::from(n + 1);
            }
        }
    }
}

fn shift_slots(v: Option<&mut Value>) {
    if let Some(list) = v.and_then(Value::as_array_mut) {
        for entry in list.iter_mut() {
            if let Some(s) = entry.as_array_mut().and_then(|a| a.get_mut(1))
                && let Some(n) = s.as_i64()
            {
                *s = Value::from(n + 1);
            }
        }
    }
}

/// Internal request (or request-shaped object) -> external, in place.
fn request_out(v: &mut Value) {
    let Some(obj) = v.as_object_mut() else { return };
    for key in STAGE_MAPS {
        shift_map(obj.get_mut(key));
    }
    for key in SLOT_LISTS {
        shift_slots(obj.get_mut(key));
    }
}

/// An optimizer result, `--simulate` answer or progress update -> external numbering, in place:
/// `stages`, the `[CATEGORY, stage, fused]` rows of `fusion_prefix`, and the replayable `setup`.
pub fn result_out(v: &mut Value) {
    let Some(obj) = v.as_object_mut() else { return };
    shift_map(obj.get_mut("stages"));
    if obj.get("fusion_prefix").is_some_and(Value::is_array) {
        shift_slots(obj.get_mut("fusion_prefix"));
    }
    if let Some(setup) = obj.get_mut("setup") {
        request_out(setup);
    }
}

/// A `--car-info` answer -> external numbering, in place: each category's legal `stages`, its
/// `fusion_slots[].stage`, and the tuning axes' `unlock_stage`.
pub fn car_info_out(v: &mut Value) {
    let Some(obj) = v.as_object_mut() else { return };
    for cat in obj
        .get_mut("categories")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(list) = cat.get_mut("stages").and_then(Value::as_array_mut) {
            for s in list.iter_mut() {
                if let Some(n) = s.as_i64() {
                    *s = Value::from(n + 1);
                }
            }
        }
        for slot in cat
            .get_mut("fusion_slots")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(s) = slot.get_mut("stage")
                && let Some(n) = s.as_i64()
            {
                *s = Value::from(n + 1);
            }
        }
    }
    for t in obj
        .get_mut("tuning")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(s) = t.get_mut("unlock_stage")
            && let Some(n) = s.as_i64()
        {
            *s = Value::from(n + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requests_shift_down_and_results_back_up() {
        let ext = json!({
            "car": "X", "goal": "quarter_mile",
            "stages": {"ENGINE": 0, "TURBO": 6, "BODY": 3.0},
            "stage_caps": {"ENGINE": 5, "TURBO": null},
            "stage_mins": {"NITROUS": 1},
            "fusion_required": [["NITROUS", 1, 0]],
            "fusion_forbidden": [["ENGINE", 6, 2]],
            "fusions": [["TYRES", 4, 1]],
            "fusion_prefix": {"ENGINE": [3, 2]}
        });
        let int = request_in(&ext).unwrap();
        assert_eq!(int["stages"], json!({"ENGINE": -1, "TURBO": 5, "BODY": 2}));
        assert_eq!(int["stage_caps"], json!({"ENGINE": 4, "TURBO": null}));
        assert_eq!(int["stage_mins"], json!({"NITROUS": 0}));
        assert_eq!(int["fusion_required"], json!([["NITROUS", 0, 0]]));
        assert_eq!(int["fusion_forbidden"], json!([["ENGINE", 5, 2]]));
        assert_eq!(int["fusions"], json!([["TYRES", 3, 1]]));
        // per-stage lists carry no stage number
        assert_eq!(int["fusion_prefix"], ext["fusion_prefix"]);

        let mut res = json!({"stages": int["stages"], "fusion_prefix": [["ENGINE", 0, 3]],
                             "setup": {"stages": int["stages"], "fusions": int["fusions"]}});
        result_out(&mut res);
        assert_eq!(res["stages"], json!({"ENGINE": 0, "TURBO": 6, "BODY": 3}));
        assert_eq!(res["fusion_prefix"], json!([["ENGINE", 1, 3]]));
        assert_eq!(res["setup"]["fusions"], ext["fusions"]);
    }

    #[test]
    fn out_of_range_stages_are_rejected() {
        for bad in [
            json!({"stages": {"ENGINE": -1}}),
            json!({"stage_caps": {"ENGINE": 7}}),
            json!({"fusion_required": [["ENGINE", 0, 0]]}),
            json!({"fusions": [["ENGINE", 7, 0]]}),
        ] {
            assert!(request_in(&bad).is_err(), "{bad}");
        }
        // other types are left to the request parser
        assert_eq!(
            request_in(&json!({"stages": {"ENGINE": "S1"}})).unwrap()["stages"]["ENGINE"],
            "S1"
        );
    }

    #[test]
    fn car_info_counts_upgrades() {
        let mut v = json!({
            "categories": [{"name": "ENGINE", "stages": [-1, 0, 5],
                            "fusion_slots": [{"stage": 0, "grades": [1]}]}],
            "tuning": [{"unlock_stage": 3}, {"unlock_stage": null}]
        });
        car_info_out(&mut v);
        assert_eq!(v["categories"][0]["stages"], json!([0, 1, 6]));
        assert_eq!(v["categories"][0]["fusion_slots"][0]["stage"], 1);
        assert_eq!(v["tuning"][0]["unlock_stage"], 4);
        assert!(v["tuning"][1]["unlock_stage"].is_null());
    }
}
