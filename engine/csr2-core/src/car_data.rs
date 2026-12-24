//! Exact car-data construction helpers.
//!
//! These helpers move bounded pieces of `build_car.py` into Rust while preserving the Python
//! oracle's explicit binary32 mutation order.  They intentionally operate on already-decoded
//! source values; file parsing remains outside this module for now.

use std::collections::HashMap;
use std::sync::Arc;

use crate::fusion::{CATEGORY_COUNT, FusionResolver};

/// Apply sampled torque-curve upgrade layers in the exact order used by
/// `SampledCurve.add_scaled_values`.
///
/// For each layer and each overlapping sample:
///
/// `out[i] = f32(out[i] + f32(layer[i] * scale))`
///
/// Rust `f32` multiplication and addition already round after each operation, so the two
/// statements below reproduce the recovered ARM/Python reference order without contraction.
pub fn accumulate_torque_curve(mut base: Vec<f32>, layers: &[(Vec<f32>, f32)]) -> Vec<f32> {
    for (values, scale) in layers {
        let n = base.len().min(values.len());
        for i in 0..n {
            let scaled = values[i] * *scale;
            base[i] += scaled;
        }
    }
    base
}

/// Scalar CarPhysics fields mutated by `CarUpgradeData::ApplyToCarPhysics`.
///
/// These values are already narrowed to binary32 at the Python/Rust boundary.  The caller only
/// enters this helper when at least one upgrade stage is fitted, which matches the Python builder's
/// first-stage `f32(base)` narrowing semantics while leaving a completely stock car untouched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UpgradeScalarState {
    pub mass: f32,
    pub cd: f32,
    pub grip: f32,
    pub gear_shift_time: f32,
    pub effective_clutch_delay: f32,
    pub engine_rev_rate: f32,
    pub nitrous_time: f32,
    pub nitrous_hp: f32,
    pub tplm: f32,
    pub extra_rpm: f32,
    pub physics_redline_rpm: f32,
    pub nitrous_continuous: bool,
}

/// One already-ordered fitted upgrade stage plus its ordered fusion effects.
#[derive(Clone, Debug)]
pub struct UpgradeStageInput {
    pub nitrous_time: f32,
    pub nitrous_hp: f32,
    pub torque_curve_multiplier: f32,
    pub drag: f32,
    pub weight: f32,
    pub grip: f32,
    pub gear_shift_time: f32,
    pub transmission_loss_percentage: f32,
    pub engine_rev_rate: f32,
    pub extra_rpm: i32,
    pub nitrous_continuous: bool,
    pub torque_curve_id: Option<String>,
    pub fusion_effects: Vec<(String, f32)>,
}

#[derive(Clone, Debug)]
pub struct UpgradeApplyResult {
    pub state: UpgradeScalarState,
    /// Ordered `(source curve id, scale)` requests.  Source-curve lookup remains outside this
    /// bounded helper so missing source ids retain the Python builder's existing behavior.
    pub torque_requests: Vec<(String, f32)>,
    /// Diagnostic `fusionTotals`, preserving first-seen effect-key order and the Python two-level
    /// rounding: each stage first accumulates from zero, then the stage total is added globally.
    pub fusion_totals: Vec<(String, f32)>,
}

#[inline]
fn add_ordered_f32(items: &mut Vec<(String, f32)>, key: &str, value: f32) {
    if let Some((_, current)) = items.iter_mut().find(|(name, _)| name == key) {
        *current += value;
    } else {
        // Python's defaultdict starts at +0.0 and still performs the first binary32 add.
        // This is observable for a first value of -0.0 (+0 + -0 => +0).
        items.push((key.to_string(), 0.0f32 + value));
    }
}

/// Apply the fitted upgrade stages in the exact mutation order used by `build_car.Builder`.
///
/// Stage ordering (including the EV transmission-first reorder) is owned by the caller.  This
/// helper owns the precision-sensitive work that used to execute thousands of Python `f32` calls:
/// per-slot fusion mutation of the cloned stage, stage application to CarPhysics, torque-curve
/// scale construction, and the historical diagnostic fusion totals.
pub fn apply_upgrade_stages(
    mut state: UpgradeScalarState,
    stages: &[UpgradeStageInput],
    include_fusion_nitrous: bool,
) -> UpgradeApplyResult {
    let mut torque_requests = Vec::new();
    let mut fusion_totals: Vec<(String, f32)> = Vec::new();

    for stage in stages {
        let mut nitrous_time = stage.nitrous_time;
        let mut nitrous_hp = stage.nitrous_hp;
        let mut torque_curve_multiplier = stage.torque_curve_multiplier;
        let mut drag = stage.drag;
        let mut weight = stage.weight;
        let mut grip = stage.grip;
        let mut gear_shift_time = stage.gear_shift_time;
        let mut transmission_loss_percentage = stage.transmission_loss_percentage;
        let mut stage_fusion_totals: Vec<(String, f32)> = Vec::new();

        for (effect_type, value) in &stage.fusion_effects {
            // The diagnostic accumulator is independent of whether nitrous fusion effects are
            // allowed to mutate physics for this call.
            add_ordered_f32(&mut stage_fusion_totals, effect_type, *value);
            match effect_type.as_str() {
                "NITROUS_TIME" if include_fusion_nitrous => {
                    nitrous_time += *value;
                }
                "NITROUS_HORSEPOWER_BOOST" if include_fusion_nitrous => {
                    nitrous_hp += *value;
                }
                "TORQUE_CURVE" => {
                    torque_curve_multiplier += *value;
                }
                "DRAG_COEFFICIENT" => {
                    drag += *value;
                }
                "WEIGHT" => {
                    weight += *value;
                }
                "GRIP" => {
                    grip += *value;
                }
                "GEAR_SHIFT_TIME" => {
                    gear_shift_time += *value;
                }
                "TRANSMISSION_LOSS_PERCENTAGE" => {
                    transmission_loss_percentage += *value;
                }
                _ => {}
            }
        }

        state.mass += weight;
        state.cd += drag;
        state.grip += grip;
        state.gear_shift_time += gear_shift_time;
        state.effective_clutch_delay += gear_shift_time;
        state.engine_rev_rate += stage.engine_rev_rate;
        state.nitrous_time += nitrous_time;
        state.nitrous_hp += nitrous_hp;
        let loss_term = (0.0f32 - transmission_loss_percentage) / 100.0f32;
        state.tplm += loss_term;

        let extra = stage.extra_rpm as f32;
        state.extra_rpm += extra;
        state.physics_redline_rpm += extra;
        state.nitrous_continuous = stage.nitrous_continuous;

        if let Some(curve_id) = &stage.torque_curve_id {
            let scale = torque_curve_multiplier + 1.0f32;
            torque_requests.push((curve_id.clone(), scale));
        }

        for (effect_type, value) in stage_fusion_totals {
            if effect_type != "TORQUE_CURVE" {
                add_ordered_f32(&mut fusion_totals, &effect_type, value);
            }
        }
    }

    UpgradeApplyResult {
        state,
        torque_requests,
        fusion_totals,
    }
}

/// Immutable sampled source curve owned by a persistent native car builder.
#[derive(Clone, Debug)]
pub struct SourceCurveData {
    pub values: Vec<f32>,
    pub min_x: f32,
    pub max_x: f32,
}

/// Immutable authored upgrade row. The seven-category code follows `fusion::category_code`.
#[derive(Clone, Debug)]
pub struct CarUpgradeSpec {
    pub category: u8,
    pub level: i32,
    pub stage: UpgradeStageInput,
    // EV transmission-level-0 override fields. They are ignored for all other rows.
    pub show_ev_upgrade: bool,
    pub gear_ratios_ev: Vec<f64>,
    pub final_drive_ev: f64,
    pub clutch_delay_ev: f64,
    pub clutch_delay_first_ev: f64,
    pub optimal_launch_rpm_diff_ev: f32,
}

/// Car fields needed by the recurring `_build_core` mutation path.
///
/// Values that remain authored Python/JSON doubles until an upgrade mutates them are intentionally
/// stored as `f64`. This is required for exact stock/no-op output: narrowing all base fields to f32
/// at construction would change observable bits for cars with no fitted stages.
#[derive(Clone, Debug)]
pub struct CarBaseSpec {
    pub mass: f64,
    pub cd: f64,
    pub grip: f64,
    pub gear_ratios: Vec<f64>,
    pub final_drive: f64,
    pub clutch_delay: f64,
    pub clutch_delay_first: f64,
    pub engine_rev_rate: f64,
    pub nitrous_time: f64,
    pub nitrous_hp: f64,
    pub nitrous_continuous: bool,
    pub transmission_loss: f64,
    pub base_redline_rpm: f64,
    pub optimal_launch_rpm: f64,
    pub base_curve_id: Option<String>,
    pub base_curve_ev_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CarBuildResult {
    pub mass: f64,
    pub cd: f64,
    pub grip: f64,
    pub gear_ratios: Vec<f64>,
    pub final_drive: f64,
    pub clutch_delay: f64,
    pub clutch_delay_first: f64,
    pub effective_clutch_delay: f64,
    pub gear_shift_time: f64,
    pub physics_redline_rpm: f64,
    pub extra_rpm: f64,
    pub optimal_launch_rpm: f64,
    pub engine_rev_rate: f64,
    pub tplm: f64,
    pub nitrous_time: f64,
    pub nitrous_hp: f64,
    pub nitrous_continuous: bool,
    pub torque: Option<SourceCurveData>,
    pub fusion_totals: Vec<(String, f32)>,
}

/// Persistent native car-data/builder object.
///
/// Construction packs one car's immutable authored base data, authored upgrade rows and sampled
/// source curves once. Repeated builds then cross the Python/Rust boundary only with the mutable
/// stage/profile/loadout choices. Fusion metadata is shared by `Arc`, so per-car builders do not
/// duplicate the global fusion database.
#[derive(Debug)]
pub struct PersistentCarBuilder {
    pub crdb: String,
    pub tier1: i32,
    pub is_ev: bool,
    pub default_profile: i32,
    pub base: CarBaseSpec,
    upgrades: Vec<Vec<CarUpgradeSpec>>,
    curves: HashMap<String, SourceCurveData>,
    fusion: Arc<FusionResolver>,
}

impl PersistentCarBuilder {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        crdb: String,
        tier1: i32,
        is_ev: bool,
        default_profile: i32,
        base: CarBaseSpec,
        upgrades: Vec<CarUpgradeSpec>,
        curves: HashMap<String, SourceCurveData>,
        fusion: Arc<FusionResolver>,
    ) -> Result<Self, String> {
        let mut by_category: Vec<Vec<CarUpgradeSpec>> =
            (0..CATEGORY_COUNT).map(|_| Vec::new()).collect();
        for upgrade in upgrades {
            let category = upgrade.category as usize;
            if category >= CATEGORY_COUNT {
                return Err(format!(
                    "invalid upgrade category code: {}",
                    upgrade.category
                ));
            }
            // Python builds `ups[category][UpgradeLevel] = row`; a later duplicate source row
            // therefore replaces the earlier one. Preserve that contract even though the current
            // extracted corpus has no duplicate category/level rows.
            if let Some(existing) = by_category[category]
                .iter_mut()
                .find(|row| row.level == upgrade.level)
            {
                *existing = upgrade;
            } else {
                by_category[category].push(upgrade);
            }
        }
        for rows in &mut by_category {
            rows.sort_by_key(|row| row.level);
        }
        Ok(Self {
            crdb,
            tier1,
            is_ev,
            default_profile,
            base,
            upgrades: by_category,
            curves,
            fusion,
        })
    }

    #[inline]
    pub fn resolved_stages(&self, stages: Option<[i32; CATEGORY_COUNT]>) -> [i32; CATEGORY_COUNT] {
        stages.unwrap_or_else(|| self.max_stages())
    }

    fn max_stages(&self) -> [i32; CATEGORY_COUNT] {
        let mut out = [-1i32; CATEGORY_COUNT];
        for (category, rows) in self.upgrades.iter().enumerate() {
            if let Some(last) = rows.last() {
                out[category] = last.level;
            }
        }
        out
    }

    fn fitted_rows<'a>(&'a self, fitted: &[i32; CATEGORY_COUNT]) -> Vec<&'a CarUpgradeSpec> {
        let mut out = Vec::new();
        // Shipped ApplyCarUpgrades moves TRANSMISSION (category 6) to the front for EVs.
        if self.is_ev {
            for row in self.upgrades[6].iter().filter(|row| row.level <= fitted[6]) {
                out.push(row);
            }
            for (rows, &level) in self.upgrades.iter().zip(fitted).take(6) {
                out.extend(rows.iter().filter(|row| row.level <= level));
            }
        } else {
            for (rows, &level) in self.upgrades.iter().zip(fitted) {
                out.extend(rows.iter().filter(|row| row.level <= level));
            }
        }
        out
    }

    /// Build one exact physics state from already-decoded immutable car data.
    pub fn build(
        &self,
        stages: Option<[i32; CATEGORY_COUNT]>,
        profile_index: Option<i32>,
        fusions: bool,
        include_fusion_nitrous: bool,
        fusion_loadout: Option<&HashMap<(u8, usize, usize), i32>>,
    ) -> CarBuildResult {
        let fitted = self.resolved_stages(stages);

        let mut gear_ratios = self.base.gear_ratios.clone();
        let mut final_drive = self.base.final_drive;
        let mut clutch_delay = self.base.clutch_delay;
        let mut clutch_delay_first = self.base.clutch_delay_first;
        let mut effective_clutch_delay = clutch_delay;
        let mut optimal_launch_rpm = self.base.optimal_launch_rpm;

        let ev_l0 = self.upgrades[6].iter().find(|row| row.level == 0);
        let ev_upgrade_active =
            self.is_ev && fitted[6] >= 0 && ev_l0.map(|row| row.show_ev_upgrade).unwrap_or(false);
        if ev_upgrade_active
            && let Some(row) = ev_l0
            && !row.gear_ratios_ev.is_empty()
        {
            gear_ratios = row.gear_ratios_ev.clone();
            final_drive = row.final_drive_ev;
            clutch_delay = row.clutch_delay_ev;
            clutch_delay_first = row.clutch_delay_first_ev;
            effective_clutch_delay = row.clutch_delay_ev;
            let launch = (optimal_launch_rpm as f32) + row.optimal_launch_rpm_diff_ev;
            optimal_launch_rpm = launch as f64;
        }

        let base_curve_id = if ev_upgrade_active {
            self.base.base_curve_ev_id.as_ref()
        } else {
            self.base.base_curve_id.as_ref()
        };
        let mut torque = base_curve_id.and_then(|id| self.curves.get(id).cloned());

        let mut physics_redline_rpm = self.base.base_redline_rpm;
        if let Some(curve) = &torque {
            physics_redline_rpm = curve.max_x as f64;
        }

        // InitialiseCarPhysics: fsub s0, 100.0f, TransmissionLoss; fdiv s0, s0, 100.0f.
        let transmission_loss = self.base.transmission_loss as f32;
        let tplm0 = (100.0f32 - transmission_loss) / 100.0f32;

        let mut mass = self.base.mass;
        let mut cd = self.base.cd;
        let mut grip = self.base.grip;
        let mut gear_shift_time = 0.0f64;
        let mut engine_rev_rate = self.base.engine_rev_rate;
        let mut nitrous_time = self.base.nitrous_time;
        let mut nitrous_hp = self.base.nitrous_hp;
        let mut tplm = tplm0 as f64;
        let mut extra_rpm = 0.0f64;
        let mut nitrous_continuous = self.base.nitrous_continuous;
        let mut fusion_totals = Vec::new();

        let mut effect_map: HashMap<(u8, usize), Vec<(String, f32)>> = HashMap::new();
        if fusions {
            let profile = profile_index.unwrap_or(self.default_profile);
            for (category, stage, effects) in self.fusion.stage_effect_sequence(
                &self.crdb,
                self.tier1,
                profile,
                &fitted,
                fusion_loadout,
            ) {
                effect_map
                    .entry((category, stage))
                    .or_default()
                    .extend(effects);
            }
        }

        let fitted_rows = self.fitted_rows(&fitted);
        if !fitted_rows.is_empty() {
            let mut packed = Vec::with_capacity(fitted_rows.len());
            for row in fitted_rows {
                let mut stage = row.stage.clone();
                stage.fusion_effects = effect_map
                    .get(&(row.category, row.level as usize))
                    .cloned()
                    .unwrap_or_default();
                packed.push(stage);
            }

            let applied = apply_upgrade_stages(
                UpgradeScalarState {
                    mass: mass as f32,
                    cd: cd as f32,
                    grip: grip as f32,
                    gear_shift_time: gear_shift_time as f32,
                    effective_clutch_delay: effective_clutch_delay as f32,
                    engine_rev_rate: engine_rev_rate as f32,
                    nitrous_time: nitrous_time as f32,
                    nitrous_hp: nitrous_hp as f32,
                    tplm: tplm as f32,
                    extra_rpm: extra_rpm as f32,
                    physics_redline_rpm: physics_redline_rpm as f32,
                    nitrous_continuous,
                },
                &packed,
                include_fusion_nitrous,
            );
            let state = applied.state;
            mass = state.mass as f64;
            cd = state.cd as f64;
            grip = state.grip as f64;
            gear_shift_time = state.gear_shift_time as f64;
            effective_clutch_delay = state.effective_clutch_delay as f64;
            engine_rev_rate = state.engine_rev_rate as f64;
            nitrous_time = state.nitrous_time as f64;
            nitrous_hp = state.nitrous_hp as f64;
            tplm = state.tplm as f64;
            extra_rpm = state.extra_rpm as f64;
            physics_redline_rpm = state.physics_redline_rpm as f64;
            nitrous_continuous = state.nitrous_continuous;
            fusion_totals = applied.fusion_totals;

            if let Some(curve) = torque.as_mut() {
                let mut layers = Vec::new();
                for (curve_id, scale) in applied.torque_requests {
                    if let Some(layer) = self.curves.get(&curve_id) {
                        layers.push((layer.values.clone(), scale));
                    }
                }
                if !layers.is_empty() {
                    curve.values = accumulate_torque_curve(curve.values.clone(), &layers);
                }
            }
        }

        CarBuildResult {
            mass,
            cd,
            grip,
            gear_ratios,
            final_drive,
            clutch_delay,
            clutch_delay_first,
            effective_clutch_delay,
            gear_shift_time,
            physics_redline_rpm,
            extra_rpm,
            optimal_launch_rpm,
            engine_rev_rate,
            tplm,
            nitrous_time,
            nitrous_hp,
            nitrous_continuous,
            torque,
            fusion_totals,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_reference_bits() {
        let base = vec![1.0f32, -2.5, 3.25, 0.0];
        let layers = vec![
            (vec![0.1f32, 2.0, -4.0, 1.0e-6], 1.5f32),
            (vec![10.0f32, -0.25], -0.125f32),
            (vec![1.0e20f32, 1.0e-20, 3.0, 4.0, 5.0], 1.0e-10f32),
        ];
        let got = accumulate_torque_curve(base, &layers);
        assert_eq!(
            got.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            vec![0x5015_02f9, 0x3f08_0000, 0xc030_0000, 0x35c9_615a]
        );
    }

    #[test]
    fn layer_order_is_observable_and_preserved() {
        let base = vec![16_777_216.0f32];
        let a = (vec![1.0f32], 1.0f32);
        let b = (vec![-16_777_216.0f32], 1.0f32);
        let first = accumulate_torque_curve(base.clone(), &[a.clone(), b.clone()]);
        let second = accumulate_torque_curve(base, &[b, a]);
        assert_ne!(first[0].to_bits(), second[0].to_bits());
        assert_eq!(first[0].to_bits(), 0x0000_0000);
        assert_eq!(second[0].to_bits(), 0x3f80_0000);
    }

    #[test]
    fn empty_and_short_layers_match_python_min_length_semantics() {
        let base = vec![1.0f32, 2.0, 3.0];
        assert_eq!(accumulate_torque_curve(base.clone(), &[]), base);
        let got = accumulate_torque_curve(base, &[(vec![4.0f32], 0.5f32)]);
        assert_eq!(got, vec![3.0f32, 2.0, 3.0]);
    }

    #[test]
    fn persistent_builder_stage_and_torque_exact_bits() {
        use crate::fusion::FusionResolver;
        use std::collections::HashMap;
        use std::sync::Arc;

        let base = CarBaseSpec {
            mass: 1500.25,
            cd: 0.32,
            grip: 4.5,
            gear_ratios: vec![3.0, 2.0, 1.0],
            final_drive: 3.2,
            clutch_delay: 0.12,
            clutch_delay_first: 0.15,
            engine_rev_rate: 7500.0,
            nitrous_time: 1.25,
            nitrous_hp: 100.0,
            nitrous_continuous: false,
            transmission_loss: 9.0,
            base_redline_rpm: 8000.0,
            optimal_launch_rpm: 5200.0,
            base_curve_id: Some("b".to_string()),
            base_curve_ev_id: None,
        };
        let upgrade = CarUpgradeSpec {
            category: 0,
            level: 0,
            stage: UpgradeStageInput {
                nitrous_time: 0.1,
                nitrous_hp: 2.5,
                torque_curve_multiplier: 0.05,
                drag: -0.001,
                weight: -12.75,
                grip: 0.2,
                gear_shift_time: -0.01,
                transmission_loss_percentage: -0.5,
                engine_rev_rate: 15.0,
                extra_rpm: 250,
                nitrous_continuous: true,
                torque_curve_id: Some("u".to_string()),
                fusion_effects: Vec::new(),
            },
            show_ev_upgrade: false,
            gear_ratios_ev: Vec::new(),
            final_drive_ev: 0.0,
            clutch_delay_ev: 0.0,
            clutch_delay_first_ev: 0.0,
            optimal_launch_rpm_diff_ev: 0.0,
        };
        let mut curves = HashMap::new();
        curves.insert(
            "b".to_string(),
            SourceCurveData {
                values: vec![1.0, 2.0, 3.0],
                min_x: 1000.0,
                max_x: 8000.0,
            },
        );
        curves.insert(
            "u".to_string(),
            SourceCurveData {
                values: vec![0.5, -1.0, 4.0],
                min_x: 1000.0,
                max_x: 8000.0,
            },
        );
        let builder = PersistentCarBuilder::new(
            "X".to_string(),
            5,
            false,
            0,
            base,
            vec![upgrade],
            curves,
            Arc::new(FusionResolver::new(Vec::new(), Vec::new())),
        )
        .unwrap();
        let mut fitted = [-1i32; CATEGORY_COUNT];
        fitted[0] = 0;
        let out = builder.build(Some(fitted), None, false, true, None);
        assert_eq!((out.mass as f32).to_bits(), 0x44b9_f000);
        assert_eq!((out.cd as f32).to_bits(), 0x3ea3_53f8);
        assert_eq!((out.grip as f32).to_bits(), 0x4096_6666);
        assert_eq!((out.effective_clutch_delay as f32).to_bits(), 0x3de1_47ae);
        assert_eq!((out.gear_shift_time as f32).to_bits(), 0xbc23_d70a);
        assert_eq!((out.physics_redline_rpm as f32).to_bits(), 0x4600_e800);
        assert_eq!((out.tplm as f32).to_bits(), 0x3f6a_3d71);
        let tq = out.torque.unwrap();
        assert_eq!(
            tq.values.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            vec![0x3fc3_3333, 0x3f73_3334, 0x40e6_6666]
        );
    }

    #[test]
    fn upgrade_stage_application_preserves_order_and_nested_fusion_rounding() {
        let state = UpgradeScalarState {
            mass: 1500.25,
            cd: 0.32,
            grip: 4.5,
            gear_shift_time: 0.0,
            effective_clutch_delay: 0.15,
            engine_rev_rate: 7500.0,
            nitrous_time: 1.25,
            nitrous_hp: 100.0,
            tplm: 0.91,
            extra_rpm: 0.0,
            physics_redline_rpm: 8000.0,
            nitrous_continuous: false,
        };
        let stages = vec![UpgradeStageInput {
            nitrous_time: 0.1,
            nitrous_hp: 2.5,
            torque_curve_multiplier: 0.05,
            drag: -0.001,
            weight: -12.75,
            grip: 0.2,
            gear_shift_time: -0.01,
            transmission_loss_percentage: -0.5,
            engine_rev_rate: 15.0,
            extra_rpm: 250,
            nitrous_continuous: true,
            torque_curve_id: Some("curve-A".to_string()),
            fusion_effects: vec![
                ("WEIGHT".to_string(), -0.25),
                ("WEIGHT".to_string(), -0.5),
                ("TORQUE_CURVE".to_string(), 0.02),
                ("NITROUS_TIME".to_string(), 0.03),
            ],
        }];
        let got = apply_upgrade_stages(state, &stages, true);
        assert_eq!(got.torque_requests.len(), 1);
        assert_eq!(got.torque_requests[0].0, "curve-A");
        // These fixed bits were generated from the frozen Python f32 oracle.
        assert_eq!(got.state.mass.to_bits(), 0x44b9_d800);
        assert_eq!(got.state.nitrous_time.to_bits(), 0x3fb0_a3d7);
        assert_eq!(got.state.tplm.to_bits(), 0x3f6a_3d71);
        assert_eq!(got.torque_requests[0].1.to_bits(), 0x3f88_f5c3);
        assert_eq!(got.fusion_totals[0].0, "WEIGHT");
        assert_eq!(got.fusion_totals[0].1.to_bits(), 0xbf40_0000);
    }

    #[test]
    fn first_negative_zero_diagnostic_add_starts_from_positive_zero() {
        let mut items = Vec::new();
        add_ordered_f32(&mut items, "WEIGHT", -0.0f32);
        assert_eq!(items[0].1.to_bits(), 0x0000_0000);
    }

    #[test]
    fn nitrous_fusion_can_be_excluded_from_physics_but_not_diagnostics() {
        let state = UpgradeScalarState {
            mass: 1.0,
            cd: 1.0,
            grip: 1.0,
            gear_shift_time: 0.0,
            effective_clutch_delay: 0.0,
            engine_rev_rate: 0.0,
            nitrous_time: 10.0,
            nitrous_hp: 20.0,
            tplm: 1.0,
            extra_rpm: 0.0,
            physics_redline_rpm: 1.0,
            nitrous_continuous: false,
        };
        let stages = vec![UpgradeStageInput {
            nitrous_time: 1.0,
            nitrous_hp: 2.0,
            torque_curve_multiplier: 0.0,
            drag: 0.0,
            weight: 0.0,
            grip: 0.0,
            gear_shift_time: 0.0,
            transmission_loss_percentage: 0.0,
            engine_rev_rate: 0.0,
            extra_rpm: 0,
            nitrous_continuous: false,
            torque_curve_id: None,
            fusion_effects: vec![
                ("NITROUS_TIME".to_string(), 4.0),
                ("NITROUS_HORSEPOWER_BOOST".to_string(), 8.0),
            ],
        }];
        let got = apply_upgrade_stages(state, &stages, false);
        assert_eq!(got.state.nitrous_time, 11.0);
        assert_eq!(got.state.nitrous_hp, 22.0);
        assert_eq!(got.fusion_totals[0], ("NITROUS_TIME".to_string(), 4.0));
        assert_eq!(
            got.fusion_totals[1],
            ("NITROUS_HORSEPOWER_BOOST".to_string(), 8.0)
        );
    }
}
