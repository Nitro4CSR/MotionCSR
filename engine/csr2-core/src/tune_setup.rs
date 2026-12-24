//! Optimizer-only tune setup: same IEEE operations as _sim_for_candidate -> Sim ->
//! native_bridge.tune_constants, without constructing a Python Sim for every neighbour.
//! Car inputs keep their original f64 values for the deliberately f64 first-gear speed
//! expression; all stored physics fields and other arithmetic are binary32.
use crate::kernel::MAX_GEARS;

#[derive(Clone)]
pub struct TuneSetup {
    fields: [f64; 16],
    ratios: Vec<f64>,
    weights: [f32; 6],
}
fn positive_clamp(x: f32) -> f32 {
    if x > 0.0 { x } else { 0.0 }
}
fn norm(x: f64) -> f32 {
    let q = (x - 2.0) as f32 / 3.0;
    // Python max(0, min(1, q)): ties keep the first argument, including signed zero.
    positive_clamp(if q < 1.0 { q } else { 1.0 })
}
impl TuneSetup {
    pub fn new(fields: Vec<f64>, ratios: Vec<f64>, weights: Vec<f64>) -> Result<Self, String> {
        if fields.len() != 16 || weights.len() != 6 || ratios.is_empty() || ratios.len() > MAX_GEARS
        {
            return Err("TuneSetup requires 16 car scalars, 6 weights and valid gear count".into());
        }
        if fields
            .iter()
            .chain(&ratios)
            .chain(&weights)
            .any(|x| !x.is_finite())
            || ratios[0] == 0.0
        {
            return Err("TuneSetup requires finite car data and a nonzero first gear".into());
        }
        let fields: [f64; 16] = fields.try_into().unwrap();
        let weights = std::array::from_fn(|i| weights[i] as f32);
        Ok(Self {
            fields,
            ratios,
            weights,
        })
    }
    pub fn constants(&self, fd: f64, nr: f64, tp: f64) -> Result<Vec<f64>, String> {
        if !fd.is_finite() || !nr.is_finite() || !tp.is_finite() {
            return Err("finite optimizer tunes required".into());
        }
        let f = &self.fields;
        let w = &self.weights;
        let requested = fd as f32;
        let fd = if requested < 2.0 {
            2.0
        } else if requested > 5.0 {
            5.0
        } else {
            requested
        };
        let original = norm(f[0]);
        let current = norm(fd as f64);
        let factor = if original > 0.0 {
            current / original + -1.0
        } else {
            0.0
        };
        let pressure = tp as f32;
        let time_pct = (0.5 - (nr as f32)) * 100.0;
        let power_pct = -time_pct;
        let base_mass = f[1] as f32;
        let mass_factor = 1.0 - factor * w[0];
        let mass = base_mass * mass_factor;
        let road_pressure = pressure - 0.5;
        let mut mult = (-10.0 * w[2]) + 1.0;
        mult = mult + mult;
        mult *= road_pressure;
        mult += 1.0;
        if mult < 0.001 {
            mult = 0.001;
        }
        let roll = mass * 9.81;
        let roll = roll * (f[2] as f32);
        let rolling = mult * roll;
        let width_area = (f[3] as f32) * 0.85;
        let area = width_area * (f[4] as f32);
        let cd = f[5] as f32;
        let cd = if cd < 0.0 { 0.0 } else { cd };
        let half = cd * 0.5;
        let density = half * 1.2;
        let drag = area * density;
        let drag = drag * 1.0; // default suspension == 0
        let fd_drag = factor * w[1];
        let fd_drag = if fd_drag < 0.0 { 0.0 } else { fd_drag };
        let drag = drag * (fd_drag + 1.0);
        let x = w[3] * 0.5;
        let x = x + 0.1;
        let x = if x > 1.0 { 1.0 } else { x };
        let mut p = x + -1.0;
        p = p + p;
        p *= road_pressure;
        p += 1.0;
        if p < 0.1 {
            p = 0.1;
        }
        let powered = (2.0 * f[9] + 2.0 * f[10]) as f32;
        let grip = p * (f[6] as f32);
        let grip = grip * powered;
        let grip = (f[7] as f32) * grip;
        let mut width = pressure * 0.1;
        width = width + width;
        width += 0.9;
        width *= f[8] as f32;
        width -= 0.25;
        width *= 0.5;
        width += 1.0;
        let grip = 1.0 * grip;
        let grip = grip * width;
        let nt_factor = (time_pct / 100.0) + 1.0;
        let np_factor = (power_pct / 100.0) + 1.0;
        let nos_start = (f[13] as f32) * nt_factor;
        let nos_hp = (f[12] as f32) * np_factor;
        let tuned = (base_mass - (f[14] as f32)) * mass_factor;
        let nit_mass = w[4] * (time_pct / 100.0);
        let mass_nos = tuned * (nit_mass + 1.0);
        // Keep Python's binary64 intermediates; replacing PI with PI_F32 is incorrect here.
        let redline = f[15] + 0.0;
        let first = (redline / (self.ratios[0] * (fd as f64) * 60.0)
            * 2.0
            * std::f64::consts::PI
            * f[11]
            * 2.2360000610351562) as f32;
        let mut out: Vec<f64> = self
            .ratios
            .iter()
            .map(|&r| ((r as f32) * fd) as f64)
            .collect();
        out.extend(
            [
                first, mass, drag, rolling, grip, grip, nos_start, nos_hp, mass_nos,
            ]
            .map(|v| v as f64),
        );
        Ok(out)
    }
}

/// The final-drive part of a tune (`TuneSetup::fd_part`): every field of `constants` that depends
/// on the final drive alone, plus the two factors the other axes multiply in.
#[derive(Clone, Copy, Debug)]
pub struct FdPart {
    pub combined: [f32; MAX_GEARS + 1],
    pub first: f32,
    pub mass: f32,
    pub drag: f32,
    /// rolling resistance before the tyre-pressure multiplier
    pub roll: f32,
    /// mass before the nitrous-ratio factor
    pub tuned: f32,
}
/// The tyre-pressure part of a tune.
#[derive(Clone, Copy, Debug)]
pub struct TpPart {
    pub mult: f32,
    pub grip: f32,
}
/// The nitrous-ratio part of a tune.
#[derive(Clone, Copy, Debug)]
pub struct NrPart {
    pub nos_start: f32,
    pub nos_hp: f32,
    /// `nit_mass + 1`
    pub mass_factor: f32,
}

impl TuneSetup {
    /// `constants(fd, ..)`'s final-drive fields, the same operations in the same order
    /// (2026-10-10, so a lattice of tunes is composed without re-deriving every tune).
    pub fn fd_part(&self, fd: f64) -> FdPart {
        let f = &self.fields;
        let w = &self.weights;
        let requested = fd as f32;
        let fd = if requested < 2.0 {
            2.0
        } else if requested > 5.0 {
            5.0
        } else {
            requested
        };
        let original = norm(f[0]);
        let current = norm(fd as f64);
        let factor = if original > 0.0 {
            current / original + -1.0
        } else {
            0.0
        };
        let base_mass = f[1] as f32;
        let mass_factor = 1.0 - factor * w[0];
        let mass = base_mass * mass_factor;
        let roll = mass * 9.81;
        let roll = roll * (f[2] as f32);
        let width_area = (f[3] as f32) * 0.85;
        let area = width_area * (f[4] as f32);
        let cd = f[5] as f32;
        let cd = if cd < 0.0 { 0.0 } else { cd };
        let half = cd * 0.5;
        let density = half * 1.2;
        let drag = area * density;
        let drag = drag * 1.0;
        let fd_drag = factor * w[1];
        let fd_drag = if fd_drag < 0.0 { 0.0 } else { fd_drag };
        let drag = drag * (fd_drag + 1.0);
        let tuned = (base_mass - (f[14] as f32)) * mass_factor;
        let redline = f[15] + 0.0;
        let first = (redline / (self.ratios[0] * (fd as f64) * 60.0)
            * 2.0
            * std::f64::consts::PI
            * f[11]
            * 2.2360000610351562) as f32;
        let mut combined = [0.0f32; MAX_GEARS + 1];
        for (i, &r) in self.ratios.iter().enumerate().take(MAX_GEARS) {
            combined[i + 1] = (r as f32) * fd;
        }
        FdPart {
            combined,
            first,
            mass,
            drag,
            roll,
            tuned,
        }
    }

    /// `constants(.., tp)`'s tyre-pressure fields.
    pub fn tp_part(&self, tp: f64) -> TpPart {
        let f = &self.fields;
        let w = &self.weights;
        let pressure = tp as f32;
        let road_pressure = pressure - 0.5;
        let mut mult = (-10.0 * w[2]) + 1.0;
        mult = mult + mult;
        mult *= road_pressure;
        mult += 1.0;
        if mult < 0.001 {
            mult = 0.001;
        }
        let x = w[3] * 0.5;
        let x = x + 0.1;
        let x = if x > 1.0 { 1.0 } else { x };
        let mut p = x + -1.0;
        p = p + p;
        p *= road_pressure;
        p += 1.0;
        if p < 0.1 {
            p = 0.1;
        }
        let powered = (2.0 * f[9] + 2.0 * f[10]) as f32;
        let grip = p * (f[6] as f32);
        let grip = grip * powered;
        let grip = (f[7] as f32) * grip;
        let mut width = pressure * 0.1;
        width = width + width;
        width += 0.9;
        width *= f[8] as f32;
        width -= 0.25;
        width *= 0.5;
        width += 1.0;
        let grip = 1.0 * grip;
        let grip = grip * width;
        TpPart { mult, grip }
    }

    /// `constants(.., nr, ..)`'s nitrous-ratio fields.
    pub fn nr_part(&self, nr: f64) -> NrPart {
        let f = &self.fields;
        let w = &self.weights;
        let time_pct = (0.5 - (nr as f32)) * 100.0;
        let power_pct = -time_pct;
        let nt_factor = (time_pct / 100.0) + 1.0;
        let np_factor = (power_pct / 100.0) + 1.0;
        let nos_start = (f[13] as f32) * nt_factor;
        let nos_hp = (f[12] as f32) * np_factor;
        let nit_mass = w[4] * (time_pct / 100.0);
        NrPart {
            nos_start,
            nos_hp,
            mass_factor: nit_mass + 1.0,
        }
    }

    /// The tune of `constants(fd, nr, tp)` (`Tune::from_values` of it) from its parts.
    pub fn compose(&self, f: &FdPart, n: &NrPart, t: &TpPart) -> crate::kernel::Tune {
        crate::kernel::Tune {
            combined: f.combined,
            first_gear_max_mph: f.first,
            mass_normal: f.mass,
            k_drag: f.drag,
            rolling: t.mult * f.roll,
            grip_n: t.grip,
            grip_nos: t.grip,
            nos_start: n.nos_start,
            nos_hp: n.nos_hp,
            mass_nos: f.tuned * n.mass_factor,
        }
    }

    pub fn gears(&self) -> usize {
        self.ratios.len()
    }
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    /// Composed tunes equal `Tune::from_values(constants(..))` bit for bit.
    #[test]
    fn composed_tunes_match_constants() {
        let mut seed = 7u64;
        let mut rnd = |lo: f64, hi: f64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            lo + (hi - lo) * ((seed >> 11) as f64 / (1u64 << 53) as f64)
        };
        for _ in 0..40 {
            let fields: Vec<f64> = vec![
                rnd(2.0, 5.0),
                rnd(900.0, 2500.0),
                rnd(0.005, 0.03),
                rnd(1.6, 2.1),
                rnd(1.1, 1.5),
                rnd(0.25, 0.45),
                rnd(0.8, 1.6),
                rnd(0.8, 1.3),
                rnd(0.8, 1.4),
                rnd(0.0, 1.0),
                rnd(0.0, 1.0),
                rnd(0.3, 0.4),
                rnd(50.0, 400.0),
                rnd(2.0, 12.0),
                rnd(20.0, 120.0),
                rnd(6000.0, 9500.0),
            ];
            let ng = 4 + (rnd(0.0, 4.99) as usize);
            let ratios: Vec<f64> = (0..ng).map(|i| 3.5 / (1.0 + i as f64 * 0.45)).collect();
            let weights: Vec<f64> = (0..6).map(|_| rnd(0.0, 0.2)).collect();
            let ts = TuneSetup::new(fields, ratios, weights).unwrap();
            for fdt in (200..=500).step_by(13) {
                let fd = ((fdt as f64 / 100.0) as f32) as f64;
                let fp = ts.fd_part(fd);
                for nrt in (0..=100).step_by(9) {
                    let nr = ((nrt as f64 / 100.0) as f32) as f64;
                    let np = ts.nr_part(nr);
                    for tpt in (0..=100).step_by(11) {
                        let tp = ((tpt as f64 / 100.0) as f32) as f64;
                        let want = crate::kernel::Tune::from_values(
                            ng as i32,
                            &ts.constants(fd, nr, tp).unwrap(),
                        )
                        .unwrap();
                        let got = ts.compose(&fp, &np, &ts.tp_part(tp));
                        assert!(got.bits_eq(&want), "fd {fd} nr {nr} tp {tp}");
                    }
                }
            }
        }
    }
}
