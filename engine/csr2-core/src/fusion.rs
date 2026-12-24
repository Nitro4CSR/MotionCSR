//! Exact fusion-profile resolution for car-data construction.
//!
//! This is the bounded Rust port of `build_car.Builder.fusion_stage_effect_sequence`.
//! Source metadata is decoded by the caller for now; this module owns the runtime lookup
//! semantics, including profile-root traversal, per-slot unlock levels, substring/longest-first
//! car-key lookup, level fallback, slot order, and effect order.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

/// `FusionResolver::stage_effect_sequence`: per fitted stage (category code, stage index) its
/// effects (effect type, multiplier).
pub type StageEffects = Vec<(u8, usize, Vec<(String, f32)>)>;

pub const CATEGORY_COUNT: usize = 7;

#[inline]
pub fn category_code(name: &str) -> Option<u8> {
    match name {
        "Engine" | "ENGINE" => Some(0),
        "Turbo" | "TURBO" => Some(1),
        "Intake" | "INTAKE" => Some(2),
        "Nitrous" | "NITROUS" => Some(3),
        "Body" | "BODY" => Some(4),
        "Tires" | "Tyres" | "TYRES" => Some(5),
        "Transmission" | "TRANSMISSION" | "Gearbox" | "GEARBOX" => Some(6),
        _ => None,
    }
}

#[inline]
pub fn category_name(code: u8) -> &'static str {
    match code {
        0 => "ENGINE",
        1 => "TURBO",
        2 => "INTAKE",
        3 => "NITROUS",
        4 => "BODY",
        5 => "TYRES",
        6 => "TRANSMISSION",
        _ => "",
    }
}

#[derive(Clone, Debug)]
pub struct FusionProfilePart {
    pub category: u8,
    /// tier -> runtime fitted stage -> accepted slot grades
    pub tiers: Vec<Vec<Vec<i32>>>,
}

#[derive(Clone, Debug)]
pub struct FusionProfile {
    pub index: i32,
    pub upgrade_to: Option<i32>,
    pub parts: Vec<FusionProfilePart>,
}

#[derive(Clone, Debug)]
pub struct FusionPartData {
    pub car_key: String,
    pub category: u8,
    pub tier1: i32,
    pub grade: i32,
    pub profile_level: i32,
    /// Raw source effect slots 1..3, in source/application order.
    pub effects: Vec<(String, f32)>,
}

#[derive(Clone, Debug)]
struct FusionBucket {
    key: String,
    rows: Vec<FusionPartData>,
    exact: HashMap<(u8, i32, i32, i32), usize>,
    fallback: HashMap<(u8, i32, i32), usize>,
}

impl FusionBucket {
    fn new(key: String) -> Self {
        Self {
            key,
            rows: Vec::new(),
            exact: HashMap::new(),
            fallback: HashMap::new(),
        }
    }

    fn push(&mut self, row: FusionPartData) {
        let idx = self.rows.len();
        self.exact
            .entry((row.category, row.tier1, row.grade, row.profile_level))
            .or_insert(idx);
        self.fallback
            .entry((row.category, row.tier1, row.grade))
            .or_insert(idx);
        self.rows.push(row);
    }
}

#[derive(Debug)]
pub struct FusionResolver {
    profiles: HashMap<i32, FusionProfile>,
    profile_parent: HashMap<i32, i32>,
    /// Source first-seen car-key order. Stable length sorting must preserve this order on ties.
    buckets: Vec<FusionBucket>,
    /// Same semantic cache as Python Builder.fusion_lookup_keys: matching bucket indexes per CRDB.
    matching_cache: RwLock<HashMap<String, Vec<usize>>>,
    fallback_keys: HashSet<String>,
}

impl FusionResolver {
    pub fn new(profiles: Vec<FusionProfile>, parts: Vec<FusionPartData>) -> Self {
        let mut profile_map = HashMap::with_capacity(profiles.len());
        let mut profile_parent = HashMap::new();
        for profile in profiles {
            if let Some(next) = profile.upgrade_to
                && next >= 0
            {
                profile_parent.insert(next, profile.index);
            }
            profile_map.insert(profile.index, profile);
        }

        let mut buckets: Vec<FusionBucket> = Vec::new();
        let mut bucket_index: HashMap<String, usize> = HashMap::new();
        for row in parts {
            let key = row.car_key.clone();
            let idx = match bucket_index.get(&key).copied() {
                Some(idx) => idx,
                None => {
                    let idx = buckets.len();
                    buckets.push(FusionBucket::new(key.clone()));
                    bucket_index.insert(key, idx);
                    idx
                }
            };
            buckets[idx].push(row);
        }

        Self {
            profiles: profile_map,
            profile_parent,
            buckets,
            matching_cache: RwLock::new(HashMap::new()),
            fallback_keys: HashSet::new(),
        }
    }

    pub fn with_fallback_keys(mut self, keys: HashSet<String>) -> Self {
        self.fallback_keys = keys;
        self
    }

    /// Every fusion input of one car as deterministic text (result-cache data fingerprint): all
    /// profiles and profile links by index, and the car's matching part buckets in lookup order
    /// with their metadata-fallback flag and rows.
    pub fn car_inputs(&self, crdb: &str) -> String {
        let mut out = String::new();
        let mut idx: Vec<&i32> = self.profiles.keys().collect();
        idx.sort();
        for i in idx {
            out.push_str(&format!("profile {i} {:?}\n", self.profiles[i]));
        }
        let mut links: Vec<(&i32, &i32)> = self.profile_parent.iter().collect();
        links.sort();
        out.push_str(&format!("parents {links:?}\n"));
        for b in self.matching_bucket_indices(crdb) {
            let bucket = &self.buckets[b];
            out.push_str(&format!(
                "bucket {:?} fallback={} {:?}\n",
                bucket.key,
                self.fallback_keys.contains(&bucket.key),
                bucket.rows
            ));
        }
        out
    }

    /// Read-only profile lookup for the native build-domain/progression resolver.
    pub fn profile(&self, profile_index: i32) -> Option<&FusionProfile> {
        self.profiles.get(&profile_index)
    }

    /// Number of decoded fusion profiles (EliteProgression's `len(self.profiles)`).
    pub fn profile_count(&self) -> usize {
        self.profiles.len()
    }

    /// `Builder.fusion_slot_unlock_level`: profile hops from the root profile until the slot exists.
    pub fn fusion_slot_unlock_level(
        &self,
        current_profile_index: i32,
        category: u8,
        tier_idx: usize,
        stage_i: usize,
        slot_i: usize,
    ) -> Option<i32> {
        self.slot_unlock_level(current_profile_index, category, tier_idx, stage_i, slot_i)
    }

    fn root_profile(&self, profile_index: i32) -> i32 {
        let mut cur = profile_index;
        let mut seen = HashSet::new();
        while let Some(parent) = self.profile_parent.get(&cur).copied() {
            if !seen.insert(cur) {
                break;
            }
            cur = parent;
        }
        cur
    }

    fn slot_count(
        &self,
        profile_index: i32,
        category: u8,
        tier_idx: usize,
        stage_i: usize,
    ) -> usize {
        let Some(profile) = self.profiles.get(&profile_index) else {
            return 0;
        };
        let Some(part) = profile.parts.iter().find(|part| part.category == category) else {
            return 0;
        };
        let Some(stages) = part.tiers.get(tier_idx) else {
            return 0;
        };
        stages.get(stage_i).map_or(0, Vec::len)
    }

    fn slot_unlock_level(
        &self,
        current_profile_index: i32,
        category: u8,
        tier_idx: usize,
        stage_i: usize,
        slot_i: usize,
    ) -> Option<i32> {
        let mut cur = self.root_profile(current_profile_index);
        let mut level = 0i32;
        let mut seen = HashSet::new();
        while self.profiles.contains_key(&cur) && seen.insert(cur) {
            if slot_i < self.slot_count(cur, category, tier_idx, stage_i) {
                return Some(level);
            }
            let next = self.profiles.get(&cur).and_then(|p| p.upgrade_to)?;
            if next < 0 {
                return None;
            }
            cur = next;
            level += 1;
        }
        None
    }

    fn matching_bucket_indices(&self, crdb: &str) -> Vec<usize> {
        if let Some(hit) = self.matching_cache.read().unwrap().get(crdb).cloned() {
            return hit;
        }
        let mut matching: Vec<usize> = self
            .buckets
            .iter()
            .enumerate()
            .filter_map(|(idx, bucket)| crdb.contains(&bucket.key).then_some(idx))
            .collect();
        // Stable sort preserves source first-seen bucket order when key lengths tie, matching
        // Python's stable `sorted(..., key=len, reverse=True)` over the insertion-ordered dict.
        matching.sort_by_key(|&idx| {
            let key = &self.buckets[idx].key;
            (
                key.is_empty(),
                self.fallback_keys.contains(key),
                Reverse(key.len()),
            )
        });
        self.matching_cache
            .write()
            .unwrap()
            .insert(crdb.to_string(), matching.clone());
        matching
    }

    fn resolve_part_from(
        &self,
        matching: &[usize],
        tier1: i32,
        category: u8,
        grade: i32,
        profile_level: i32,
    ) -> Option<&FusionPartData> {
        for &bucket_idx in matching {
            let bucket = &self.buckets[bucket_idx];
            if let Some(idx) = bucket
                .exact
                .get(&(category, tier1, grade, profile_level))
                .copied()
            {
                return bucket.rows.get(idx);
            }
            if profile_level >= 1
                && let Some(idx) = bucket.fallback.get(&(category, tier1, grade)).copied()
            {
                return bucket.rows.get(idx);
            }
        }
        None
    }

    /// Ordered fusion effects keyed by `(category, zero-based upgrade stage)`.
    ///
    /// `stages_fitted` is indexed by the seven canonical category codes; `-1` means stock.
    /// `loadout=None` means historical max-fusion behavior. Otherwise missing/zero slot entries
    /// are empty, exactly like the saved-slot Python path.
    pub fn stage_effect_sequence(
        &self,
        crdb: &str,
        tier1: i32,
        profile_index: i32,
        stages_fitted: &[i32; CATEGORY_COUNT],
        loadout: Option<&HashMap<(u8, usize, usize), i32>>,
    ) -> StageEffects {
        let Some(profile) = self.profiles.get(&profile_index) else {
            return Vec::new();
        };
        if tier1 <= 0 {
            return Vec::new();
        }
        let tier_idx = (tier1 - 1) as usize;
        let matching = self.matching_bucket_indices(crdb);
        let mut out: StageEffects = Vec::new();

        for part in &profile.parts {
            let category = part.category;
            let Some(profile_stages) = part.tiers.get(tier_idx) else {
                continue;
            };
            let top = stages_fitted[category as usize];
            if top < 0 {
                continue;
            }
            for stage_i in 0..=(top as usize) {
                // AvailableUpgradeData is zero-based S1==0. Fusion profile Stages is runtime
                // fitted-level indexed with stock at 0, so source stage N reads profile N+1.
                let profile_stage_i = stage_i + 1;
                let Some(slots) = profile_stages.get(profile_stage_i) else {
                    break;
                };
                let mut effects = Vec::new();
                let mut resolved_any = false;
                for (slot_i, accepted_grade) in slots.iter().take(5).copied().enumerate() {
                    let grade = match loadout {
                        None => accepted_grade,
                        Some(saved) => saved
                            .get(&(category, stage_i, slot_i))
                            .copied()
                            .unwrap_or(0),
                    };
                    if grade == 0 {
                        continue;
                    }
                    let Some(level) = self.slot_unlock_level(
                        profile_index,
                        category,
                        tier_idx,
                        profile_stage_i,
                        slot_i,
                    ) else {
                        continue;
                    };
                    let Some(row) =
                        self.resolve_part_from(&matching, tier1, category, grade, level)
                    else {
                        continue;
                    };
                    // Python's defaultdict entry is created as soon as a fusion part resolves,
                    // even when all three effect slots are NONE. Preserve that observable shape.
                    resolved_any = true;
                    for (effect_type, multiplier) in &row.effects {
                        if effect_type.is_empty() || effect_type == "NONE" {
                            continue;
                        }
                        effects.push((effect_type.clone(), *multiplier));
                    }
                }
                if resolved_any {
                    // Python stores one list per `(category, stage)` and appends if a source
                    // profile ever contains duplicate category parts. Preserve that behavior
                    // rather than emitting duplicate keys for the PyO3 wrapper to overwrite.
                    if let Some((_, _, existing)) = out
                        .iter_mut()
                        .find(|(c, stage, _)| *c == category && *stage == stage_i)
                    {
                        existing.extend(effects);
                    } else {
                        out.push((category, stage_i, effects));
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(index: i32, next: Option<i32>, slots: &[i32]) -> FusionProfile {
        FusionProfile {
            index,
            upgrade_to: next,
            parts: vec![FusionProfilePart {
                category: category_code("Engine").unwrap(),
                tiers: vec![vec![vec![], slots.to_vec()]],
            }],
        }
    }

    fn row(key: &str, level: i32, grade: i32, value: f32) -> FusionPartData {
        FusionPartData {
            car_key: key.to_string(),
            category: category_code("ENGINE").unwrap(),
            tier1: 1,
            grade,
            profile_level: level,
            effects: vec![
                ("WEIGHT".to_string(), value),
                ("NONE".to_string(), 123.0),
                ("TORQUE_CURVE".to_string(), 0.01),
            ],
        }
    }

    #[test]
    fn root_walk_unlock_and_effect_order() {
        let resolver = FusionResolver::new(
            vec![profile(0, Some(7), &[]), profile(7, None, &[1, 2])],
            vec![row("", 1, 1, -4.0), row("", 1, 2, -2.0)],
        );
        let mut stages = [-1; CATEGORY_COUNT];
        stages[0] = 0;
        let got = resolver.stage_effect_sequence("Any_Car", 1, 7, &stages, None);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 0);
        assert_eq!(got[0].1, 0);
        assert_eq!(got[0].2.len(), 4);
        assert_eq!(got[0].2[0], ("WEIGHT".to_string(), -4.0));
        assert_eq!(got[0].2[1], ("TORQUE_CURVE".to_string(), 0.01));
        assert_eq!(got[0].2[2], ("WEIGHT".to_string(), -2.0));
        assert_eq!(got[0].2[3], ("TORQUE_CURVE".to_string(), 0.01));
    }

    #[test]
    fn transmission_name_accepts_current_and_legacy_metadata() {
        for name in ["Transmission", "TRANSMISSION", "Gearbox", "GEARBOX"] {
            assert_eq!(category_code(name), Some(6));
        }
        assert_eq!(category_name(6), "TRANSMISSION");
    }

    #[test]
    fn current_car_then_fallback_car_then_generic_defaults() {
        let resolver = FusionResolver::new(
            vec![profile(0, None, &[1])],
            vec![
                row("", 0, 1, -100.0),
                row("Car", 0, 1, -20.0),
                row("FastCar", 0, 1, -3.0),
                row("OtaOnly", 0, 1, -7.0),
            ],
        )
        .with_fallback_keys(HashSet::from(["FastCar".into(), "OtaOnly".into()]));
        let mut stages = [-1; CATEGORY_COUNT];
        stages[0] = 0;
        let effect = |car| resolver.stage_effect_sequence(car, 1, 0, &stages, None)[0].2[0].1;
        assert_eq!(effect("FastCar"), -20.0); // Current matching family wins over old exact key.
        assert_eq!(effect("OtaOnly"), -7.0); // Old car-specific data wins over current defaults.
        assert_eq!(effect("Unknown"), -100.0);
    }

    #[test]
    fn longest_substring_key_wins_and_level_fallback_stays_in_bucket() {
        let resolver = FusionResolver::new(
            vec![profile(0, None, &[1])],
            vec![
                row("", 0, 1, -100.0),
                row("Car", 0, 1, -20.0),
                row("FastCar", 0, 1, -3.0),
            ],
        );
        let mut stages = [-1; CATEGORY_COUNT];
        stages[0] = 0;
        let got = resolver.stage_effect_sequence("MyFastCarReward", 1, 0, &stages, None);
        assert_eq!(got[0].2[0], ("WEIGHT".to_string(), -3.0));
    }

    #[test]
    fn resolved_none_only_part_keeps_empty_stage_entry() {
        let mut empty = row("", 0, 1, 0.0);
        empty.effects = vec![("NONE".to_string(), 123.0), ("".to_string(), 456.0)];
        let resolver = FusionResolver::new(vec![profile(0, None, &[1])], vec![empty]);
        let mut stages = [-1; CATEGORY_COUNT];
        stages[0] = 0;
        let got = resolver.stage_effect_sequence("X", 1, 0, &stages, None);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 0);
        assert_eq!(got[0].1, 0);
        assert!(got[0].2.is_empty());
    }

    #[test]
    fn equal_length_bucket_tie_is_source_stable_and_cached() {
        let resolver = FusionResolver::new(
            vec![profile(0, None, &[1])],
            vec![row("AB", 0, 1, -1.0), row("CD", 0, 1, -2.0)],
        );
        let mut stages = [-1; CATEGORY_COUNT];
        stages[0] = 0;
        for _ in 0..2 {
            let got = resolver.stage_effect_sequence("ABCD", 1, 0, &stages, None);
            assert_eq!(got[0].2[0], ("WEIGHT".to_string(), -1.0));
        }
    }

    #[test]
    fn saved_loadout_zero_and_missing_are_empty() {
        let resolver = FusionResolver::new(
            vec![profile(0, None, &[1, 2])],
            vec![row("", 0, 1, -4.0), row("", 0, 2, -2.0)],
        );
        let mut stages = [-1; CATEGORY_COUNT];
        stages[0] = 0;
        let mut saved = HashMap::new();
        saved.insert((0, 0, 1), 2);
        let got = resolver.stage_effect_sequence("X", 1, 0, &stages, Some(&saved));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].2[0], ("WEIGHT".to_string(), -2.0));
    }
}
