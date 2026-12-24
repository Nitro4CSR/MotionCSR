//! Stored MPH crossover table, preserving Sim.optimal_shift_mph's binary32 order.
//! In particular, the sweep accumulates 0.01f32; it is NOT index * 0.01.
//! Slots without a crossover/redline write (including the last gear) retain initial bits.
use crate::kernel::{Curve, curve_u};

/// fields: true redline, idle, physics redline, limiter delta, wheel radius, clamped FD.
/// Inputs are the original Python doubles; each is rounded exactly where the reference does.
pub fn optimal_shift_mph(
    fields: &[f64],
    ratios: &[f64],
    values: &[f64],
    initial: Option<&[f64]>,
) -> Result<Vec<f64>, String> {
    let n = ratios.len();
    let mut out = match initial {
        Some(v) if v.len() != n => {
            return Err("initial shift table length must match gear count".into());
        }
        Some(v) => v.iter().map(|&x| x as f32).collect::<Vec<_>>(),
        None => vec![0.0f32; n],
    };
    if n <= 1 {
        return Ok(out.into_iter().map(f64::from).collect());
    }
    if fields.len() != 6
        || fields
            .iter()
            .chain(ratios)
            .chain(values)
            .any(|&x| !(x as f32).is_finite())
    {
        return Err("shift table requires six finite fields and finite ratios/samples".into());
    }
    let true_red = fields[0] as f32;
    let idle = fields[1] as f32;
    let span = true_red - idle;
    let redline = (fields[2] as f32) + (fields[3] as f32);
    let radius = fields[4] as f32;
    let fd = fields[5] as f32;
    if span <= 0.0
        || !span.is_finite()
        || radius <= 0.0
        || fd <= 0.0
        || !redline.is_finite()
        || ratios
            .iter()
            .any(|&x| x as f32 <= 0.0 || !((x as f32) * fd).is_finite())
    {
        return Err("unsupported shift table geometry".into());
    }
    let curve = Curve::new(values.iter().map(|&x| x as f32).collect())?;
    let pi = f32::from_bits(0x40490fdb);
    let mph = f32::from_bits(0x400f1aa0);
    let ft = 1.355_818_f32;
    let guard = redline + -15.0f32;
    let eval = |u: f32| -> Result<f32, String> {
        let x = u / curve.step();
        if !x.is_finite() || x.abs() > 2147483520.0f32 {
            return Err("curve input outside supported finite range".into());
        }
        Ok(curve_u(&curve, u))
    };
    for gi in 0..n - 1 {
        let current = (ratios[gi] as f32) * fd;
        let next = (ratios[gi + 1] as f32) * fd;
        let mut norm = 0.0f32;
        let mut torque = ((eval(norm)? + 0.0f32) * current) * ft;
        loop {
            let rpm = (span * norm) + idle;
            if rpm > guard {
                let x = guard / current;
                let x = radius * x;
                let x = x + x;
                let x = x * pi;
                let speed = x / 60.0f32;
                out[gi] = speed * mph;
                break;
            }
            let wheel_rpm = rpm / current;
            let radial = wheel_rpm * radius;
            let circumference_step = radial + radial;
            let circumference_step = circumference_step * pi;
            let speed = circumference_step / 60.0f32;
            let diameter = radius + radius;
            let speed_per_min = speed * 60.0f32;
            let circumference = diameter * pi;
            let wheel_rpm_next = speed_per_min / circumference;
            let engine_rpm_next = next * wheel_rpm_next;
            let next_norm = (engine_rpm_next - idle) / span;
            let next_torque = ((eval(next_norm)? + 0.0f32) * next) * ft;
            if next_torque > torque {
                out[gi] = speed * mph;
                break;
            }
            norm += 0.01f32;
            if norm > 1.02f32 {
                break;
            }
            torque = ((eval(norm)? + 0.0f32) * current) * ft;
        }
    }
    Ok(out.into_iter().map(f64::from).collect())
}
