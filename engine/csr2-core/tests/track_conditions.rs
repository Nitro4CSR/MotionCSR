//! Track conditions (6.8.0): exact replays on the bundled data.  One test function, since the
//! condition is process-wide kernel state (`kernel::set_weather`).
use csr2_core::car_repository::CarDataRepository;
use csr2_core::optimizer_request::simulate;
use serde_json::json;

fn repo() -> CarDataRepository {
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("data");
    CarDataRepository::new(data.join("out"), data.join("metadata")).unwrap()
}

#[test]
fn rain_replays_and_dry_is_unchanged() {
    let repo = repo();
    let mut q = json!({
        "fps": 60,
        "car": "Lamborghini_HuracanLP6104_2014", "goal": "half_mile",
        "acquisition": "gacha", "ec_level": 50, "restoration": "restored",
        "stages": {"ENGINE":5,"TURBO":5,"INTAKE":5,"NITROUS":5,"BODY":5,"TYRES":5,"TRANSMISSION":5},
        "tune": [3.3399999141693115, 0.9700000286102295, 0.23999999463558197],
        "launch": [0, 49, 1],
        "shift_frames": [47, 72, 102, 143, 213, 350], "nitrous_frame": 53
    });
    let dry = simulate(&repo, &q).unwrap();
    assert!(dry["setup"].get("track_condition").is_none());
    // the optimizer's rain:rain_3 result (lanes and scalar kernels agree, 2026-10-14)
    q["track_condition"] = json!("rain:rain_3");
    let rain = simulate(&repo, &q).unwrap();
    assert_eq!(rain["value"].as_f64().unwrap(), 9.136054039001465);
    assert_eq!(rain["report"]["replay_ok"], true);
    assert!(rain["value"].as_f64().unwrap() > dry["value"].as_f64().unwrap());
    // dry again: the condition does not leak into the next race
    q.as_object_mut().unwrap().remove("track_condition");
    assert_eq!(simulate(&repo, &q).unwrap()["value"], dry["value"]);
    // an id without intensity is not a condition the game applies
    q["track_condition"] = json!("rain");
    assert!(simulate(&repo, &q).is_err());
}
