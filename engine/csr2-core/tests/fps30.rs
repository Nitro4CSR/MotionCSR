//! 30 FPS input grid (2026-10-30), end to end.
//!
//! The input grid belongs to each search (`kernel::car_grid`), but the launch mode is still
//! process-wide request state (`kernel::set_manual_launch`), so these checks live in their own
//! test binary (own process) and run in one test function, one after the other.

use csr2_core::car_repository::CarDataRepository;
use csr2_core::kernel;
use csr2_core::optimizer_request::{
    CASUAL_INPUT_PHASE, optimize_request, parse_race_type, race_input_phases, simulate,
};
use csr2_core::prerace::{grid_program, launch_frames, launch_program_error};
use csr2_core::sweep::Mode;
use serde_json::json;

fn bundled_repo() -> CarDataRepository {
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("data");
    CarDataRepository::new(data.join("out"), data.join("metadata")).unwrap()
}

/// Launch programs: every throttle change an odd (phase 1) or even (phase 0) number of frames
/// before green; a first press in the limiter cycle may move by a whole odd cycle.
fn launch_program_rules() {
    let start = 40; // limiter cycle start of a made-up car
    // changes 35 and 5 frames before green, the first press 75
    assert_eq!(launch_program_error(&[0, 30, 5], start, Some(1)), None);
    assert!(launch_program_error(&[0, 30, 4], start, Some(1)).is_some());
    assert!(launch_program_error(&[0, 31, 5], start, Some(1)).is_some());
    assert!(launch_program_error(&[0, 30, 5], start, Some(0)).is_some());
    assert_eq!(launch_program_error(&[0, 30, 4], start, Some(0)), None);
    // held from the first press to green: only the first press counts
    assert_eq!(launch_program_error(&[2, 0, 0], start, Some(0)), None);
    assert!(launch_program_error(&[1, 0, 0], start, Some(0)).is_some());

    // the enumeration's fix: one whole cycle earlier when the cycle is odd
    let mut p = [1, 30, 4];
    assert!(grid_program(&mut p, start, 3, 0, Some(0)));
    assert_eq!(p, [4, 30, 4]);
    let mut p = [1, 30, 4];
    assert!(!grid_program(&mut p, start, 2, 0, Some(0)));
    // from idle (phase < 0) the first press cannot move
    let mut p = [-3, 30, 4];
    assert!(!grid_program(&mut p, start, 3, 0, Some(0)));
    // a manual launch after green with the countdown ending released needs a press on green,
    // which is on the grid only with phase 0
    let mut p = [0, 30, 4, 6, 0];
    assert!(grid_program(&mut p, start, 1, 2, Some(0)));
    let mut p = [0, 30, 4, 5, 0]; // changes 39, 9 and 5 frames before green
    assert!(!grid_program(&mut p, start, 1, 1, Some(1)));
    assert!(grid_program(&mut p, start, 1, 0, Some(1)));

    // launch frames: phase 1 keeps 0 and 1, phase 0 lets the clutch in on frame 2
    assert_eq!(launch_frames(true, Some(1)), &[0, 1]);
    assert_eq!(launch_frames(false, Some(1)), &[0]);
    assert_eq!(launch_frames(true, Some(0)), &[-1, 2]); // let in on -2 (first gear on green) or 2
    assert_eq!(launch_frames(false, Some(0)), &[0]);
    kernel::set_manual_launch(true);
    assert!(launch_program_error(&[1000, 30, 4], start, Some(0)).is_some());
    assert_eq!(launch_program_error(&[2000, 30, 4], start, Some(0)), None);
    assert_eq!(launch_program_error(&[-1000, 30, 4], start, Some(0)), None);
    assert_eq!(launch_frames(true, None), &[0, 1]);
    assert_eq!(launch_program_error(&[0, 31, 4], start, None), None);
    assert!(launch_program_error(&[2000, 30, 4], start, None).is_some());
    assert!(launch_program_error(&[-1000, 30, 4], start, None).is_some());
    kernel::set_manual_launch(false);
}

/// Race type (2026-10-31): casual races get input phase 1 only, competitive ones both; the
/// default follows the launch mode.
fn race_type_rules(repo: &CarDataRepository) {
    assert_eq!(parse_race_type(None, false), Ok(false));
    assert_eq!(parse_race_type(None, true), Ok(true));
    assert_eq!(parse_race_type(Some(&json!("casual")), true), Ok(false));
    assert_eq!(
        parse_race_type(Some(&json!("competitive")), false),
        Ok(true)
    );
    assert!(parse_race_type(Some(&json!("ranked")), false).is_err());
    assert_eq!(race_input_phases(false), &[CASUAL_INPUT_PHASE]);
    assert_eq!(race_input_phases(true), &[1, 0]);
    // a casual request solves phase 1 alone; the race type is echoed
    let request = json!({
        "car": "BMW_M3E46GTR_2005", "goal": "quarter_mile", "acquisition": "gacha",
        "stages": {"ENGINE":4,"TURBO":4,"INTAKE":4,"NITROUS":4,"BODY":4,"TYRES":4,"TRANSMISSION":4}
    });
    let out = optimize_request(repo, &request, 2, Mode::Lanes).unwrap();
    assert_eq!(out["race_type"], "casual");
    assert_eq!(out["input_phase"], CASUAL_INPUT_PHASE);
    assert_eq!(out["other_input_phases"], json!([]));
    let mut bad = request.clone();
    bad["race_type"] = json!(1);
    assert!(optimize_request(repo, &bad, 2, Mode::Lanes).is_err());
}

/// The optimizer at 30 FPS delivers the better phase of a competitive race, every input on that
/// phase's grid, and Tweakers Paradise replays it bit for bit.
fn optimizer_result_replays(repo: &CarDataRepository) {
    let request = json!({
        "car": "BMW_M3E46GTR_2005", "goal": "quarter_mile", "acquisition": "gacha",
        "race_type": "competitive",
        "stages": {"ENGINE":4,"TURBO":4,"INTAKE":4,"NITROUS":4,"BODY":4,"TYRES":4,"TRANSMISSION":4}
    });
    let out = optimize_request(repo, &request, 2, Mode::Lanes).unwrap();
    assert_eq!(out["fps"], 30);
    assert_eq!(out["race_type"], "competitive");
    let phase = out["input_phase"].as_i64().unwrap() as i32;
    let value = out["value"].as_f64().unwrap();
    let others = out["other_input_phases"].as_array().unwrap();
    assert_eq!(others.len(), 1);
    assert_eq!(others[0]["input_phase"].as_i64().unwrap() as i32, 1 - phase);
    assert!(others[0]["value"].as_f64().unwrap() >= value);
    let controls: Vec<Option<i32>> = out["controls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().map(|f| f as i32))
        .collect();
    let (shifts, nos) = controls.split_at(controls.len() - 1);
    for f in shifts.iter().chain(nos).flatten() {
        assert!(
            kernel::on_grid(Some(phase), *f),
            "input {f} off phase {phase}"
        );
    }

    let mut shift_frames: Vec<i32> = shifts.iter().map(|f| f.unwrap() - 1).collect();
    shift_frames.sort_unstable();
    let replay = simulate(
        repo,
        &json!({
            "car": "BMW_M3E46GTR_2005", "goal": "quarter_mile", "acquisition": "gacha",
            "fps": 30, "input_phase": phase, "stages": out["stages"], "tune": out["tune"],
            "launch": out["launch"], "shift_frames": shift_frames,
            "nitrous_frame": nos[0].map(|f| f - 1),
        }),
    )
    .unwrap();
    assert_eq!(replay["value"].as_f64().unwrap().to_bits(), value.to_bits());
    assert_eq!(replay["report"]["fps"], 30);
    assert_eq!(replay["setup"]["input_phase"], phase);

    // the same inputs on the other phase's grid are not accepted as they are
    let mut other = replay["setup"].clone();
    other["input_phase"] = json!(1 - phase);
    assert!(simulate(repo, &other).unwrap_err().contains("30 FPS"));
}

/// Tweakers Paradise at 30 FPS: the dyno start lies on the grid; an off-grid shift is refused,
/// or moved to the next rendered frame when clamping.
fn tweakers_grid(repo: &CarDataRepository) {
    for phase in [1, 0] {
        let base = simulate(
            repo,
            &json!({"car":"Koenigsegg_CC850_2023","goal":"half_mile","fps":30,"input_phase":phase}),
        )
        .unwrap();
        assert!(base["value"].as_f64().unwrap().is_finite());
        let limits = &base["shift_limits"];
        assert_eq!(limits["input_step"], 2);
        assert_eq!(limits["shift_gap"].as_i64().unwrap() % 2, 0);
        let first = limits["first_shift_min"].as_i64().unwrap();
        // an input frame acts on the next physics frame
        assert!(kernel::on_grid(Some(phase), first as i32 + 1));
        for s in base["report"]["shifts"].as_array().unwrap() {
            assert!(kernel::on_grid(
                Some(phase),
                s["frame"].as_i64().unwrap() as i32
            ));
        }
        let mut q = base["setup"].clone();
        let mut gears: Vec<i64> = q["gear_frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_i64().unwrap())
            .collect();
        gears[0] = first + 1; // off the grid
        q["gear_frames"] = json!(gears);
        assert!(simulate(repo, &q).unwrap_err().contains("30 FPS"));
        q["clamp_gear_frames"] = json!(true);
        let r = simulate(repo, &q).unwrap();
        assert_eq!(r["setup"]["gear_frames"][0].as_i64().unwrap(), first + 2);
        assert_eq!(r["shift_frames_adjusted"], true);
    }
}

/// Manual launch at phase 0: the early let-in (clutch in on -2, first gear on green) is offered and
/// replayed with the clutch held in before green.
fn manual_early_let_in(repo: &CarDataRepository) {
    let q = json!({"car":"Koenigsegg_CC850_2023","goal":"half_mile","fps":30,"input_phase":0,
                   "launch_mode":"manual"});
    let base = simulate(repo, &q).unwrap();
    let early = base["reachable_launches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| kernel::split_launch(l["program"][0].as_i64().unwrap()).0 == -1)
        .expect("phase 0 offers the early let-in")
        .clone();
    let mut q = base["setup"].clone();
    q["launch"] = early["program"].clone();
    let r = simulate(repo, &q).unwrap();
    let launch = &r["report"]["launch"];
    assert_eq!(launch["clutch_let_in_frame"], -2);
    assert_eq!(launch["launch_input_frame"], -5);
    assert_eq!(launch["first_gear_frame"], 0);
    assert_eq!(launch["launch_boost"], false);
    assert_eq!(r["report"]["replay_ok"], true);
    // the same program let in on -1 is not on phase 0's grid
    let mut q1 = q.clone();
    let code = q["launch"][0].as_i64().unwrap() + 1000;
    q1["launch"][0] = json!(code);
    assert!(simulate(repo, &q1).is_err());
    kernel::set_manual_launch(false);
}

#[test]
fn thirty_fps_input_grid() {
    // every control raced must lie on the grid (`kernel::grid_verify`); set before any read
    unsafe { std::env::set_var("CSR2_GRID_VERIFY", "1") };
    launch_program_rules();
    let repo = bundled_repo();
    tweakers_grid(&repo);
    manual_early_let_in(&repo);
    race_type_rules(&repo);
    optimizer_result_replays(&repo);
}
