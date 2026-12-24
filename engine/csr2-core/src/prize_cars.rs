//! Cars the game gives as High Stakes prizes, which it shows as super rare (purple stars) although
//! their CarPricing entry says `SuperRare: false` (2026-11-28).
//!
//! The game's `CarGarageInstance.IsSuperRare` is true for `CarInfo.IsSuperRareCar` (the pricing
//! flag), for a car that reached super rarity, and for a car whose `eCarSource` is High_Stakes,
//! IAPSpecial or Prize (`eCarSourceExtension.IsSuperRare`; not for Tuner Stars cars).
//! `BoostNitrous.AwardBossCar` gives the prize of a crew-boss race and of an Elite Crew Battle
//! high-stakes race with source High_Stakes.  Those cars are, in the metadata:
//!
//! * `CareerRaceEvents`: the opponent car of each tier's `WinACarEvent` (the crew bosses);
//! * `ECBConfig`: every chapter's `HSCECBCars` (their crate versions are separate `…Recycled`
//!   cars, in `GachaECBCars`).
//!
//! Both blocks are optional downloads (`game_assets::OPTIONAL_META_FILES`); without them the list
//! of the 6.8.0 metadata (`data/prize_cars/6.8.0/prize_cars.json`) is used; 6.9.0 and 6.9.1 name
//! the same 20 cars.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const BUILTIN: &str = include_str!("../data/prize_cars/6.8.0/prize_cars.json");

/// The blocks the list is read from.
pub const BLOCKS: [&str; 2] = ["CareerRaceEvents", "ECBConfig"];

/// Crew-boss prizes and ECB high-stakes cars of the two blocks (either may be missing).
pub fn from_blocks(career: Option<&Value>, ecb: Option<&Value>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(tiers) = career.and_then(Value::as_object) {
        for (tier, events) in tiers {
            if !tier.starts_with("Tier") {
                continue;
            }
            if let Some(car) = events["WinACarEvent"]["OpponentSetup"]["AICar"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                out.insert(car.to_string());
            }
        }
    }
    for chapter in ecb
        .and_then(|e| e["ChapterSettings"].as_array())
        .into_iter()
        .flatten()
    {
        for car in chapter["HSCECBCars"].as_array().into_iter().flatten() {
            if let Some(c) = car.as_str().filter(|s| !s.is_empty()) {
                out.insert(c.to_string());
            }
        }
    }
    out
}

fn builtin() -> BTreeSet<String> {
    let v: Value = serde_json::from_str(BUILTIN).unwrap_or(Value::Null);
    ["crew_boss_prizes", "ecb_high_stakes"]
        .iter()
        .flat_map(|k| v[*k].as_array().cloned().unwrap_or_default())
        .filter_map(|c| c.as_str().map(str::to_string))
        .collect()
}

fn block_file(meta_dir: &Path, name: &str) -> Option<PathBuf> {
    [meta_dir.join("current"), meta_dir.to_path_buf()]
        .into_iter()
        .map(|d| d.join(format!("{name}.meta")))
        .find(|p| p.is_file())
}

type Stamp = Vec<(PathBuf, Option<SystemTime>)>;
static CACHE: Mutex<Option<(Stamp, BTreeSet<String>)>> = Mutex::new(None);

/// The prize cars for the metadata directory: from the downloaded blocks when both are there
/// (cached until either file changes), else the built-in 6.8.0 list.
pub fn load(meta_dir: Option<&Path>) -> BTreeSet<String> {
    let files: Option<Vec<PathBuf>> =
        meta_dir.and_then(|d| BLOCKS.iter().map(|b| block_file(d, b)).collect());
    let Some(files) = files else {
        return builtin();
    };
    let stamp: Stamp = files
        .iter()
        .map(|p| {
            let t = std::fs::metadata(p).and_then(|m| m.modified()).ok();
            (p.clone(), t)
        })
        .collect();
    let mut cache = CACHE.lock().unwrap();
    if let Some((s, set)) = cache.as_ref()
        && *s == stamp
    {
        return set.clone();
    }
    let read = |i: usize| {
        crate::metadata::read(&files[i])
            .ok()
            .map(|v| v.get(BLOCKS[i]).cloned().unwrap_or(v))
    };
    let (career, ecb) = (read(0), read(1));
    let set = if career.is_some() && ecb.is_some() {
        let s = from_blocks(career.as_ref(), ecb.as_ref());
        if s.is_empty() { builtin() } else { s }
    } else {
        builtin()
    };
    *cache = Some((stamp, set.clone()));
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builtin_list_has_the_crew_bosses_and_ecb_cars() {
        let b = builtin();
        for car in [
            "Toyota_86Boss_2014",
            "MercedesBenz_CLA45AMGShootingBrakeBoss_2015",
            "Ford_MustangGTPremiumBoss_2015",
            "Jaguar_Project7Boss_2016",
            "Koenigsegg_AgeraR_2013",
            "Nissan_GTRNismoCrew_2017",
        ] {
            assert!(b.contains(car), "{car}");
        }
        // the crate copy of an ECB car is not a prize
        assert!(!b.contains("Nissan_GTRNismoCrewRecycled_2017"));
        assert_eq!(b.len(), 20);
    }

    #[test]
    fn blocks_give_win_a_car_opponents_and_hsc_cars() {
        let career = json!({
            "Tier1": {"WinACarEvent": {"OpponentSetup": {"AICar": "A_Boss_2014"}},
                      "CrewBattleEventsDefault": {"RaceEventGroups": []}},
            "Tier2": {"WinACarEvent": {"OpponentSetup": {"AICar": ""}}},
            "SomethingElse": {"WinACarEvent": {"OpponentSetup": {"AICar": "X_2000"}}}
        });
        let ecb = json!({"ChapterSettings": [
            {"HSCECBCars": ["B_Crew_2017"], "GachaECBCars": ["B_CrewRecycled_2017"]}
        ]});
        let s = from_blocks(Some(&career), Some(&ecb));
        assert_eq!(
            s.into_iter().collect::<Vec<_>>(),
            ["A_Boss_2014", "B_Crew_2017"]
        );
    }

    #[test]
    fn missing_blocks_fall_back_to_builtin() {
        let dir = std::env::temp_dir().join(format!("prize-cars-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load(Some(&dir)), builtin());
        assert_eq!(load(None), builtin());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
