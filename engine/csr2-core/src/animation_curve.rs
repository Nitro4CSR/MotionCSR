//! Exact Unity AnimationCurve sampling used while constructing CSR2 car data.
//!
//! This ports `build_car.Curve.sampled`: keyframes are stably ordered by their serialized time,
//! every arithmetic operation is binary32 in the recovered Unity order, and the sample step is
//! computed once before evaluating the evenly-spaced points.

use std::cmp::Ordering;

#[derive(Clone, Copy, Debug)]
pub struct AnimationKey {
    /// Serialized time used by the stable key sort before float32 evaluation.
    pub sort_t: f64,
    pub t: f32,
    pub v: f32,
    pub in_tangent: f32,
    pub out_tangent: f32,
    pub weighted_mode: i64,
}

const MIN_SEGMENT_DT: f32 = f32::from_bits(0x38D1_B717);

#[inline(always)]
fn eval_sorted(keys: &[AnimationKey], t: f32) -> f32 {
    if keys.is_empty() {
        return 0.0;
    }
    if t <= keys[0].t {
        return keys[0].v;
    }
    if t >= keys[keys.len() - 1].t {
        return keys[keys.len() - 1].v;
    }

    for pair in keys.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if a.t <= t && t < b.t {
            let mut dt = b.t - a.t;
            // Python reference: max(sub(bt, at), MIN_SEGMENT_DT).  A NaN dt remains NaN.
            if dt < MIN_SEGMENT_DT {
                dt = MIN_SEGMENT_DT;
            }
            let inv = 1.0f32 / dt;
            let m0dt = a.out_tangent * dt;
            let m1dt = dt * b.in_tangent;
            let dv = b.v - a.v;

            // Literal coefficient construction from Unity 0x9e7f18.
            let dv2 = dv + dv;
            let three_dv = dv + dv2;
            let first_sub = three_dv - m0dt;
            let three_minus_2m0 = first_sub - m0dt;
            let m0m1 = m0dt + m1dt;
            let m0m1_minus_dv = m0m1 - dv;
            let inv2 = inv * inv;
            let cubic_numer = m0m1_minus_dv - dv;
            let quad_numer = three_minus_2m0 - m1dt;
            let inner = inv2 * cubic_numer;
            let cubic = inv * inner;
            let quad = inv2 * quad_numer;

            // Literal cached polynomial evaluation from Unity 0x9e7aec.
            let x = t - a.t;
            let xc = x * cubic;
            let mut y = xc + quad;
            let xy = x * y;
            y = xy + a.out_tangent;
            let xy = x * y;
            return xy + a.v;
        }
    }
    keys[keys.len() - 1].v
}

/// Stable-sort and sample one recovered Unity AnimationCurve.
///
/// Returns `(values, min_x, max_x)`, all binary32.  The public PyO3 wrapper widens these values to
/// Python floats exactly like the existing Python implementation.
pub fn sample_animation_curve(
    mut keys: Vec<AnimationKey>,
    n: usize,
) -> Result<(Vec<f32>, f32, f32), String> {
    if n < 2 {
        return Err("At least two curve samples required".into());
    }
    if keys.is_empty() {
        return Err("AnimationCurve requires at least one key".into());
    }
    if keys.iter().any(|k| k.weighted_mode != 0) {
        return Err("weighted AnimationCurve keys are not decoded".into());
    }

    // `slice::sort_by` is stable, matching Python's `sorted`.  Current extracted keys are finite;
    // treating an unordered pair as equal preserves source order for any unexpected NaN input.
    keys.sort_by(|a, b| a.sort_t.partial_cmp(&b.sort_t).unwrap_or(Ordering::Equal));

    let lo = keys[0].t;
    let hi = keys[keys.len() - 1].t;
    if hi <= lo {
        let value = eval_sorted(&keys, lo);
        return Ok((vec![value; n], lo, hi));
    }

    let span = hi - lo;
    let denom = (n - 1) as f32;
    let step = span / denom;
    let mut values = Vec::with_capacity(n);
    for i in 0..n {
        let fi = i as f32;
        let off = step * fi;
        let t = lo + off;
        values.push(eval_sorted(&keys, t));
    }
    Ok((values, lo, hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(t: f64, v: f64, tin: f64, tout: f64) -> AnimationKey {
        AnimationKey {
            sort_t: t,
            t: t as f32,
            v: v as f32,
            in_tangent: tin as f32,
            out_tangent: tout as f32,
            weighted_mode: 0,
        }
    }

    #[test]
    fn samples_exact_reference_bits() {
        let keys = vec![k(0.0, 1.0, 0.0, 1.25), k(2.0, 4.0, -0.5, 0.0)];
        let (v, lo, hi) = sample_animation_curve(keys, 7).unwrap();
        assert_eq!(lo.to_bits(), 0x0000_0000);
        assert_eq!(hi.to_bits(), 0x4000_0000);
        assert_eq!(
            v.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            vec![
                0x3f80_0000,
                0x3fc4_71c8,
                0x400e_38e4,
                0x403c_0000,
                0x4063_8e3a,
                0x407c_e38e,
                0x4080_0000,
            ]
        );
    }

    #[test]
    fn stable_sort_matches_reference() {
        let keys = vec![
            k(2.0, 4.0, -0.5, 0.0),
            k(0.0, 1.0, 0.0, 1.25),
            k(1.0, 3.0, 0.25, -1.0),
        ];
        let (v, _, _) = sample_animation_curve(keys, 7).unwrap();
        assert_eq!(
            v.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            vec![
                0x3f80_0000,
                0x3fd7_b426,
                0x4022_5ed1,
                0x4040_0000,
                0x4049_7b43,
                0x406f_684c,
                0x4080_0000,
            ]
        );
    }

    #[test]
    fn rejects_unsupported_shapes() {
        assert!(sample_animation_curve(vec![], 2).is_err());
        assert!(sample_animation_curve(vec![k(0.0, 1.0, 0.0, 0.0)], 1).is_err());
        let mut weighted = k(0.0, 1.0, 0.0, 0.0);
        weighted.weighted_mode = 1;
        assert!(sample_animation_curve(vec![weighted], 2).is_err());
    }
}
