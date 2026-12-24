//! Batched race evaluation on the exact kernel: control sweeps with a shared prefix, many
//! pre-race states under one control set, and the automatic dyno driver.
//!
//! Results are a pure function of (car, tune, pre-race state, controls): the choice of scalar or
//! lane kernel, the batch composition and the thread count never change a value.

// The batch runners and their wrappers share the fixed runner signatures (`BatchFn`,
// `BoundedFn`, `NrBatchFn`): car, tune, states, controls, distance, time limit, stop frame,
// outputs.
#![allow(clippy::too_many_arguments)]

use rayon::prelude::*;

use crate::kernel::{self, Car, Controls, MAX_GEARS, MAX_SHIFTS, Pre, State, Tune};
use crate::lanes::{Lanes, run_lanes};
use crate::pool;
use crate::simd::LaneVec;

/// Which kernel evaluates the races (results are identical; `Scalar` is the reference).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Scalar,
    Lanes,
}

/// A batch runner: up to `width` races sharing the frame clock -> metric per race.
pub type BatchFn = fn(&Car, &Tune, &[State], &[Controls], f64, f64, i32, &mut [Option<f64>]);

#[inline(always)]
unsafe fn batch_impl<V: LaneVec, const N: usize>(
    car: &Car,
    tn: &Tune,
    states: &[State],
    ctls: &[Controls],
    dist: f64,
    maxt: f64,
    metric: i32,
    out: &mut [Option<f64>],
) {
    let mut l = Lanes::<N>::from_states(car, tn, states);
    unsafe { run_lanes::<V, N>(&mut l, car, tn, ctls, dist, maxt) };
    for (i, o) in out.iter_mut().enumerate() {
        *o = l.get(i).metric_value(metric);
    }
    if guard_verify() {
        for (i, s0) in states.iter().enumerate() {
            let mut s = *s0;
            kernel::run(&mut s, car, tn, &ctls[i], dist, maxt, -1);
            guard_verify_eq("batch", &s, &l.get(i), &ctls[i]);
        }
    }
}

/// CSR2_GUARD_VERIFY=1 (diagnostics): every lane race is repeated with the scalar reference.
pub fn guard_verify() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_GUARD_VERIFY").is_some());
    *ON
}
pub static GUARD_VERIFIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn guard_verify_eq(what: &str, a: &State, b: &State, ctl: &Controls) {
    GUARD_VERIFIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key = |s: &State| {
        (
            s.rpm.to_bits(),
            s.v.to_bits(),
            s.dist.to_bits(),
            s.milestone_timer.to_bits(),
            s.gear,
            s.frame_index,
            s.hm_time.to_bits(),
            s.qm_time.to_bits(),
            s.nitrous_left.to_bits(),
            s.sched_used,
            s.t060.to_bits(),
        )
    };
    if key(a) != key(b) {
        panic!(
            "guard verify ({what}): scalar {a:?}\n lanes {b:?}\n controls {:?} nos {}",
            ctl.shifts(),
            ctl.nos_frame
        );
    }
}

/// Per-lane-tune races to a stop frame (2026-09-29am): lanes share car and the frame clock;
/// `tns[i]` is lane i's tune (any fields since 2026-09-30aq).  States are advanced in place.
pub type NrBatchFn = fn(&Car, &Tune, &[Tune], &mut [State], &[Controls], f64, f64, i32);

#[inline(always)]
unsafe fn nr_batch_impl<V: LaneVec, const N: usize>(
    car: &Car,
    tn: &Tune,
    tns: &[Tune],
    states: &mut [State],
    ctls: &[Controls],
    dist: f64,
    maxt: f64,
    stop: i32,
) {
    let mut l = Lanes::<N>::from_states(car, tn, states);
    // 2026-09-30aq: per-lane tunes may differ in any field; lane-derived values (gear ratio) from
    // each lane's own tune
    for (i, (s, t)) in states.iter().zip(tns).enumerate() {
        l.put(i, s, car, t);
    }
    unsafe {
        crate::lanes::run_lanes_ex::<V, N>(&mut l, car, tn, Some(tns), ctls, dist, maxt, stop)
    };
    for (i, s) in states.iter_mut().enumerate() {
        if guard_verify() {
            let mut r = *s;
            kernel::run(&mut r, car, &tns[i], &ctls[i], dist, maxt, stop);
            let mut got = l.get(i);
            got.finished = false;
            r.finished = false;
            guard_verify_eq("stop", &r, &got, &ctls[i]);
        }
        *s = l.get(i);
    }
}

/// How a lane of a bounded batch ended (2026-09-30au).
#[derive(Clone, Copy, Debug)]
pub enum LaneEnd {
    /// still racing when the runner handed the batch back (its state is in `states`)
    Racing,
    Finished(State),
    /// abandoned: the valid lower bound that ruled it out
    Dropped(f64),
}

/// Abandonment policy of a bounded batch (2026-09-30au), addressed by candidate id.
pub trait LaneCheck {
    /// First frame at which candidate `id` wants its next check (`i32::MAX`: never).
    fn next_due(&self, id: usize) -> i32;
    /// Check candidate `id` in state `s`: `Some(lb)` abandons it (`lb >= cutoff`, a valid bound).
    fn check(&mut self, id: usize, s: &State) -> Option<f64>;
    /// Postpone candidate `id`'s due check past `frame` without checking (2026-09-30av).
    fn defer(&mut self, id: usize, frame: i32);
}

/// Bounded lane batch: `states` (one frame clock) race until finished or abandoned; the runner
/// stops early, leaving the survivors' states in `states` and `LaneEnd::Racing`, once at most
/// `exit_at` lanes are still racing (0: never).
/// (2026-10-01aw: optional per-lane tunes, and the failed checks per round before the rest of
/// the due lanes are deferred.)
pub type BoundedFn = fn(
    &Car,
    &Tune,
    Option<&[Tune]>,
    &mut [State],
    &[Controls],
    &[usize],
    f64,
    f64,
    &mut dyn LaneCheck,
    usize,
    usize,
    &mut [LaneEnd],
);

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn bounded_impl<V: LaneVec, const N: usize>(
    car: &Car,
    tn: &Tune,
    per_lane: Option<&[Tune]>,
    states: &mut [State],
    ctls: &[Controls],
    ids: &[usize],
    dist: f64,
    maxt: f64,
    check: &mut dyn LaneCheck,
    exit_at: usize,
    fails_limit: usize,
    out: &mut [LaneEnd],
) {
    let n = states.len();
    let mut l = Lanes::<N>::from_states(car, tn, states);
    if let Some(tns) = per_lane {
        // lane-derived values (gear ratio) from each lane's own tune, as `nr_batch_impl`
        for (i, (s, t)) in states.iter().zip(tns).enumerate() {
            l.put(i, s, car, t);
        }
    }
    let mut run =
        unsafe { crate::lanes::LaneRun::<V, N>::new(&l, car, tn, per_lane, ctls, dist, maxt) };
    let all: u32 = if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
    let mut done: u32 = 0;
    let start: Vec<State> = if guard_verify() {
        states.to_vec()
    } else {
        Vec::new()
    };
    let check_lane = |i: usize, got: &State, stop: i32| {
        if guard_verify() {
            let mut r = start[i];
            let t = per_lane.map_or(tn, |p| &p[i]);
            kernel::run(&mut r, car, t, &ctls[i], dist, maxt, stop);
            let mut got = *got;
            got.finished = false;
            r.finished = false;
            guard_verify_eq("bounded", &r, &got, &ctls[i]);
        }
    };
    loop {
        let live = all & !done;
        if live == 0 {
            return;
        }
        if exit_at > 0 && (live.count_ones() as usize) <= exit_at {
            let mut m = live;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                states[i] = l.get(i);
                check_lane(i, &states[i], l.frame_index);
                out[i] = LaneEnd::Racing;
            }
            return;
        }
        let mut stop = i32::MAX;
        let mut m = live;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            stop = stop.min(check.next_due(ids[i]));
        }
        let stop = if stop == i32::MAX {
            -1
        } else {
            stop.max(l.frame_index + 1)
        };
        unsafe { run.advance(&mut l, stop) };
        let fr = l.frame_index;
        // 2026-09-30av: due lanes are checked in order of their projected remaining time
        // (remaining distance / speed, read from the lane arrays), most hopeless first, and the
        // round stops after `PRUNE_FAILS` checks that do not drop; the rest are deferred to the
        // next round.  The order only decides which checks are spent: only valid bounds drop.
        let mut due = [(0.0f32, 0usize); N];
        let mut nd = 0usize;
        let mut m = live;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            if l.finished & (1u32 << i) != 0 {
                check_lane(i, &l.get(i), -1);
                out[i] = LaneEnd::Finished(l.get(i));
                done |= 1 << i;
            } else if fr >= check.next_due(ids[i]) {
                let rem = (dist as f32) - l.dist[i];
                due[nd] = (rem / l.v[i].max(0.1), i);
                nd += 1;
            }
        }
        let due = &mut due[..nd];
        for x in 1..nd {
            let e = due[x];
            let mut y = x;
            while y > 0 && due[y - 1].0 < e.0 {
                due[y] = due[y - 1];
                y -= 1;
            }
            due[y] = e;
        }
        let mut fails = 0usize;
        for &(_, i) in due.iter() {
            if fails >= fails_limit {
                check.defer(ids[i], fr);
                continue;
            }
            let s = l.get(i);
            if let Some(lb) = check.check(ids[i], &s) {
                out[i] = LaneEnd::Dropped(lb);
                done |= 1 << i;
                l.used &= !(1u32 << i);
            } else {
                fails += 1;
            }
        }
    }
}

mod variants {
    use super::*;
    #[allow(unused_imports)]
    use crate::simd::*;
    macro_rules! variant {
        ($name:ident, $v:ty, $n:expr, nr $nr:ident, bd $bd:ident) => {
            #[allow(clippy::too_many_arguments)]
            pub fn $bd(
                car: &Car,
                tn: &Tune,
                per_lane: Option<&[Tune]>,
                states: &mut [State],
                ctls: &[Controls],
                ids: &[usize],
                dist: f64,
                maxt: f64,
                check: &mut dyn LaneCheck,
                exit_at: usize,
                fails_limit: usize,
                out: &mut [LaneEnd],
            ) {
                // SAFETY: baseline instructions of the target only (portable code, or NEON on AArch64).
                unsafe {
                    bounded_impl::<$v, $n>(
                        car,
                        tn,
                        per_lane,
                        states,
                        ctls,
                        ids,
                        dist,
                        maxt,
                        check,
                        exit_at,
                        fails_limit,
                        out,
                    )
                }
            }
            pub fn $name(
                car: &Car,
                tn: &Tune,
                states: &[State],
                ctls: &[Controls],
                dist: f64,
                maxt: f64,
                metric: i32,
                out: &mut [Option<f64>],
            ) {
                // SAFETY: baseline instructions of the target only (portable code, or NEON on AArch64).
                unsafe { batch_impl::<$v, $n>(car, tn, states, ctls, dist, maxt, metric, out) }
            }
            pub fn $nr(
                car: &Car,
                tn: &Tune,
                tns: &[Tune],
                states: &mut [State],
                ctls: &[Controls],
                dist: f64,
                maxt: f64,
                stop: i32,
            ) {
                // SAFETY: baseline instructions of the target only (portable code, or NEON on AArch64).
                unsafe { nr_batch_impl::<$v, $n>(car, tn, tns, states, ctls, dist, maxt, stop) }
            }
        };
        ($name:ident, $v:ty, $n:expr, $feat:literal, $inner:ident, nr $nr:ident, $nr_inner:ident, bd $bd:ident, $bd_inner:ident) => {
            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = $feat)]
            #[allow(clippy::too_many_arguments)]
            fn $bd_inner(
                car: &Car,
                tn: &Tune,
                per_lane: Option<&[Tune]>,
                states: &mut [State],
                ctls: &[Controls],
                ids: &[usize],
                dist: f64,
                maxt: f64,
                check: &mut dyn LaneCheck,
                exit_at: usize,
                fails_limit: usize,
                out: &mut [LaneEnd],
            ) {
                unsafe {
                    bounded_impl::<$v, $n>(
                        car,
                        tn,
                        per_lane,
                        states,
                        ctls,
                        ids,
                        dist,
                        maxt,
                        check,
                        exit_at,
                        fails_limit,
                        out,
                    )
                }
            }
            #[cfg(target_arch = "x86_64")]
            #[allow(clippy::too_many_arguments)]
            pub fn $bd(
                car: &Car,
                tn: &Tune,
                per_lane: Option<&[Tune]>,
                states: &mut [State],
                ctls: &[Controls],
                ids: &[usize],
                dist: f64,
                maxt: f64,
                check: &mut dyn LaneCheck,
                exit_at: usize,
                fails_limit: usize,
                out: &mut [LaneEnd],
            ) {
                // SAFETY: only handed out by `bounded_variant` after the CPU feature check.
                unsafe {
                    $bd_inner(
                        car,
                        tn,
                        per_lane,
                        states,
                        ctls,
                        ids,
                        dist,
                        maxt,
                        check,
                        exit_at,
                        fails_limit,
                        out,
                    )
                }
            }
            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = $feat)]
            fn $inner(
                car: &Car,
                tn: &Tune,
                states: &[State],
                ctls: &[Controls],
                dist: f64,
                maxt: f64,
                metric: i32,
                out: &mut [Option<f64>],
            ) {
                unsafe { batch_impl::<$v, $n>(car, tn, states, ctls, dist, maxt, metric, out) }
            }
            #[cfg(target_arch = "x86_64")]
            pub fn $name(
                car: &Car,
                tn: &Tune,
                states: &[State],
                ctls: &[Controls],
                dist: f64,
                maxt: f64,
                metric: i32,
                out: &mut [Option<f64>],
            ) {
                // SAFETY: only handed out by `batch_variant` after the CPU feature check.
                unsafe { $inner(car, tn, states, ctls, dist, maxt, metric, out) }
            }
            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = $feat)]
            fn $nr_inner(
                car: &Car,
                tn: &Tune,
                tns: &[Tune],
                states: &mut [State],
                ctls: &[Controls],
                dist: f64,
                maxt: f64,
                stop: i32,
            ) {
                unsafe { nr_batch_impl::<$v, $n>(car, tn, tns, states, ctls, dist, maxt, stop) }
            }
            #[cfg(target_arch = "x86_64")]
            pub fn $nr(
                car: &Car,
                tn: &Tune,
                tns: &[Tune],
                states: &mut [State],
                ctls: &[Controls],
                dist: f64,
                maxt: f64,
                stop: i32,
            ) {
                // SAFETY: only handed out by `nr_batch_variant` after the CPU feature check.
                unsafe { $nr_inner(car, tn, tns, states, ctls, dist, maxt, stop) }
            }
        };
    }
    // Only the variants of the build's own architecture are compiled (binary size): the
    // portable arrays are the fallback of other architectures, or `--features portable-lanes`.
    #[cfg(any(
        feature = "portable-lanes",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    variant!(portable_16, Portable<16>, 16, nr portable_16_nr, bd portable_16_bd);
    #[cfg(any(
        feature = "portable-lanes",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    variant!(portable_32, Portable<32>, 32, nr portable_32_nr, bd portable_32_bd);
    #[cfg(target_arch = "aarch64")]
    variant!(neon_16, Neon<4>, 16, nr neon_16_nr, bd neon_16_bd);
    #[cfg(target_arch = "aarch64")]
    variant!(neon_32, Neon<8>, 32, nr neon_32_nr, bd neon_32_bd);
    #[cfg(target_arch = "aarch64")]
    variant!(neon_8, Neon<2>, 8, nr neon_8_nr, bd neon_8_bd);
    variant!(sse2_16, Sse2x4, 16, "sse2", sse2_16_inner, nr sse2_16_nr, sse2_16_nr_inner, bd sse2_16_bd, sse2_16_bd_inner);
    variant!(avx2_16, Avx2x2, 16, "avx2", avx2_16_inner, nr avx2_16_nr, avx2_16_nr_inner, bd avx2_16_bd, avx2_16_bd_inner);
    variant!(avx2_8, Avx2x1, 8, "avx2", avx2_8_inner, nr avx2_8_nr, avx2_8_nr_inner, bd avx2_8_bd, avx2_8_bd_inner);
    variant!(avx512_16, Avx512<1>, 16, "avx512f", avx512_16_inner, nr avx512_16_nr, avx512_16_nr_inner, bd avx512_16_bd, avx512_16_bd_inner);
    variant!(avx512_32, Avx512<2>, 32, "avx512f", avx512_32_inner, nr avx512_32_nr, avx512_32_nr_inner, bd avx512_32_bd, avx512_32_bd_inner);
}

/// Lane-kernel variants by name: "avx512x32", "avx512x16", "avx2x16", "avx2x8", "sse2x16",
/// "neon16", "neon32", "neon8", "portable16", "portable32".  `None` if unknown or the CPU lacks
/// the instruction set.
pub fn batch_variant(name: &str) -> Option<(BatchFn, usize)> {
    #[cfg(target_arch = "x86_64")]
    {
        let avx2 = std::is_x86_feature_detected!("avx2");
        let avx512 = std::is_x86_feature_detected!("avx512f");
        match name {
            "sse2x16" => return Some((variants::sse2_16, 16)),
            "avx2x16" if avx2 => return Some((variants::avx2_16, 16)),
            "avx2x8" if avx2 => return Some((variants::avx2_8, 8)),
            "avx512x16" if avx512 => return Some((variants::avx512_16, 16)),
            "avx512x32" if avx512 => return Some((variants::avx512_32, 32)),
            _ => {}
        }
    }
    #[cfg(target_arch = "aarch64")]
    match name {
        "neon16" => return Some((variants::neon_16, 16)),
        "neon32" => return Some((variants::neon_32, 32)),
        "neon8" => return Some((variants::neon_8, 8)),
        _ => {}
    }
    #[cfg(any(
        feature = "portable-lanes",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    match name {
        "portable16" => return Some((variants::portable_16, 16)),
        "portable32" => return Some((variants::portable_32, 32)),
        _ => {}
    }
    let _ = name;
    None
}

/// Per-lane-tune (NR leaf) entry of a lane-kernel variant (same names as `batch_variant`).
pub fn nr_batch_variant(name: &str) -> Option<(NrBatchFn, usize)> {
    #[cfg(target_arch = "x86_64")]
    {
        let avx2 = std::is_x86_feature_detected!("avx2");
        let avx512 = std::is_x86_feature_detected!("avx512f");
        match name {
            "sse2x16" => return Some((variants::sse2_16_nr, 16)),
            "avx2x16" if avx2 => return Some((variants::avx2_16_nr, 16)),
            "avx2x8" if avx2 => return Some((variants::avx2_8_nr, 8)),
            "avx512x16" if avx512 => return Some((variants::avx512_16_nr, 16)),
            "avx512x32" if avx512 => return Some((variants::avx512_32_nr, 32)),
            _ => {}
        }
    }
    #[cfg(target_arch = "aarch64")]
    match name {
        "neon16" => return Some((variants::neon_16_nr, 16)),
        "neon32" => return Some((variants::neon_32_nr, 32)),
        "neon8" => return Some((variants::neon_8_nr, 8)),
        _ => {}
    }
    #[cfg(any(
        feature = "portable-lanes",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    match name {
        "portable16" => return Some((variants::portable_16_nr, 16)),
        "portable32" => return Some((variants::portable_32_nr, 32)),
        _ => {}
    }
    let _ = name;
    None
}

/// Bounded runner of a lane-kernel variant (same names as `batch_variant`; 2026-09-30au).
pub fn bounded_variant(name: &str) -> Option<(BoundedFn, usize)> {
    #[cfg(target_arch = "x86_64")]
    {
        let avx2 = std::is_x86_feature_detected!("avx2");
        let avx512 = std::is_x86_feature_detected!("avx512f");
        match name {
            "sse2x16" => return Some((variants::sse2_16_bd, 16)),
            "avx2x16" if avx2 => return Some((variants::avx2_16_bd, 16)),
            "avx2x8" if avx2 => return Some((variants::avx2_8_bd, 8)),
            "avx512x16" if avx512 => return Some((variants::avx512_16_bd, 16)),
            "avx512x32" if avx512 => return Some((variants::avx512_32_bd, 32)),
            _ => {}
        }
    }
    #[cfg(target_arch = "aarch64")]
    match name {
        "neon16" => return Some((variants::neon_16_bd, 16)),
        "neon32" => return Some((variants::neon_32_bd, 32)),
        "neon8" => return Some((variants::neon_8_bd, 8)),
        _ => {}
    }
    #[cfg(any(
        feature = "portable-lanes",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    match name {
        "portable16" => return Some((variants::portable_16_bd, 16)),
        "portable32" => return Some((variants::portable_32_bd, 32)),
        _ => {}
    }
    let _ = name;
    None
}

/// A batch runner and its lane width.
pub type Runner<F> = (F, usize);

/// NR leaf runner of the active variant plus its half-width companion for small batches.
pub fn active_nr_variant() -> (Runner<NrBatchFn>, Option<Runner<NrBatchFn>>) {
    let (name, _, _) = active_variant();
    let full = nr_batch_variant(name).expect("active variant has an NR entry");
    let half = match name {
        "avx512x32" => nr_batch_variant("avx512x16"),
        "neon32" => nr_batch_variant("neon16"),
        "portable32" => nr_batch_variant("portable16"),
        _ => None,
    };
    (full, half)
}

/// Bounded runner of the active variant plus its half-width companion (2026-10-01aw).
pub fn active_bounded_variant() -> (
    Runner<BoundedFn>,
    Option<Runner<BoundedFn>>,
    Option<Runner<BoundedFn>>,
) {
    let (name, _, w) = active_variant();
    let full = bounded_variant(name).expect("active variant has a bounded entry");
    let half = match name {
        "avx512x32" => bounded_variant("avx512x16"),
        "neon32" => bounded_variant("neon16"),
        "portable32" => bounded_variant("portable16"),
        _ => None,
    };
    let quarter = if w > 8 {
        bounded_variant(QUARTER)
    } else {
        None
    };
    (full, half, quarter)
}

/// The 8-lane kernel of the build's architecture: small batches of a wider kernel run on it
/// (results are identical for every width).
#[cfg(target_arch = "aarch64")]
const QUARTER: &str = "neon8";
#[cfg(not(target_arch = "aarch64"))]
const QUARTER: &str = "avx2x8";

/// Every variant this CPU can run (fastest first).
pub fn available_variants() -> Vec<&'static str> {
    [
        "avx512x32",
        "avx512x16",
        "avx2x16",
        "avx2x8",
        "sse2x16",
        "neon16",
        "neon32",
        "neon8",
        "portable16",
        "portable32",
    ]
    .into_iter()
    .filter(|n| batch_variant(n).is_some())
    .collect()
}

static DEFAULT_VARIANT: std::sync::OnceLock<(&'static str, BatchFn, usize)> =
    std::sync::OnceLock::new();
static OVERRIDE: std::sync::RwLock<Option<(&'static str, BatchFn, usize)>> =
    std::sync::RwLock::new(None);

/// Force a lane-kernel variant for this process (tests / benchmarks); `None` restores the
/// default.  Returns false if the variant is unknown or unsupported by this CPU.
pub fn set_variant(name: Option<&str>) -> bool {
    let mut o = OVERRIDE.write().unwrap_or_else(|e| e.into_inner());
    match name {
        None => {
            *o = None;
            true
        }
        Some(n) => match available_variants().into_iter().find(|v| *v == n) {
            Some(v) => {
                let (f, w) = batch_variant(v).unwrap();
                *o = Some((v, f, w));
                true
            }
            None => false,
        },
    }
}

/// The lane kernel in use (override, else default).
pub fn active_variant() -> (&'static str, BatchFn, usize) {
    if let Some(v) = *OVERRIDE.read().unwrap_or_else(|e| e.into_inner()) {
        return v;
    }
    default_variant()
}

/// The lane kernel used by default: CSR2_LANES=<variant> if set and available, else the
/// widest instruction set of this CPU (AVX-512 > AVX2 > SSE2; NEON on AArch64; portable).
pub fn default_variant() -> (&'static str, BatchFn, usize) {
    *DEFAULT_VARIANT.get_or_init(|| {
        let names = available_variants();
        if let Ok(want) = std::env::var("CSR2_LANES")
            && let Some(n) = names.iter().find(|n| **n == want)
        {
            let (f, w) = batch_variant(n).unwrap();
            return (*n, f, w);
        }
        let n = names[0];
        let (f, w) = batch_variant(n).unwrap();
        (n, f, w)
    })
}

/// Races per lane batch of the lane kernel in use.
pub fn lane_width() -> usize {
    active_variant().2
}

/// Name of the lane kernel in use (instruction set x lanes).
pub fn isa() -> &'static str {
    active_variant().0
}

/// Run up to `lane_width()` races that share the frame clock; metric per race into `out`.
pub fn run_batch(
    car: &Car,
    tn: &Tune,
    states: &[State],
    ctls: &[Controls],
    dist: f64,
    maxt: f64,
    metric: i32,
    out: &mut [Option<f64>],
) {
    let (_, f, w) = active_variant();
    debug_assert!(states.len() == ctls.len() && states.len() == out.len() && states.len() <= w);
    f(car, tn, states, ctls, dist, maxt, metric, out)
}

/// One exact race from a state.
pub fn finish_scalar(
    mut s: State,
    car: &Car,
    tn: &Tune,
    ctl: &Controls,
    dist: f64,
    maxt: f64,
) -> State {
    if !s.finished {
        kernel::run(&mut s, car, tn, ctl, dist, maxt, -1);
    }
    s
}

/// Controls from a control vector with presence flags (the NOS slot is `nos_slot`): shift
/// frames sorted and de-duplicated, like `build_controls` in native_sparse.c.
pub fn build_controls(
    vals: &[i32],
    present: &[bool],
    nos_slot: usize,
    frame_count: i32,
) -> Result<Controls, String> {
    let mut tmp = [0; MAX_SHIFTS];
    let mut len = 0;
    for i in 0..vals.len() {
        if i == nos_slot || !present[i] {
            continue;
        }
        if len >= MAX_SHIFTS {
            return Err("too many shifts".into());
        }
        tmp[len] = vals[i];
        len += 1;
    }
    let nos = if nos_slot < vals.len() && present[nos_slot] {
        Some(vals[nos_slot])
    } else {
        None
    };
    Controls::new(&tmp[..len], nos, frame_count)
}

/// sweep(base, vary, cands): the goal metric of `base` with positions `vary` replaced by each
/// candidate tuple (None allowed only in the NOS slot, the last position).  Every candidate
/// shares the exact trajectory of `base` with the varied controls removed up to its earliest
/// varied frame (controls at frame x only affect frames >= x).
pub struct SweepInput<'a> {
    pub base: &'a [Option<i32>],
    pub vary: &'a [usize],
    pub cands: &'a [Vec<Option<i32>>],
}

#[cfg(test)]
mod control_storage_tests {
    use super::*;

    #[test]
    fn stack_controls_match_sorted_vector_reference() {
        let mut seed = 19u64;
        for len in 0..=MAX_SHIFTS {
            for _ in 0..100 {
                let mut shifts = Vec::new();
                for _ in 0..len {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    shifts.push(((seed >> 32) % 40) as i32 - 10);
                }
                let mut expected = shifts.clone();
                expected.sort_unstable();
                expected.dedup();
                for nos in [None, Some(-1), Some(0), Some(200)] {
                    let direct = Controls::new(&shifts, nos, 1000).unwrap();
                    assert_eq!(direct.shifts(), expected);
                    assert!(direct.shifts[direct.nshifts..].iter().all(|v| *v == 0));
                    assert_eq!(direct.nos_frame, nos.unwrap_or(-1));
                    let mut vals = shifts.clone();
                    vals.push(nos.unwrap_or(-1));
                    let mut present = vec![true; len];
                    present.push(nos.is_some());
                    let built = build_controls(&vals, &present, len, 1000).unwrap();
                    assert_eq!(built.shifts(), expected);
                    assert_eq!(built.nos_frame, direct.nos_frame);
                    for i in (0..len).step_by(2) {
                        present[i] = false;
                    }
                    let mut filtered: Vec<_> = shifts
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| present[*i])
                        .map(|(_, v)| *v)
                        .collect();
                    filtered.sort_unstable();
                    filtered.dedup();
                    assert_eq!(
                        build_controls(&vals, &present, len, 1000).unwrap().shifts(),
                        filtered
                    );
                }
            }
        }
        assert!(Controls::new(&[0; MAX_SHIFTS + 1], None, 1).is_err());
        assert!(
            build_controls(
                &[0; MAX_SHIFTS + 1],
                &[true; MAX_SHIFTS + 1],
                MAX_SHIFTS + 1,
                1
            )
            .is_err()
        );
    }
}

struct Item {
    start: i32,
    idx: usize,
    ctl: Controls,
}

/// First frame at which the effective control events of `a` and `b` differ (2026-09-30as);
/// `i32::MAX` if they never do.  The kernel reads controls only through events at the current
/// frame (a shift at frame f, the NOS input at frame f, and the shared input window
/// `frame_count`), so the state at the start of frame F depends only on events before F: two
/// races whose events before F coincide are bit-identical at F.  Conservative where it cannot
/// matter (a shift outside the input window still counts as an event).
fn first_diff(a: &Controls, b: &Controls) -> i32 {
    if a.frame_count != b.frame_count {
        return 0;
    }
    let (sa, sb) = (&a.shifts[..a.nshifts], &b.shifts[..b.nshifts]);
    let (mut i, mut j) = (0usize, 0usize);
    let mut d = i32::MAX;
    // negative frames never fire (the shift cursor skips them at frame 0)
    while i < sa.len() && sa[i] < 0 {
        i += 1;
    }
    while j < sb.len() && sb[j] < 0 {
        j += 1;
    }
    while i < sa.len() && j < sb.len() {
        if sa[i] == sb[j] {
            i += 1;
            j += 1;
        } else {
            d = sa[i].min(sb[j]);
            break;
        }
    }
    if d == i32::MAX {
        if i < sa.len() {
            d = sa[i];
        } else if j < sb.len() {
            d = sb[j];
        }
    }
    let (na, nb) = (a.nos_frame.max(-1), b.nos_frame.max(-1));
    if na != nb {
        let n = if na < 0 {
            nb
        } else if nb < 0 {
            na
        } else {
            na.min(nb)
        };
        d = d.min(n);
    }
    d
}

/// Time-ordered control events (frame * 2, NOS + 1), padded: candidates sorted by this key share
/// the longest common event prefix with their neighbours (2026-09-30as).
fn event_key(c: &Controls) -> [i64; MAX_SHIFTS + 1] {
    let mut k = [i64::MAX; MAX_SHIFTS + 1];
    let mut n = 0;
    for &f in &c.shifts[..c.nshifts] {
        if f >= 0 {
            k[n] = 2 * f as i64;
            n += 1;
        }
    }
    if c.nos_frame >= 0 {
        k[n] = 2 * c.nos_frame as i64 + 1;
        n += 1;
    }
    k[..n].sort_unstable();
    k
}

/// Frame up to which every candidate of a batch shares its race (`first_diff` with the first).
fn batch_divergence(chunk: &[Item]) -> i32 {
    let c0 = &chunk[0].ctl;
    chunk[1..]
        .iter()
        .map(|it| first_diff(c0, &it.ctl))
        .min()
        .unwrap_or(i32::MAX)
}

/// The state at frame `d` of the race under controls `c` (2026-09-30as), from the latest valid
/// snapshot (a state at frame f of a race whose events before f equal c's) or else from `root`
/// (the prefix checkpoint at frame `s`, valid for every candidate of the sweep).  Snapshots are
/// recorded at each of c's event frames passed and at `d`.
#[allow(clippy::too_many_arguments)]
fn advance_shared(
    snaps: &mut Vec<(i32, Controls, State)>,
    root: State,
    s: i32,
    c: &Controls,
    d: i32,
    car: &Car,
    tn: &Tune,
    dist: f64,
    maxt: f64,
) -> State {
    let mut best: Option<(i32, State)> = None;
    for (f, sc, st) in snaps.iter().rev() {
        if *f <= d && *f >= s && first_diff(sc, c) >= *f && best.as_ref().is_none_or(|b| *f > b.0) {
            best = Some((*f, *st));
            if *f == d {
                break;
            }
        }
    }
    let (f0, mut st) = best.unwrap_or((s, root));
    if st.finished || f0 >= d {
        return st;
    }
    // event frames of c in (f0, d): snapshot the shared state right before each
    let mut evs: Vec<i32> = c.shifts[..c.nshifts]
        .iter()
        .copied()
        .filter(|&e| e > f0 && e < d)
        .collect();
    if c.nos_frame > f0 && c.nos_frame < d {
        evs.push(c.nos_frame);
    }
    evs.sort_unstable();
    evs.dedup();
    for e in evs.into_iter().chain(std::iter::once(d)) {
        if st.finished {
            break;
        }
        kernel::run(&mut st, car, tn, c, dist, maxt, e);
        if st.finished {
            break;
        }
        if snaps.len() >= 256 {
            snaps.drain(..128);
        }
        snaps.push((e, *c, st));
    }
    st
}

pub fn sweep(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    inp: &SweepInput,
    frame_count: i32,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    mode: Mode,
) -> Result<Vec<Option<f64>>, String> {
    let (name, f, w) = active_variant();
    sweep_impl(
        car,
        tn,
        pre,
        inp,
        frame_count,
        dist,
        maxt,
        metric,
        threads,
        mode,
        (f, w),
        half_variant(name),
    )
}

/// Narrower companion of a lane kernel for partly filled tail batches (2026-09-29am).  Every
/// variant computes bit-identical per-lane results (golden-tested), so the choice only changes
/// cost: a tail of at most `w/2` races runs on the half-width kernel.
pub fn half_variant(name: &str) -> Option<(BatchFn, usize)> {
    match name {
        "avx512x32" => batch_variant("avx512x16"),
        "neon32" => batch_variant("neon16"),
        "portable32" => batch_variant("portable16"),
        _ => None,
    }
}

/// `sweep` with an explicit lane-batch runner (benchmarks / tests of kernel variants).
pub fn sweep_with(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    inp: &SweepInput,
    frame_count: i32,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    mode: Mode,
    runner: (BatchFn, usize),
) -> Result<Vec<Option<f64>>, String> {
    sweep_impl(
        car,
        tn,
        pre,
        inp,
        frame_count,
        dist,
        maxt,
        metric,
        threads,
        mode,
        runner,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn sweep_impl(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    inp: &SweepInput,
    frame_count: i32,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    mode: Mode,
    runner: (BatchFn, usize),
    tail: Option<(BatchFn, usize)>,
) -> Result<Vec<Option<f64>>, String> {
    let out = sweep_core(
        car,
        tn,
        pre,
        inp,
        frame_count,
        dist,
        maxt,
        metric,
        threads,
        mode,
        runner,
        tail,
        None,
    )?;
    if guard_verify() {
        // every candidate once more from the green state with the scalar reference
        let n = inp.base.len();
        for (cand, got) in inp.cands.iter().zip(&out) {
            let mut full: Vec<Option<i32>> = inp.base.to_vec();
            for (k, x) in cand.iter().enumerate() {
                full[inp.vary[k]] = *x;
            }
            let shifts: Vec<i32> = full[..n - 1].iter().map(|x| x.unwrap()).collect();
            let ctl = Controls::new(&shifts, full[n - 1], frame_count)?;
            let mut st = State::init(car, tn, pre);
            kernel::run(&mut st, car, tn, &ctl, dist, maxt, -1);
            let want = st.metric_value(metric);
            GUARD_VERIFIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if want.map(f64::to_bits) != got.as_ref().ok().copied().flatten().map(f64::to_bits) {
                panic!("guard verify (sweep): scalar {want:?} sweep {got:?} controls {full:?}");
            }
        }
    }
    Ok(out
        .into_iter()
        .map(|r| r.expect("unbounded sweeps never abandon"))
        .collect())
}

/// Mid-race abandonment parameters of a bounded sweep (2026-09-30au).
#[derive(Clone, Copy)]
struct Bnd<'a> {
    bound: &'a crate::tuneproof::RaceBound,
    cutoff: f64,
    /// the sweep has already tried every candidate's schedule bound at its start frame
    judged: bool,
    /// the schedule bound is not worth trying in this sweep (`payoff_gate`): cheap bound only
    no_tied: bool,
    full: (BoundedFn, usize),
    half: Option<(BoundedFn, usize)>,
    /// 8-lane runner for small batches and the last compaction step (2026-10-01aw)
    quarter: Option<(BoundedFn, usize)>,
}

/// `sweep` with mid-race abandonment (2026-09-30au).  Candidates race exactly as in `sweep`
/// (same batching, shared prefixes and per-lane arithmetic, so a finished candidate's value is
/// identical), but the lane runner checks unfinished lanes against `bound` (a valid lower bound for
/// this race under the lane's own controls) and drops a lane once its bound reaches `cutoff`.
/// Returns per candidate the exact metric (`Ok`) or the bound that ruled it out (`Err(lb)`,
/// `lb >= cutoff`).
#[allow(clippy::too_many_arguments)]
pub fn sweep_bounded(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    inp: &SweepInput,
    frame_count: i32,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    bound: &crate::tuneproof::RaceBound,
    cutoff: f64,
) -> Result<Vec<Result<Option<f64>, f64>>, String> {
    let (name, f, w) = active_variant();
    let full = bounded_variant(name).ok_or_else(|| "no bounded lane runner".to_string())?;
    let half = match name {
        "avx512x32" => bounded_variant("avx512x16"),
        "neon32" => bounded_variant("neon16"),
        "portable32" => bounded_variant("portable16"),
        _ => None,
    };
    let quarter = if w > 8 {
        bounded_variant(QUARTER)
    } else {
        None
    };
    let bnd = Bnd {
        bound,
        cutoff,
        judged: false,
        no_tied: false,
        full,
        half,
        quarter,
    };
    sweep_core(
        car,
        tn,
        pre,
        inp,
        frame_count,
        dist,
        maxt,
        metric,
        threads,
        Mode::Lanes,
        (f, w),
        half_variant(name),
        Some(bnd),
    )
}

/// `sweep_bounded` with explicit runners (tests of every lane variant).
#[allow(clippy::too_many_arguments)]
pub fn sweep_bounded_with(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    inp: &SweepInput,
    frame_count: i32,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    bound: &crate::tuneproof::RaceBound,
    cutoff: f64,
    runner: (BatchFn, usize),
    bounded: (BoundedFn, usize),
) -> Result<Vec<Result<Option<f64>, f64>>, String> {
    let bnd = Bnd {
        bound,
        cutoff,
        judged: false,
        no_tied: false,
        full: bounded,
        half: None,
        quarter: None,
    };
    sweep_core(
        car,
        tn,
        pre,
        inp,
        frame_count,
        dist,
        maxt,
        metric,
        threads,
        Mode::Lanes,
        runner,
        None,
        Some(bnd),
    )
}

#[allow(clippy::too_many_arguments)]
fn sweep_core(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    inp: &SweepInput,
    frame_count: i32,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    mode: Mode,
    runner: (BatchFn, usize),
    tail: Option<(BatchFn, usize)>,
    bnd: Option<Bnd>,
) -> Result<Vec<Result<Option<f64>, f64>>, String> {
    let n = inp.base.len();
    if !(1..=MAX_SHIFTS + 1).contains(&n) {
        return Err("bad control count".into());
    }
    if !State::frames_fit(car, 0, maxt) {
        return Err("max_time too large for the frame counter".into());
    }
    let nos_slot = n - 1;
    let mut base = [-1i32; MAX_SHIFTS + 1];
    let mut bpres = [false; MAX_SHIFTS + 1];
    for (i, x) in inp.base.iter().enumerate() {
        match x {
            None if i != nos_slot => return Err("only nos may be None".into()),
            None => {}
            Some(v) => {
                base[i] = *v;
                bpres[i] = true;
            }
        }
    }
    let nv = inp.vary.len();
    if nv < 1 || nv > n {
        return Err("bad vary".into());
    }
    if inp.vary.iter().any(|&k| k >= n) {
        return Err("vary index".into());
    }
    // prefix controls: base with every varied control removed
    let mut pp = bpres;
    for &k in inp.vary {
        pp[k] = false;
    }
    let pctl = if car.shift_guard > 0 {
        // Shift margin: a shift input counts before its frame (while one is still to come the
        // gear is left early), so the varied shifts stay in the prefix controls, after every
        // frame of the race - the same number of inputs to come as in each candidate.
        let mut late = base;
        for (j, &k) in inp.vary.iter().enumerate() {
            if k != nos_slot {
                late[k] = i32::MAX - 1 - j as i32;
                pp[k] = true;
            }
        }
        build_controls(&late[..n], &pp[..n], nos_slot, frame_count)?
    } else {
        build_controls(&base[..n], &pp[..n], nos_slot, frame_count)?
    };
    let mut items: Vec<Item> = Vec::with_capacity(inp.cands.len());
    for (c, cand) in inp.cands.iter().enumerate() {
        if cand.len() != nv {
            return Err("candidate arity".into());
        }
        let mut vals = base;
        let mut pres = bpres;
        let mut start = i32::MAX;
        for (k, x) in cand.iter().enumerate() {
            let slot = inp.vary[k];
            match x {
                None if slot != nos_slot => return Err("only nos may be None".into()),
                None => {
                    pres[slot] = false;
                    vals[slot] = -1;
                }
                Some(v) => {
                    vals[slot] = *v;
                    pres[slot] = true;
                    if *v < start {
                        start = *v;
                    }
                }
            }
        }
        // frames < 0 behave like "before the race": start from the green state
        let start = if start == i32::MAX {
            i32::MAX
        } else {
            start.max(0)
        };
        let ctl = build_controls(&vals[..n], &pres[..n], nos_slot, frame_count)?;
        items.push(Item { start, idx: c, ctl });
    }
    items.sort_by(|a, b| a.start.cmp(&b.start).then(a.idx.cmp(&b.idx)));
    let init = State::init(car, tn, pre);
    let mut out: Vec<Result<Option<f64>, f64>> = vec![Ok(None); items.len()];
    PRUNE_STATS[if bnd.is_some() { 3 } else { 2 }]
        .fetch_add(items.len() as u64, std::sync::atomic::Ordering::Relaxed);
    // 2026-10-06: before any batch is formed, every candidate's schedule bound at the prefix
    // state of its own start frame (the exact state of that candidate there: the prefix carries
    // no varied control before it).  A candidate whose bound reaches the cutoff is answered by
    // the bound and takes no part in the batches, so the lanes are filled with the candidates
    // that have to be raced.
    let mut judged = false;
    let mut no_tied = false;
    // the judge's prefix states, reused for the batch checkpoints below
    let mut judge_cp: Vec<(i32, State)> = Vec::new();
    if let (Mode::Lanes, Some(b)) = (mode, bnd.as_ref()) {
        if tied_enabled() && b.cutoff.is_finite() && !items.is_empty() {
            no_tied = !crate::tuneproof::payoff_gate(&b.bound.policy.judge);
        }
        if tied_enabled() && b.cutoff.is_finite() && !items.is_empty() && !no_tied {
            use std::sync::atomic::Ordering::Relaxed;
            // prefix states at the distinct start frames (items are sorted by start)
            let mut pre_cp: Vec<(i32, State)> = Vec::new();
            let mut pst = init;
            for it in &items {
                if it.start == i32::MAX {
                    break;
                }
                if pre_cp.last().is_some_and(|x| x.0 == it.start) {
                    continue;
                }
                if !pst.finished && pst.frame_index < it.start {
                    kernel::run(&mut pst, car, tn, &pctl, dist, maxt, it.start);
                }
                pre_cp.push((it.start, pst));
            }
            let h = b.bound.tied_handle();
            let judge = |sch: &mut crate::tuneproof::Schedule, it: &Item| -> Option<f64> {
                let st0 = if it.start == i32::MAX || it.start == 0 {
                    init
                } else {
                    let k = pre_cp.binary_search_by(|x| x.0.cmp(&it.start)).ok()?;
                    pre_cp[k].1
                };
                if st0.finished {
                    return None;
                }
                b.bound.schedule_from_into(&st0, &it.ctl, sch);
                let lb = b.bound.tied_lb(&h, &st0, sch, b.cutoff);
                (lb >= b.cutoff).then_some(lb)
            };
            let verdict: Vec<Option<f64>> = if threads > 1 && items.len() >= 1024 {
                pool::run(threads, || {
                    items
                        .par_iter()
                        .with_min_len(128)
                        .map_init(crate::tuneproof::Schedule::default, |sch, it| {
                            judge(sch, it)
                        })
                        .collect()
                })
            } else {
                let mut sch = crate::tuneproof::Schedule::default();
                items.iter().map(|it| judge(&mut sch, it)).collect()
            };
            judged = true;
            judge_cp = pre_cp;
            let dropped = verdict.iter().filter(|v| v.is_some()).count() as u64;
            crate::tuneproof::payoff_note(&b.bound.policy.judge, items.len() as u64, dropped);
            TIED_STATS[0].fetch_add(items.len() as u64, Relaxed);
            if dropped != 0 {
                for (it, v) in items.iter().zip(&verdict) {
                    if let Some(lb) = v {
                        out[it.idx] = Err(*lb);
                    }
                }
                let mut k = 0usize;
                items.retain(|_| {
                    k += 1;
                    verdict[k - 1].is_none()
                });
                TIED_STATS[1].fetch_add(dropped, Relaxed);
                TIED_STATS[2].fetch_add(dropped, Relaxed);
                PRUNE_STATS[1].fetch_add(dropped, Relaxed);
            }
        }
    }
    let bnd = bnd.map(|mut b| {
        b.judged = judged;
        b.no_tied = no_tied;
        b
    });
    match mode {
        Mode::Scalar => {
            // literal port of the serial C path: one incrementally advanced prefix state
            let mut pst = init;
            for it in &items {
                if it.start != i32::MAX && !pst.finished && pst.frame_index < it.start {
                    kernel::run(&mut pst, car, tn, &pctl, dist, maxt, it.start);
                }
                let st = if it.start == i32::MAX { init } else { pst };
                out[it.idx] =
                    Ok(finish_scalar(st, car, tn, &it.ctl, dist, maxt).metric_value(metric));
            }
        }
        Mode::Lanes => {
            let (batch_fn, w0) = runner;
            // 2026-09-30ao: with spare threads (a serial chain on a many-core machine) use half-width
            // batches to double the parallel tasks; per-lane results are identical for every width.
            let (batch_fn, w) = match tail {
                Some((tf, tw))
                    if pool::split_enabled()
                        && threads >= 4
                        && items.len() > tw
                        && pool::has_spare(threads)
                        && 2 * items.len().div_ceil(w0) <= threads =>
                {
                    (tf, tw)
                }
                _ => (batch_fn, w0),
            };
            // Batches of w consecutive items (sorted by start).  Candidates without a varied
            // control present run from the green state (their controls from frame 0 on).
            // 2026-10-01aw: batches of at most 8 races on the 8-lane kernel (production runners only)
            let quarter = if tail.is_some() && w > 8 {
                batch_variant(QUARTER)
            } else {
                None
            };
            let pick = |len: usize| match (quarter, tail) {
                (Some((qf, qw)), _) if len <= qw => qf,
                (_, Some((tf, tw))) if len <= tw => tf,
                _ => batch_fn,
            };
            let mut batches: Vec<(i32, &[Item], BatchFn)> = Vec::new();
            let split = items
                .iter()
                .position(|it| it.start == i32::MAX)
                .unwrap_or(items.len());
            if inp.vary.len() >= 2 {
                // 2026-09-30as: multi-control candidates grouped by their time-ordered control
                // events, so a batch shares the longest common race prefix (see `batch_divergence`).
                // Batch composition never changes a lane's value; the batch starts at its earliest
                // candidate start (the prefix checkpoint there is valid for every candidate).
                let (head, tail) = items.split_at_mut(split);
                head.sort_by_cached_key(|it| (event_key(&it.ctl), it.idx));
                tail.sort_by_cached_key(|it| (event_key(&it.ctl), it.idx));
            }
            let items = &items[..];
            for chunk in items[..split].chunks(w) {
                let s = chunk.iter().map(|it| it.start).min().unwrap_or(0);
                batches.push((s, chunk, pick(chunk.len())));
            }
            for chunk in items[split..].chunks(w) {
                batches.push((0, chunk, pick(chunk.len())));
            }
            // prefix checkpoints at every batch start (one pass along the prefix trajectory)
            let mut starts: Vec<i32> = batches.iter().map(|b| b.0).collect();
            starts.sort_unstable();
            starts.dedup();
            let mut checkpoints: Vec<(i32, State)> = Vec::with_capacity(starts.len());
            // (2026-10-06: the judge already walked this prefix to every candidate start; the
            // same incremental pass, so the same states)
            let reuse = !judge_cp.is_empty()
                && starts
                    .iter()
                    .all(|&s| s == 0 || judge_cp.binary_search_by(|x| x.0.cmp(&s)).is_ok());
            let mut pst = init;
            for &s in &starts {
                if reuse {
                    if s != 0 {
                        let k = judge_cp
                            .binary_search_by(|x| x.0.cmp(&s))
                            .expect("judge checkpoint");
                        checkpoints.push((s, judge_cp[k].1));
                    } else {
                        checkpoints.push((s, init));
                    }
                    continue;
                }
                if !pst.finished && pst.frame_index < s {
                    kernel::run(&mut pst, car, tn, &pctl, dist, maxt, s);
                }
                checkpoints.push((s, pst));
            }
            let cp = |s: i32| -> State {
                if s == 0 {
                    return init;
                }
                let k = checkpoints
                    .binary_search_by(|x| x.0.cmp(&s))
                    .expect("checkpoint");
                checkpoints[k].1
            };
            // 2026-09-30as: a batch's lanes start where its candidates' controls first differ
            // (`batch_divergence`), not at the batch start `s`: the shared stretch is raced once by
            // the scalar kernel (bit-identical per lane), chained through snapshots so consecutive
            // batches with a common control prefix continue incrementally.  Multi-control sweeps
            // (`fine`: 9^5 offsets in lexicographic order) share long prefixes; single-control
            // sweeps have divergence == s and run exactly as before.  Batches are split into
            // contiguous segments (each chains its own snapshots) so the scalar work stays parallel.
            let nseg = if threads <= 1 {
                1
            } else {
                batches.len().min(4 * threads).max(1)
            };
            let per = batches.len().div_ceil(nseg.max(1)).max(1);
            let segments: Vec<&[(i32, &[Item], BatchFn)]> = batches.chunks(per).collect();
            let run_segment = |seg: &&[(i32, &[Item], BatchFn)]| {
                let mut snaps: Vec<(i32, Controls, State)> = Vec::new();
                let mut res: Vec<(usize, Result<Option<f64>, f64>)> = Vec::new();
                for (s, chunk, batch_fn) in seg.iter() {
                    let c0 = chunk[0].ctl;
                    let d = batch_divergence(chunk);
                    let st = if d > *s && d != i32::MAX {
                        advance_shared(&mut snaps, cp(*s), *s, &c0, d, car, tn, dist, maxt)
                    } else if d == i32::MAX {
                        // every candidate of the batch has the same effective controls
                        let mut st =
                            advance_shared(&mut snaps, cp(*s), *s, &c0, *s, car, tn, dist, maxt);
                        if !st.finished {
                            kernel::run(&mut st, car, tn, &c0, dist, maxt, -1);
                        }
                        st
                    } else {
                        cp(*s)
                    };
                    let mut vals: Vec<Result<Option<f64>, f64>> = vec![Ok(None); chunk.len()];
                    if st.finished {
                        let m = st.metric_value(metric);
                        vals.iter_mut().for_each(|v| *v = Ok(m));
                    } else if let Some(b) = bnd {
                        bounded_batch(car, tn, st, chunk, dist, maxt, metric, &b, &mut vals);
                    } else {
                        let mut v = vec![None; chunk.len()];
                        let states: Vec<State> = vec![st; chunk.len()];
                        let ctls: Vec<Controls> = chunk.iter().map(|it| it.ctl).collect();
                        batch_fn(car, tn, &states, &ctls, dist, maxt, metric, &mut v);
                        vals.iter_mut().zip(v).for_each(|(o, x)| *o = Ok(x));
                    }
                    res.extend(chunk.iter().map(|it| it.idx).zip(vals));
                }
                res
            };
            // A single segment cannot use another worker. Run it directly and
            // avoid the nested pool/iterator overhead on small control sweeps.
            // Keep segment boundaries and result order identical in both paths.
            let results: Vec<Vec<_>> = if segments.len() <= 1 {
                segments.iter().map(run_segment).collect()
            } else {
                pool::run(threads, || {
                    segments
                        .par_iter()
                        .with_max_len(1)
                        .map(run_segment)
                        .collect()
                })
            };
            for r in results {
                for (idx, v) in r {
                    out[idx] = v;
                }
            }
        }
    }
    // NaN metrics are "not reached" (as in the C module); NaN payloads are not reproducible
    for m in out.iter_mut().flatten() {
        *m = m.filter(|x| !x.is_nan());
    }
    Ok(out)
}

/// Race one batch with abandonment (2026-09-30au): full-width runner until at most half its
/// lanes are still racing, then the survivors continue on the half-width runner.  Allocation
/// free (batches have at most 32 lanes; schedule buffers come from a per-thread pool).
#[allow(clippy::too_many_arguments)]
fn bounded_batch(
    car: &Car,
    tn: &Tune,
    st: State,
    chunk: &[Item],
    dist: f64,
    maxt: f64,
    metric: i32,
    b: &Bnd,
    out: &mut [Result<Option<f64>, f64>],
) {
    let n = chunk.len();
    debug_assert!(n <= 32);
    let mut ctls = [chunk[0].ctl; 32];
    for (c, it) in ctls.iter_mut().zip(chunk) {
        *c = it.ctl;
    }
    let ctls = &ctls[..n];
    let mut check = BoundCheck::new(b.bound, b.cutoff, ctls, st.frame_index, car);
    if b.no_tied {
        check.tied_on = false;
    }
    let mut states = [st; 32];
    let mut ends = [LaneEnd::Racing; 32];
    // runners narrowest-last; a batch starts on the narrowest that holds it and moves its
    // surviving lanes to the next narrower runner once they fit (2026-10-01aw: 32 -> 16 -> 8).
    // Per-lane values are identical on every runner.
    let mut tiers: [(BoundedFn, usize); 3] = [b.full; 3];
    let mut nt = 0;
    for t in [Some(b.full), b.half, b.quarter].into_iter().flatten() {
        if nt == 0 || t.1 < tiers[nt - 1].1 {
            tiers[nt] = t;
            nt += 1;
        }
    }
    let mut lvl = 0;
    while lvl + 1 < nt && n <= tiers[lvl + 1].1 {
        lvl += 1;
    }
    // 2026-10-06: candidates whose schedule bound at the shared start state already reaches the
    // cutoff never take a lane; the batch then starts on the runner that fits the others
    let mut rest = [0usize; 32];
    let mut nr = 0usize;
    let judged = b.judged;
    for (i, end) in ends.iter_mut().enumerate().take(n) {
        // (already judged at its own start frame: the next attempt waits a check stride)
        let verdict = if judged {
            check.defer_tied(i, &st)
        } else {
            check.precheck(i, &st)
        };
        match verdict {
            Some(lb) => *end = LaneEnd::Dropped(lb),
            None => {
                rest[nr] = i;
                nr += 1;
            }
        }
    }
    lvl = 0;
    while lvl + 1 < nt && nr <= tiers[lvl + 1].1 {
        lvl += 1;
    }
    // 2026-10-06: the per-tier scratch arrays are set up once per batch; every tier overwrites
    // the first `nr` entries it uses (the runner writes each lane's `LaneEnd` before returning).
    let mut st2 = [st; 32];
    let mut ct2 = [ctls[0]; 32];
    let mut e2 = [LaneEnd::Racing; 32];
    while nr > 0 {
        let (f, _) = tiers[lvl];
        let exit_at = if lvl + 1 < nt { tiers[lvl + 1].1 } else { 0 };
        for k in 0..nr {
            st2[k] = states[rest[k]];
            ct2[k] = ctls[rest[k]];
        }
        f(
            car,
            tn,
            None,
            &mut st2[..nr],
            &ct2[..nr],
            &rest[..nr],
            dist,
            maxt,
            &mut check,
            exit_at,
            prune_fails(),
            &mut e2[..nr],
        );
        let mut m = 0;
        for k in 0..nr {
            let i = rest[k];
            ends[i] = e2[k];
            if matches!(e2[k], LaneEnd::Racing) {
                states[i] = st2[k];
                rest[m] = i;
                m += 1;
            }
        }
        nr = m;
        if nr == 0 {
            break;
        }
        lvl += 1;
        debug_assert!(
            lvl < nt,
            "the narrowest runner never hands back racing lanes"
        );
    }
    for (o, e) in out.iter_mut().zip(&ends[..n]) {
        *o = match *e {
            LaneEnd::Finished(s) => Ok(s.metric_value(metric)),
            LaneEnd::Dropped(lb) => Err(lb),
            LaneEnd::Racing => unreachable!("bounded runner returned a racing lane"),
        };
    }
}

/// Tuning knobs of the abandonment policy (env overrides for experiments): the check stride in
/// frames and the payoff factor (a race costs about this many bound checks).
fn prune_knobs() -> (i32, f64) {
    static K: std::sync::LazyLock<(i32, f64)> = std::sync::LazyLock::new(|| {
        let g = |k: &str, d: f64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(d)
        };
        (
            g("CSR2_PRUNE_STRIDE", 48.0) as i32,
            g("CSR2_PRUNE_PAYOFF", 10.0),
        )
    });
    *K
}

/// Failed checks per bounded round before the remaining due lanes are deferred (2026-09-30av).
fn prune_fails() -> usize {
    static K: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
        std::env::var("CSR2_PRUNE_FAILS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1)
    });
    *K
}
/// CSR2_PRUNE_GATE=1: the payoff-gated bucket policy of 29au instead of checking every round.
fn prune_gate() -> bool {
    static K: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_PRUNE_GATE").is_some());
    *K
}

/// Schedule-bound switch (2026-10-06; CSR2_NO_TIED=1 disables it for A/B runs).
pub fn tied_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_NO_TIED").is_none());
    *ON && !crate::kernel::weather_active()
}
/// Frames of waiting per second of gap between a failed schedule bound and the cutoff
/// (CSR2_TIED_RATE; scheduling only).
fn tied_rate() -> f64 {
    static K: std::sync::LazyLock<f64> = std::sync::LazyLock::new(|| {
        std::env::var("CSR2_TIED_RATE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8000.0)
    });
    *K
}
/// Schedule-bound attempts, drops, and drops before a lane was taken (CSR2_PRUNE_STATS).
pub static TIED_STATS: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Abandonment statistics (CSR2_PRUNE_STATS=1 prints them at exit; diagnostics only).
pub static PRUNE_STATS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

thread_local! {
    /// Reused control-schedule buffers of bounded batches (no allocation once warm).
    static SCHED_POOL: std::cell::RefCell<Vec<crate::tuneproof::Schedule>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Checks per bucket before its payoff is trusted, and the sampling period that keeps unprofitable
/// buckets measured.
const PRUNE_WARMUP: u64 = 128;
const PRUNE_RESAMPLE: u64 = 16;

/// Per-candidate check policy of a bounded batch (2026-09-30au).  Which frames are checked only
/// changes work, never a value: a lane is dropped only when its valid bound reaches the cutoff.
/// A check is spent only in race-fraction buckets where checks have paid off (drops x remaining
/// fraction x payoff >= checks), measured per search context; every `PRUNE_RESAMPLE`-th batch
/// checks every bucket so the statistics follow the search.
struct BoundCheck<'a> {
    bound: &'a crate::tuneproof::RaceBound,
    cutoff: f64,
    ctls: &'a [Controls],
    sched: Vec<crate::tuneproof::Schedule>,
    built: u32,
    next: [i32; 32],
    last: [(i32, f64); 32],
    stride: i32,
    /// frames per 5 % bucket of the incumbent's time
    bucket_frames: f64,
    /// buckets worth checking in this batch
    worth: u32,
    /// 2026-10-06: check statistics of this batch, added to the shared counters once when the
    /// batch ends (the shared atomics are written by every worker; per-check updates made their
    /// cache lines bounce between cores).  Statistics only steer which checks are spent.
    n_checks: u64,
    n_drops: u64,
    /// schedule-bound attempts / drops, the next frame it may be tried per candidate
    n_tied: u64,
    n_tied_drops: u64,
    n_pre_drops: u64,
    tied_on: bool,
    tied_h: Option<crate::tuneproof::TiedHandle>,
    tied_next: [i32; 32],
    /// frame and value of each candidate's last schedule bound
    tied_last: [(i32, f64); 32],
    frame_dt: f64,
    b_checks: [u32; 20],
    b_drops: [u32; 20],
}

impl<'a> BoundCheck<'a> {
    fn new(
        bound: &'a crate::tuneproof::RaceBound,
        cutoff: f64,
        ctls: &'a [Controls],
        start: i32,
        car: &Car,
    ) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let (stride, payoff) = prune_knobs();
        let pol = &bound.policy;
        let seq = pol.batches.fetch_add(1, Relaxed);
        let mut worth = 0u32;
        for b in 0..20 {
            let c = pol.checks[b].load(Relaxed);
            let d = pol.drops[b].load(Relaxed);
            let rem = 1.0 - (b as f64 + 0.5) / 20.0;
            if !prune_gate()
                || seq.is_multiple_of(PRUNE_RESAMPLE)
                || c < PRUNE_WARMUP
                || (d as f64) * rem * payoff >= c as f64
            {
                worth |= 1 << b;
            }
        }
        let bucket_frames = (cutoff / car.dt_d / 20.0).max(1.0);
        let n = ctls.len();
        let mut sched = SCHED_POOL.with(|p| std::mem::take(&mut *p.borrow_mut()));
        sched.resize_with(sched.len().max(n), Default::default);
        let mut me = BoundCheck {
            bound,
            cutoff,
            ctls,
            sched,
            built: 0,
            next: [i32::MAX; 32],
            last: [(-1, 0.0); 32],
            stride,
            bucket_frames,
            worth,
            n_checks: 0,
            n_drops: 0,
            n_tied: 0,
            n_tied_drops: 0,
            n_pre_drops: 0,
            tied_on: tied_enabled(),
            tied_h: None,
            tied_next: [i32::MIN; 32],
            tied_last: [(-1, 0.0); 32],
            frame_dt: car.dt_d,
            b_checks: [0; 20],
            b_drops: [0; 20],
        };
        let first = me.gate(start + 1);
        me.next = [first; 32];
        me
    }

    /// The first frame >= `f` inside a bucket worth checking (`i32::MAX` if none).
    fn gate(&self, f: i32) -> i32 {
        let b = ((f as f64) / self.bucket_frames) as usize;
        if b >= 20 {
            return i32::MAX;
        }
        if self.worth & (1 << b) != 0 {
            return f;
        }
        let rest = self.worth >> b;
        if rest == 0 {
            return i32::MAX;
        }
        let nb = b + rest.trailing_zeros() as usize;
        ((nb as f64) * self.bucket_frames).ceil() as i32
    }
}

impl Drop for BoundCheck<'_> {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.n_checks != 0 {
            PRUNE_STATS[0].fetch_add(self.n_checks, Relaxed);
            let pol = &self.bound.policy;
            for b in 0..20 {
                if self.b_checks[b] != 0 {
                    pol.checks[b].fetch_add(self.b_checks[b] as u64, Relaxed);
                }
                if self.b_drops[b] != 0 {
                    pol.drops[b].fetch_add(self.b_drops[b] as u64, Relaxed);
                }
            }
        }
        if self.n_drops != 0 {
            PRUNE_STATS[1].fetch_add(self.n_drops, Relaxed);
        }
        if self.n_tied != 0 {
            TIED_STATS[0].fetch_add(self.n_tied, Relaxed);
            TIED_STATS[1].fetch_add(self.n_tied_drops, Relaxed);
            TIED_STATS[2].fetch_add(self.n_pre_drops, Relaxed);
            PRUNE_STATS[1].fetch_add(self.n_pre_drops, Relaxed);
        }
        let s = std::mem::take(&mut self.sched);
        SCHED_POOL.with(|p| *p.borrow_mut() = s);
    }
}

impl BoundCheck<'_> {
    /// Before a candidate takes a lane (2026-10-06): its schedule bound at the batch's shared
    /// start state `st` (the exact state of every candidate of the batch at that frame).
    /// `Some(lb)`: the candidate cannot beat the cutoff and is not raced at all.
    fn precheck(&mut self, id: usize, st: &State) -> Option<f64> {
        if !self.tied_on {
            return None;
        }
        if self.built & (1 << id) == 0 {
            self.bound
                .schedule_from_into(st, &self.ctls[id], &mut self.sched[id]);
            self.built |= 1 << id;
        }
        self.n_tied += 1;
        let h = self.tied_h.get_or_insert_with(|| self.bound.tied_handle());
        let lb = self.bound.tied_lb(h, st, &self.sched[id], self.cutoff);
        if lb >= self.cutoff {
            self.n_tied_drops += 1;
            self.n_pre_drops += 1;
            return Some(lb);
        }
        let fr = st.frame_index;
        self.tied_next[id] = fr.saturating_add(self.tied_wait(id, fr, lb));
        None
    }

    /// Frames until the schedule bound is worth another walk after it came out at `lb` on frame
    /// `fr`.  Along a race the bound rises by roughly a ten-thousandth of a second per frame
    /// (measured), so the wait is the frames that closing the gap to the cutoff would take, at
    /// least one check stride and at most half the frames left.  It only schedules work.
    fn tied_wait(&mut self, id: usize, fr: i32, lb: f64) -> i32 {
        let end = (self.cutoff / self.frame_dt) as i64;
        let half_way = ((end - fr as i64) / 2).max(self.stride as i64);
        let gap = self.cutoff - lb;
        // frames per second of bound gained: observed for this candidate since its last attempt
        // where there is one (a bound that barely moves is not worth frequent walks), else the
        // typical figure
        let (f0, lb0) = self.tied_last[id];
        let rate = if f0 >= 0 && fr > f0 && lb.is_finite() && lb0.is_finite() {
            if lb > lb0 {
                ((fr - f0) as f64) / (lb - lb0)
            } else {
                f64::INFINITY
            }
        } else {
            tied_rate()
        };
        self.tied_last[id] = (fr, lb);
        let want = if gap.is_finite() && gap > 0.0 && rate.is_finite() {
            let w = gap * rate;
            if w < 1.0e9 { w as i64 } else { half_way }
        } else {
            half_way
        };
        want.max(self.stride as i64)
            .min(half_way)
            .min(i32::MAX as i64 / 4) as i32
    }

    /// A candidate the sweep already judged at its start frame: no walk here, the next attempt
    /// after a check stride.
    fn defer_tied(&mut self, id: usize, st: &State) -> Option<f64> {
        self.tied_next[id] = st.frame_index.saturating_add(self.stride);
        None
    }
}

impl LaneCheck for BoundCheck<'_> {
    #[inline]
    fn next_due(&self, id: usize) -> i32 {
        self.next[id]
    }

    fn defer(&mut self, id: usize, frame: i32) {
        self.next[id] = self.gate(frame.saturating_add(self.stride));
    }

    fn check(&mut self, id: usize, s: &State) -> Option<f64> {
        self.n_checks += 1;
        if self.built & (1 << id) == 0 {
            self.bound
                .schedule_from_into(s, &self.ctls[id], &mut self.sched[id]);
            self.built |= 1 << id;
        }
        let mut lb = self.bound.lb_above(s, &self.sched[id], self.cutoff);
        let fr = s.frame_index;
        // 2026-10-06: where the cheap bound does not settle it, the schedule bound (`tied_lb`:
        // rpm-tied torque and the resistance of every frame).  It costs a walk over the rest of
        // the race, so after a failed attempt it is tried again only half way to the cutoff.
        if lb < self.cutoff && self.tied_on && fr >= self.tied_next[id] {
            self.n_tied += 1;
            let h = self.tied_h.get_or_insert_with(|| self.bound.tied_handle());
            let lt = self.bound.tied_lb(h, s, &self.sched[id], self.cutoff);
            if lt > lb {
                lb = lt;
            }
            if lb >= self.cutoff {
                self.n_tied_drops += 1;
            } else {
                self.tied_next[id] = fr.saturating_add(self.tied_wait(id, fr, lb));
            }
        }
        let b = (((fr as f64) / self.bucket_frames) as usize).min(19);
        self.b_checks[b] += 1;
        if lb >= self.cutoff {
            self.n_drops += 1;
            self.b_drops[b] += 1;
            return Some(lb);
        }
        let mut gap = self.stride;
        let (f0, lb0) = self.last[id];
        if f0 >= 0 && prune_gate() {
            let rate = (lb - lb0) / ((fr - f0).max(1) as f64);
            gap = if rate > 0.0 {
                (((self.cutoff - lb) / rate * 0.75) as i64)
                    .clamp(self.stride as i64, 6 * self.stride as i64) as i32
            } else {
                4 * self.stride
            };
        }
        self.last[id] = (fr, lb);
        self.next[id] = self.gate(fr.saturating_add(gap));
        None
    }
}

/// Controls of a full control vector (shifts..., optional NOS) (2026-09-30au).
pub fn controls_of(base: &[Option<i32>], frame_count: i32) -> Result<Controls, String> {
    let n = base.len();
    if !(1..=MAX_SHIFTS + 1).contains(&n) {
        return Err("bad control count".into());
    }
    let mut vals = vec![-1i32; n];
    let mut pres = vec![false; n];
    for (i, x) in base.iter().enumerate() {
        match x {
            None if i != n - 1 => return Err("only nos may be None".into()),
            None => {}
            Some(v) => {
                vals[i] = *v;
                pres[i] = true;
            }
        }
    }
    build_controls(&vals, &pres, n - 1, frame_count)
}

/// The same controls from many green (pre-race) states: metric per state, in input order.
pub fn run_pres(
    car: &Car,
    tn: &Tune,
    pres: &[Pre],
    ctl: &Controls,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    mode: Mode,
) -> Vec<Option<f64>> {
    let mut out = run_pres_raw(car, tn, pres, ctl, dist, maxt, metric, threads, mode);
    // NaN metrics are "not reached" (as in the C module); NaN payloads are not reproducible
    for v in out.iter_mut() {
        *v = v.filter(|x| !x.is_nan());
    }
    out
}

fn run_pres_raw(
    car: &Car,
    tn: &Tune,
    pres: &[Pre],
    ctl: &Controls,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    mode: Mode,
) -> Vec<Option<f64>> {
    let mode = if State::frames_fit(car, 0, maxt) {
        mode
    } else {
        Mode::Scalar
    };
    match mode {
        Mode::Scalar => pres
            .iter()
            .map(|p| {
                finish_scalar(State::init(car, tn, p), car, tn, ctl, dist, maxt)
                    .metric_value(metric)
            })
            .collect(),
        Mode::Lanes => {
            let (name, batch_fn, w) = active_variant(); // read once (a concurrent set_variant is harmless)
            let tail = half_variant(name);
            let chunks: Vec<&[Pre]> = pres.chunks(w).collect();
            let res: Vec<Vec<Option<f64>>> = pool::run(threads, || {
                chunks
                    .par_iter()
                    .with_max_len(1)
                    .map(|chunk| {
                        let states: Vec<State> =
                            chunk.iter().map(|p| State::init(car, tn, p)).collect();
                        let ctls = vec![*ctl; chunk.len()];
                        let mut vals = vec![None; chunk.len()];
                        let f = match tail {
                            Some((tf, tw)) if chunk.len() <= tw => tf,
                            _ => batch_fn,
                        };
                        f(car, tn, &states, &ctls, dist, maxt, metric, &mut vals);
                        vals
                    })
                    .collect()
            });
            res.into_iter().flatten().collect()
        }
    }
}

/// Memo of launch-table / green-state races for the most recent (tune, controls) combination
/// (2026-09-30aq).  Pipelines re-run the same launch table with unchanged tune and controls several
/// times in a row (27-36 % of all launch-table races); values are exact, so repeats are looked up.
/// Only one combination is kept, which catches every observed repeat with bounded memory.
#[derive(Default)]
pub struct PresMemo {
    tag: String,
    vals: pool::FxHashMap<[u32; 5], Option<f64>>,
    /// 2026-10-06: green states that were pruned, with the valid lower bound that ruled them
    /// out; used again only where a caller accepts bounds and the bound still settles it
    lower: pool::FxHashMap<[u32; 5], f64>,
}

fn pre_bits(p: &Pre) -> [u32; 5] {
    [
        p.rpm.to_bits(),
        p.rev_timer.to_bits(),
        p.launched as u32 | ((p.launch_frame as u32) << 1),
        p.engaged as u32,
        p.held.to_bits(),
    ]
}

/// `run_pres` through a `PresMemo` (same values, in input order).
#[allow(clippy::too_many_arguments)]
pub fn run_pres_memo(
    memo: &std::sync::Mutex<PresMemo>,
    car: &Car,
    tn: &Tune,
    pres: &[Pre],
    ctl: &Controls,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    mode: Mode,
    cut: Option<&PresCut>,
) -> Vec<Option<f64>> {
    let tag = format!(
        "{:?}|{:?}|{:?}|{:x}|{:x}|{}|{:?}",
        car.dt,
        tn,
        ctl,
        dist.to_bits(),
        maxt.to_bits(),
        metric,
        mode == Mode::Lanes
    );
    // whether this call may be answered with bounds (`PresCut`)
    let cut = cut.filter(|c| {
        mode == Mode::Lanes
            && pres_cut_enabled()
            && State::frames_fit(car, 0, maxt)
            && c.bound.describes_tune(car, tn, dist, maxt, metric)
    });
    let mut out: Vec<Option<Option<f64>>> = vec![None; pres.len()];
    let mut miss: Vec<usize> = Vec::new();
    {
        let mut m = memo.lock().unwrap_or_else(|e| e.into_inner());
        if m.tag != tag {
            m.tag = tag.clone();
            m.vals.clear();
            m.lower.clear();
        }
        // exact values first: the smallest one decides which remembered bounds still settle
        let mut known = f64::INFINITY;
        let mut low: Vec<(usize, f64)> = Vec::new();
        for (i, p) in pres.iter().enumerate() {
            let k = pre_bits(p);
            match m.vals.get(&k) {
                Some(&v) => {
                    out[i] = Some(v);
                    if let Some(x) = v
                        && x < known
                    {
                        known = x;
                    }
                }
                None => match (cut, m.lower.get(&k)) {
                    (Some(_), Some(&lb)) => low.push((i, lb)),
                    _ => miss.push(i),
                },
            }
        }
        if let Some(c) = cut {
            let mut again = false;
            for (i, lb) in low {
                if lb > known || lb >= c.incumbent {
                    out[i] = Some(Some(lb));
                } else {
                    miss.push(i);
                    again = true;
                }
            }
            if again {
                miss.sort_unstable();
            }
        }
    }
    if !miss.is_empty() {
        // distinct green states among the misses (several launch programs can give the same one)
        let mut first: pool::FxHashMap<[u32; 5], usize> = pool::FxHashMap::default();
        first.reserve(miss.len());
        let mut uniq: Vec<Pre> = Vec::new();
        let mut slot: Vec<usize> = Vec::with_capacity(miss.len());
        for &i in &miss {
            let k = pre_bits(&pres[i]);
            let n = uniq.len();
            let u = *first.entry(k).or_insert(n);
            if u == n {
                uniq.push(pres[i]);
            }
            slot.push(u);
        }
        let (vals, exact) = match cut.filter(|c| {
            uniq.len() >= PRES_CUT_MIN && crate::tuneproof::payoff_gate(&c.bound.policy.pres)
        }) {
            Some(c) => {
                // the best exact value already known (memo hits)
                let known = out
                    .iter()
                    .filter_map(|v| v.flatten())
                    .fold(f64::INFINITY, f64::min);
                run_pres_cut(car, tn, &uniq, ctl, dist, maxt, metric, threads, c, known)
            }
            None => (
                run_pres(car, tn, &uniq, ctl, dist, maxt, metric, threads, mode),
                Vec::new(),
            ),
        };
        for (&i, &u) in miss.iter().zip(&slot) {
            out[i] = Some(vals[u]);
        }
        let mut m = memo.lock().unwrap_or_else(|e| e.into_inner());
        if m.tag == tag {
            m.vals.reserve(uniq.len());
            for (u, (p, v)) in uniq.iter().zip(vals).enumerate() {
                let k = pre_bits(p);
                if exact.is_empty() || exact[u] {
                    m.lower.remove(&k);
                    m.vals.insert(k, v);
                } else if let Some(lb) = v {
                    // pruned: remember the bound (the largest seen)
                    let e = m.lower.entry(k).or_insert(lb);
                    if lb > *e {
                        *e = lb;
                    }
                }
            }
        }
    }
    out.into_iter().map(|v| v.unwrap()).collect()
}

/// Pruning of a launch-table call (2026-10-06).  The callers only use the smallest value of a
/// call (ties: by the caller's own order among equal values) and, with an incumbent, only values
/// below it.  A green state whose valid lower bound is above the best exact value of the call, or
/// at / above the incumbent, can therefore be reported by that bound instead of being raced.
pub struct PresCut {
    /// a race bound of this tune (its green state is not used: bounds are taken at exact states)
    pub bound: std::sync::Arc<crate::tuneproof::RaceBound>,
    /// only values strictly below this matter (`INFINITY`: the smallest value matters)
    pub incumbent: f64,
}

/// Launch-table pruning switch (CSR2_NO_PRES_CUT=1 disables it for A/B runs).
pub fn pres_cut_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_NO_PRES_CUT").is_none());
    *ON && tied_enabled()
}
/// Frames at which the launch-table states still racing are bounded (CSR2_PRES_STAGES=a,b,..).
fn pres_cut_stages() -> &'static [i32] {
    static K: std::sync::LazyLock<Vec<i32>> = std::sync::LazyLock::new(|| {
        let mut v: Vec<i32> = std::env::var("CSR2_PRES_STAGES")
            .ok()
            .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
            .unwrap_or_else(|| vec![40, 70, 105, 145, 190, 240, 300, 370]);
        v.retain(|&k| k >= 1);
        v.sort_unstable();
        v.dedup();
        v
    });
    &K
}
/// Smallest call worth the extra passes.
const PRES_CUT_MIN: usize = 128;
/// Launch-table states: [handled, raced to the end, largest verified bound / value x 1e6,
/// bounds computed] (CSR2_PRUNE_STATS).
pub static PRES_CUT_STATS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// `run_pres` with pruning (2026-10-06).  All states share the car, the tune and the controls,
/// hence the control schedule; they differ in their green state only.
///
/// The states are raced in stages.  At the first stage frame the `wave` states that are furthest
/// ahead are raced to the end, which gives a good exact value.  At every stage frame the states
/// still racing are compared with the best exact value (and the incumbent): a state whose
/// schedule bound, taken at its exact state, is above the best value or at / above the incumbent
/// stops there and reports the bound.
///
/// The bound is not computed for every state.  From a common frame with the same NOS state it
/// depends on the state only through (speed, distance), and it does not grow with either (every
/// frame map of `tied_lb` is monotone, the walk needs that to be a bound at all).  So a state
/// behind a pruned one in both is pruned by the same bound, and a state ahead of a kept one in
/// both is kept; a bisection over the states sorted by speed settles a stage with a few bounds.
///
/// Returns per state its value and whether it is exact.  Stopping and resuming a lane at a frame
/// boundary does not change its values (as the bounded sweep's lane migration).
#[allow(clippy::too_many_arguments)]
fn run_pres_cut(
    car: &Car,
    tn: &Tune,
    pres: &[Pre],
    ctl: &Controls,
    dist: f64,
    maxt: f64,
    metric: i32,
    threads: usize,
    cut: &PresCut,
    known: f64,
) -> (Vec<Option<f64>>, Vec<bool>) {
    use std::sync::atomic::Ordering::Relaxed;
    let n = pres.len();
    let mut states: Vec<State> = pres.iter().map(|p| State::init(car, tn, p)).collect();
    let ((nr_fn, nr_w), _) = active_nr_variant();
    let (_, batch_fn, bw) = active_variant();
    let mut vals: Vec<Option<f64>> = vec![None; n];
    let mut exact = vec![false; n];
    let mut best = known;
    let mut bounds_done = 0u64;
    // the control schedule depends on the green state only through its `launched` flag and
    // (2026-10-08) its launch frame
    let h = cut.bound.tied_handle();
    let mut scheds: Vec<((bool, i32), crate::tuneproof::Schedule)> = Vec::new();
    for p in pres {
        let k = (p.launched, p.launch_frame);
        if !scheds.iter().any(|(q, _)| *q == k) {
            let mut flag = pres[0];
            flag.launched = k.0;
            flag.launch_frame = k.1;
            scheds.push((k, cut.bound.schedule_pre(&flag, ctl)));
        }
    }
    // race `idxs` to the end (exact values)
    let finish = |idxs: &[u32],
                  states: &[State],
                  vals: &mut [Option<f64>],
                  exact: &mut [bool],
                  best: &mut f64| {
        let done: Vec<Vec<(u32, Option<f64>)>> = pool::run(threads, || {
            idxs.par_chunks(bw)
                .with_max_len(1)
                .map(|ch| {
                    let st: Vec<State> = ch.iter().map(|&i| states[i as usize]).collect();
                    let ctls = vec![*ctl; ch.len()];
                    let mut v = vec![None; ch.len()];
                    batch_fn(car, tn, &st, &ctls, dist, maxt, metric, &mut v);
                    ch.iter().copied().zip(v).collect()
                })
                .collect()
        });
        for (i, v) in done.into_iter().flatten() {
            let v = v.filter(|x| !x.is_nan());
            vals[i as usize] = v;
            exact[i as usize] = true;
            if let Some(x) = v
                && x < *best
            {
                *best = x;
            }
        }
    };
    let mut alive: Vec<u32> = (0..n as u32).collect();
    let wave = threads.max(4) * 2 * bw;
    let mut pruned: Vec<u32> = Vec::new();
    for (stage, &stop) in pres_cut_stages().iter().enumerate() {
        if alive.is_empty() {
            break;
        }
        // advance the states still racing to the stage frame
        let mut buf: Vec<State> = alive.iter().map(|&i| states[i as usize]).collect();
        pool::run(threads, || {
            buf.par_chunks_mut(nr_w).with_max_len(1).for_each(|ch| {
                let tns = vec![*tn; ch.len()];
                let ctls = vec![*ctl; ch.len()];
                nr_fn(car, tn, &tns, ch, &ctls, dist, maxt, stop);
            })
        });
        let mut next: Vec<u32> = Vec::with_capacity(alive.len());
        for (&i, s) in alive.iter().zip(&buf) {
            states[i as usize] = *s;
            if s.finished || s.frame_index != stop {
                // not at the common frame (cannot share a lane batch): finish it alone
                let st = if s.finished {
                    *s
                } else {
                    finish_scalar(*s, car, tn, ctl, dist, maxt)
                };
                let v = st.metric_value(metric).filter(|x| !x.is_nan());
                vals[i as usize] = v;
                exact[i as usize] = true;
                if let Some(x) = v
                    && x < best
                {
                    best = x;
                }
            } else {
                next.push(i);
            }
        }
        alive = next;
        if stage == 0 && !alive.is_empty() {
            // the states furthest ahead first: their exact values set the bar
            alive.sort_unstable_by(|&a, &b| {
                let (sa, sb) = (&states[a as usize], &states[b as usize]);
                sb.dist.total_cmp(&sa.dist).then(a.cmp(&b))
            });
            let k = wave.min(alive.len());
            let first: Vec<u32> = alive.drain(..k).collect();
            finish(&first, &states, &mut vals, &mut exact, &mut best);
        }
        if !(best.is_finite() || cut.incumbent.is_finite()) {
            continue;
        }
        // states comparable by (speed, distance): same schedule and NOS state, goal not recorded
        let key = |i: u32| {
            let s = &states[i as usize];
            (
                (pres[i as usize].launched, pres[i as usize].launch_frame),
                s.nitrous_armed,
                s.launch_boost_active,
                s.nitrous_left.to_bits(),
                s.qm_rec || s.hm_rec || s.mile_rec,
            )
        };
        alive.sort_unstable_by(|&a, &b| key(a).cmp(&key(b)).then(a.cmp(&b)));
        let mut keep: Vec<u32> = Vec::with_capacity(alive.len());
        let mut g0 = 0usize;
        while g0 < alive.len() {
            let k0 = key(alive[g0]);
            let mut g1 = g0 + 1;
            while g1 < alive.len() && key(alive[g1]) == k0 {
                g1 += 1;
            }
            if k0.4 {
                keep.extend_from_slice(&alive[g0..g1]);
                g0 = g1;
                continue;
            }
            let sch = &scheds
                .iter()
                .find(|(q, _)| *q == k0.0)
                .expect("schedule of the group")
                .1;
            let template = states[alive[g0] as usize];
            // the bound at a (speed, distance) point of this group
            let mut bound_at = |v: f32, d: f32| -> f64 {
                let mut s = template;
                s.v = v;
                s.dist = d;
                bounds_done += 1;
                let lb = cut.bound.tied_lb(&h, &s, sch, f64::INFINITY);
                if !lb.is_nan() { lb } else { f64::NEG_INFINITY }
            };
            let is_drop = |lb: f64| lb > best || lb >= cut.incumbent;
            // boxes of states still to settle
            let mut stack: Vec<(usize, usize, u32)> = vec![(g0, g1, 0)];
            while let Some((lo, hi, depth)) = stack.pop() {
                let part = &mut alive[lo..hi];
                let (mut v0, mut v1, mut d0, mut d1) = (
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                );
                for &i in part.iter() {
                    let s = &states[i as usize];
                    v0 = v0.min(s.v);
                    v1 = v1.max(s.v);
                    d0 = d0.min(s.dist);
                    d1 = d1.max(s.dist);
                }
                if !(v0 <= v1 && d0 <= d1) {
                    keep.extend_from_slice(part); // a NaN state: race it
                    continue;
                }
                // the fastest, furthest point of the box has its smallest bound
                let lb_hi = bound_at(v1, d1);
                if is_drop(lb_hi) {
                    for &i in part.iter() {
                        vals[i as usize] = Some(lb_hi);
                        pruned.push(i);
                    }
                    continue;
                }
                let single = v0 == v1 && d0 == d1;
                // ... and the slowest, nearest point its largest
                if part.len() == 1 || single || depth > 60 || !is_drop(bound_at(v0, d0)) {
                    keep.extend_from_slice(part);
                    continue;
                }
                // split at the median of the wider side
                let by_v = d0 == d1 || (v0 != v1 && depth % 2 == 0);
                let mid = part.len() / 2;
                if by_v {
                    part.select_nth_unstable_by(mid, |&a, &b| {
                        states[a as usize]
                            .v
                            .total_cmp(&states[b as usize].v)
                            .then(a.cmp(&b))
                    });
                } else {
                    part.select_nth_unstable_by(mid, |&a, &b| {
                        states[a as usize]
                            .dist
                            .total_cmp(&states[b as usize].dist)
                            .then(a.cmp(&b))
                    });
                }
                stack.push((lo, lo + mid, depth + 1));
                stack.push((lo + mid, hi, depth + 1));
            }
            g0 = g1;
        }
        alive = keep;
    }
    if !alive.is_empty() {
        finish(&alive, &states, &mut vals, &mut exact, &mut best);
    }
    if crate::race_cache::prune_verify() && !pruned.is_empty() {
        // CSR2_PRUNE_VERIFY: race the pruned states too; every reported bound must hold
        let rest: Vec<Pre> = pruned.iter().map(|&i| pres[i as usize]).collect();
        let ex = run_pres(
            car,
            tn,
            &rest,
            ctl,
            dist,
            maxt,
            metric,
            threads,
            Mode::Lanes,
        );
        for (&i, e) in pruned.iter().zip(ex) {
            let e = e.unwrap_or(f64::INFINITY);
            let lb = vals[i as usize].unwrap_or(f64::NAN);
            assert!(
                lb <= e && (lb > best || lb >= cut.incumbent),
                "launch-table verify: bound {lb} exact {e} best {best} incumbent {} state {:?} controls {:?} tune {:?}",
                cut.incumbent,
                pres[i as usize],
                ctl,
                tn
            );
            PRES_CUT_STATS[2].fetch_max(((lb / e) * 1e6) as u64, Relaxed);
        }
        crate::race_cache::PRUNE_VERIFIED.fetch_add(rest.len() as u64, Relaxed);
    }
    crate::tuneproof::payoff_note(&cut.bound.policy.pres, n as u64, pruned.len() as u64);
    PRES_CUT_STATS[0].fetch_add(n as u64, Relaxed);
    PRES_CUT_STATS[1].fetch_add(exact.iter().filter(|&&e| e).count() as u64, Relaxed);
    PRES_CUT_STATS[3].fetch_add(bounds_done, Relaxed);
    (vals, exact)
}

/// Result of the automatic dyno driver.
pub struct DynoResult {
    pub quarter: Option<f64>,
    pub half: Option<f64>,
    pub shifts: Vec<i32>,
    pub nos_frame: Option<i32>,
}

/// The game's automatic dyno driver (BaseRunCarPhysicsInTightLoop::OverrideInputs) on the exact
/// kernel: a gear-up pulse on every frame where the car is in gear, the clutch is engaged and
/// float32(v * MPH) > table_mph[gear-1]; the NOS input on the first frame where
/// float32(v * MPH) > nos_mph (no HUD 400 ms gate).  The launch 0 -> 1 comes from the kernel.
pub fn dyno(
    car: &Car,
    tn: &Tune,
    pre: &Pre,
    table: &[f32],
    nos_mph: f32,
    frame_count: i32,
    dist: f64,
    maxt: f64,
) -> DynoResult {
    let mut car = car.clone();
    car.nos_gate = f32::NEG_INFINITY; // automatic input: no HUD gate
    car.shift_guard = 0; // the game's own driver, not a record attempt
    car.goal_sm = 0; // runs to the distance whatever the goal
    let nt = table.len().min(MAX_GEARS);
    let mut st = State::init(&car, tn, pre);
    let mut shifts = Vec::new();
    let mut nos_frame: i32 = -1;
    let mut ctl = Controls {
        nshifts: 0,
        shifts: [0; MAX_SHIFTS],
        nos_frame: -1,
        frame_count,
    };
    while st.running(&car, dist, maxt) {
        let fi = st.frame_index;
        let spd = st.v * car.mph;
        let up = st.gear >= 1
            && st.gear < car.ngears
            && st.clutch >= 1.0f32
            && ((st.gear - 1) as usize) < nt
            && spd > table[(st.gear - 1) as usize];
        ctl.nshifts = if up { 1 } else { 0 };
        ctl.shifts[0] = fi;
        ctl.nos_frame = if nos_frame < 0 && spd > nos_mph {
            fi
        } else {
            -1
        };
        let g0 = st.gear;
        let armed0 = st.nitrous_armed;
        let mut sidx = 0usize;
        kernel::step(&mut st, &car, tn, &ctl, &mut sidx);
        if st.gear > g0 && g0 >= 1 && shifts.len() < MAX_SHIFTS {
            shifts.push(fi);
        }
        if nos_frame < 0 && !armed0 && st.nitrous_armed {
            nos_frame = fi;
        }
    }
    st.finished = true;
    DynoResult {
        quarter: st.qm_rec.then_some(st.qm_time as f64),
        half: st.hm_rec.then_some(st.hm_time as f64),
        shifts,
        nos_frame: (nos_frame >= 0).then_some(nos_frame),
    }
}
