//! Core-owned race cache. Evaluation and duplicate-batch-miss rules preserved from the binding.
use crate::control_search::{self as search, Control, Evaluator};
use crate::kernel::{self, Car, Controls, Pre, State, Tune};
use crate::sweep::{self as core_sweep, SweepInput};
use crate::tune_search::Key;
use crate::tuneproof::RaceBound;
use std::sync::Arc;

/// Allocation-free keys for the common <=8-control race. Zero marks unused slots, 65535 is
/// None, and frames 0..65533 are stored as frame+1. Unusual/long controls remain lossless.
type PackedControl = (u64, u64); // 8-byte alignment keeps a key/value bucket at 24 bytes.
fn packed_control(control: &[Option<i32>]) -> Option<PackedControl> {
    if control.len() > 8 {
        return None;
    }
    let mut packed = 0u128;
    for (i, frame) in control.iter().enumerate() {
        let value = match frame {
            None => u16::MAX,
            Some(n) if (0..=65533).contains(n) => (*n + 1) as u16,
            _ => return None,
        };
        packed |= (value as u128) << (i * 16);
    }
    Some((packed as u64, (packed >> 64) as u64))
}

/// Private writes over immutable shared snapshots. Forking never copies millions of control
/// entries; memo hits still see exactly the entries present when the parent was forked.
#[derive(Clone, Default)]
struct ControlMemo {
    small: crate::pool::FxHashMap<PackedControl, f64>,
    large: crate::pool::FxHashMap<Control, f64>,
    parent: Option<Arc<ControlMemo>>,
}
impl ControlMemo {
    fn get(&self, key: &[Option<i32>]) -> Option<&f64> {
        match packed_control(key) {
            Some(k) => self.get_small(k),
            None => self.get_large(key),
        }
    }
    fn get_small(&self, key: PackedControl) -> Option<&f64> {
        self.small
            .get(&key)
            .or_else(|| self.parent.as_ref().and_then(|p| p.get_small(key)))
    }
    fn get_large(&self, key: &[Option<i32>]) -> Option<&f64> {
        self.large
            .get(key)
            .or_else(|| self.parent.as_ref().and_then(|p| p.get_large(key)))
    }
    fn contains_key(&self, key: &[Option<i32>]) -> bool {
        self.get(key).is_some()
    }
    fn insert(&mut self, key: Control, value: f64) {
        match packed_control(&key) {
            Some(k) => {
                self.small.insert(k, value);
            }
            None => {
                self.large.insert(key, value);
            }
        }
    }
    /// `insert` from a borrowed key (2026-10-06): the common packed key needs no allocation.
    fn insert_ref(&mut self, key: &[Option<i32>], value: f64) {
        match packed_control(key) {
            Some(k) => {
                self.small.insert(k, value);
            }
            None => {
                self.large.insert(key.to_vec(), value);
            }
        }
    }
    fn len(&self) -> usize {
        // Diagnostic API: count logical keys, including overrides only once.
        let mut small: crate::pool::FxHashSet<&PackedControl> = Default::default();
        let mut large: crate::pool::FxHashSet<&Control> = Default::default();
        let mut layer = Some(self);
        while let Some(m) = layer {
            small.extend(m.small.keys());
            large.extend(m.large.keys());
            layer = m.parent.as_deref();
        }
        small.len() + large.len()
    }
    fn fork(&mut self) -> Self {
        if !self.small.is_empty() || !self.large.is_empty() {
            let snapshot = std::mem::take(self);
            self.parent = Some(Arc::new(snapshot));
        }
        Self {
            parent: self.parent.clone(),
            ..Default::default()
        }
    }
    fn absorb(&mut self, other: &Self, max: bool, exclude: Option<&Self>) {
        for (&k, &v) in &other.small {
            if exclude.is_some_and(|e| e.get_small(k).is_some()) {
                continue;
            }
            if self.get_small(k).is_none_or(|old| max && v > *old) {
                self.small.insert(k, v);
            }
        }
        for (k, &v) in &other.large {
            if exclude.is_some_and(|e| e.get_large(k).is_some()) {
                continue;
            }
            if self.get_large(k).is_none_or(|old| max && v > *old) {
                self.large.insert(k.clone(), v);
            }
        }
        if let Some(p) = &other.parent {
            self.absorb(p, max, exclude);
        }
    }
}

/// Compact lower-bound memo for the common <=8-control race. A downward-rounded lower bound is
/// still valid and can only cause an extra race. Twelve bits per control cover frames 0..4093 plus
/// None; unusual controls retain the lossless fallback. The common key/value payload is 16 bytes
/// ([u32;3] + f32) instead of 24 bytes ((u64,u64) + f64).
type PackedLower = [u32; 3];
fn packed_lower(control: &[Option<i32>]) -> Option<PackedLower> {
    if control.len() > 8 {
        return None;
    }
    let mut bits = 0u128;
    for (i, frame) in control.iter().enumerate() {
        let value = match frame {
            None => 0x0fff_u16,
            Some(n) if (0..=4093).contains(n) => (*n + 1) as u16,
            _ => return None,
        };
        bits |= (value as u128) << (i * 12);
    }
    Some([bits as u32, (bits >> 32) as u32, (bits >> 64) as u32])
}
fn unpack_lower(key: PackedLower) -> Control {
    let bits = key[0] as u128 | ((key[1] as u128) << 32) | ((key[2] as u128) << 64);
    let mut out = Vec::with_capacity(8);
    for i in 0..8 {
        let v = ((bits >> (i * 12)) & 0x0fff) as u16;
        if v == 0 {
            break;
        }
        out.push(if v == 0x0fff {
            None
        } else {
            Some(v as i32 - 1)
        });
    }
    out
}
#[inline]
fn conservative_lower_f32(x: f64) -> f32 {
    let y = x as f32;
    if y.is_nan() || (y as f64) <= x {
        return y;
    }
    if y == f32::NEG_INFINITY {
        return y;
    }
    if y == 0.0 {
        return f32::from_bits(0x8000_0001);
    }
    if y > 0.0 {
        f32::from_bits(y.to_bits() - 1)
    } else {
        f32::from_bits(y.to_bits() + 1)
    }
}
#[derive(Clone, Default)]
struct LowerMemo {
    small: crate::pool::FxHashMap<PackedLower, f32>,
    large: crate::pool::FxHashMap<Control, f64>,
    parent: Option<Arc<LowerMemo>>,
}
impl LowerMemo {
    fn get(&self, key: &[Option<i32>]) -> Option<f64> {
        match packed_lower(key) {
            Some(k) => self.get_small(k).map(|x| x as f64),
            None => self.get_large(key).copied(),
        }
    }
    fn get_small(&self, key: PackedLower) -> Option<f32> {
        self.small
            .get(&key)
            .copied()
            .or_else(|| self.parent.as_ref().and_then(|p| p.get_small(key)))
    }
    fn get_large(&self, key: &[Option<i32>]) -> Option<&f64> {
        self.large
            .get(key)
            .or_else(|| self.parent.as_ref().and_then(|p| p.get_large(key)))
    }
    #[cfg(test)]
    fn insert(&mut self, key: Control, value: f64) {
        match packed_lower(&key) {
            Some(k) => {
                self.small.insert(k, conservative_lower_f32(value));
            }
            None => {
                self.large.insert(key, value);
            }
        }
    }
    fn insert_ref(&mut self, key: &[Option<i32>], value: f64) {
        match packed_lower(key) {
            Some(k) => {
                self.small.insert(k, conservative_lower_f32(value));
            }
            None => {
                self.large.insert(key.to_vec(), value);
            }
        }
    }
    fn remove(&mut self, key: &[Option<i32>]) {
        match packed_lower(key) {
            Some(k) => {
                self.small.remove(&k);
            }
            None => {
                self.large.remove(key);
            }
        }
    }
    fn fork(&mut self) -> Self {
        if !self.small.is_empty() || !self.large.is_empty() {
            let snapshot = std::mem::take(self);
            self.parent = Some(Arc::new(snapshot));
        }
        Self {
            parent: self.parent.clone(),
            ..Default::default()
        }
    }
    fn absorb(&mut self, other: &Self, exclude: Option<&ControlMemo>) {
        for (&k, &v) in &other.small {
            if exclude.is_some_and(|e| e.contains_key(&unpack_lower(k))) {
                continue;
            }
            if self.get_small(k).is_none_or(|old| v > old) {
                self.small.insert(k, v);
            }
        }
        for (k, &v) in &other.large {
            if exclude.is_some_and(|e| e.contains_key(k)) {
                continue;
            }
            if self.get_large(k).is_none_or(|old| v > *old) {
                self.large.insert(k.clone(), v);
            }
        }
        if let Some(p) = &other.parent {
            self.absorb(p, exclude);
        }
    }
}

/// Builds the race bound of one (tune key, green state) cache on first use (2026-09-30au).
pub trait BoundMaker: Send + Sync {
    fn make(&self, key: Key, pre_key: [f64; 5], ctl: &Controls) -> Option<RaceBound>;
    /// Whether every tune of the lattice box `lo..=hi` (inclusive tune keys) is provably slower
    /// than `value` under every control set and green state (2026-10-06, `FreeBound`).
    /// `false` whenever that is not proven.
    fn box_slower_than(&self, _lo: Key, _hi: Key, _value: f64) -> bool {
        false
    }
}

/// Control-free region pruning switch (2026-10-06; CSR2_NO_FREE_PRUNE=1 disables it for A/B runs).
pub fn free_prune_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_NO_FREE_PRUNE").is_none());
    *ON && !crate::kernel::weather_active()
}
/// CSR2_FREE_VERIFY=1 (diagnostics): check every exact race value against the control-free
/// bound of its tune.
pub fn free_verify() -> bool {
    free_verify_races().is_some()
}
/// CSR2_FREE_VERIFY=N: additionally race N random control sets / green states per tune against
/// the bound (control sets no search would try: bursts of shifts, shifts during the launch, ...).
fn free_verify_races() -> Option<u64> {
    static N: std::sync::LazyLock<Option<u64>> = std::sync::LazyLock::new(|| {
        std::env::var("CSR2_FREE_VERIFY")
            .ok()
            .map(|v| v.parse::<u64>().unwrap_or(0))
    });
    *N
}
/// Races checked by CSR2_FREE_VERIFY, and the largest bound / value ratio seen (x 1e6).
pub static FREE_VERIFIED: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[derive(Clone)]
pub struct RaceCache {
    car: Car,
    tn: Tune,
    pre: Pre,
    pub frame_count: i32,
    dist: f64,
    maxt: f64,
    metric: i32,
    map: ControlMemo,
    /// 2026-09-30au: candidates abandoned mid-race, with the valid lower bound that ruled them out.
    /// Never an exact value: any caller needing more than the bound proves re-races the candidate.
    lower: LowerMemo,
    bound_src: Option<(Arc<dyn BoundMaker>, Key, [f64; 5])>,
    bound: Option<Option<Arc<RaceBound>>>,
    /// CSR2_FREE_VERIFY: the control-free bound of this tune (every exact value must reach it)
    free: Option<f64>,
    /// While set, candidates are raced to the end without the schedule bound (same values).
    /// For searches too short to repay building the bound's frame maps: see `screen_jobs`.
    pub plain: bool,
}
impl RaceCache {
    pub fn new(
        car: Car,
        tn: Tune,
        pre: Pre,
        frame_count: i32,
        dist: f64,
        maxt: f64,
        metric: i32,
    ) -> Result<Self, String> {
        if !State::frames_fit(&car, 0, maxt) {
            return Err("max_time too large for the frame counter".into());
        }
        Ok(Self {
            car,
            tn,
            pre,
            frame_count,
            dist,
            maxt,
            metric,
            map: Default::default(),
            lower: Default::default(),
            bound_src: None,
            bound: None,
            free: None,
            plain: false,
        })
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn fork(&mut self) -> Self {
        let map = self.map.fork();
        let lower = self.lower.fork();
        Self {
            car: self.car.clone(),
            tn: self.tn,
            pre: self.pre,
            frame_count: self.frame_count,
            dist: self.dist,
            maxt: self.maxt,
            metric: self.metric,
            map,
            lower,
            bound_src: self.bound_src.clone(),
            bound: self.bound.clone(),
            free: self.free,
            plain: self.plain,
        }
    }
    /// Add every memoized value of `other` (same race) that this cache lacks (2026-09-30ao).
    pub fn absorb(&mut self, other: &RaceCache) {
        self.map.absorb(&other.map, false, None);
        self.lower.absorb(&other.lower, Some(&self.map));
    }
    /// Enable bounded candidate evaluation for this cache (the bound is built lazily, 2026-09-30au).
    pub fn set_bound_source(&mut self, maker: Arc<dyn BoundMaker>, key: Key, pre_key: [f64; 5]) {
        self.bound_src = Some((maker, key, pre_key));
    }
    /// The race bound, if one exists and describes exactly this cache's race.
    fn race_bound(&mut self, ctl: &Controls) -> Option<Arc<RaceBound>> {
        if self.bound.is_none() {
            let b = self
                .bound_src
                .as_ref()
                .and_then(|(m, k, p)| m.make(*k, *p, ctl))
                .filter(|b| {
                    b.describes(
                        &self.car,
                        &self.tn,
                        &self.pre,
                        self.dist,
                        self.maxt,
                        self.metric,
                    )
                })
                .map(Arc::new);
            self.bound = Some(b);
        }
        self.bound.as_ref().unwrap().clone()
    }
    /// CSR2_FREE_VERIFY: `v` is an exact value of this cache's race.
    fn free_check(&mut self, v: f64, what: &str) -> Result<(), String> {
        if !free_verify() {
            return Ok(());
        }
        if self.free.is_none() {
            let ctl = Controls::new(&[], None, self.frame_count)?;
            let b = self
                .bound_src
                .as_ref()
                .and_then(|(m, k, p)| m.make(*k, *p, &ctl))
                .filter(|b| {
                    b.describes(
                        &self.car,
                        &self.tn,
                        &self.pre,
                        self.dist,
                        self.maxt,
                        self.metric,
                    )
                });
            let free = b.map_or(f64::NEG_INFINITY, |b| b.free_lb());
            self.free = Some(free);
            if let Some(n) = free_verify_races().filter(|&n| n > 0 && free.is_finite()) {
                self.free_stress(free, n)?;
            }
        }
        let free = self.free.unwrap();
        FREE_VERIFIED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if v.is_finite() && free.is_finite() {
            FREE_VERIFIED[1].fetch_max(
                (free / v * 1e6) as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        if v < free {
            return Err(format!(
                "free verify: {what} value {v} below the control-free bound {free} of tune {:?}",
                self.tn
            ));
        }
        Ok(())
    }
    /// Random control sets and green states against the control-free bound.
    fn free_stress(&self, free: f64, n: u64) -> Result<(), String> {
        static SEED: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0x9E3779B97F4A7C15);
        let mut sd = SEED.fetch_add(0x632BE59BD9B4E019, std::sync::atomic::Ordering::Relaxed) | 1;
        let mut rnd = |m: u64| -> u64 {
            sd ^= sd << 13;
            sd ^= sd >> 7;
            sd ^= sd << 17;
            (sd >> 11) % m.max(1)
        };
        let ng = (self.car.ngears.max(1)) as u64;
        for it in 0..n {
            let mode = rnd(7);
            let ns = match mode {
                0 | 2 | 4 => ng - 1,
                1 => rnd(ng + 3),
                3 => ng + 2,
                5 => rnd(ng),
                _ => ng - 1,
            } as usize;
            let mut sh: Vec<i32> = Vec::new();
            let mut f = rnd(40) as i32;
            for _ in 0..ns.min(30) {
                match mode {
                    0 => {
                        f += 5 + rnd(120) as i32;
                    }
                    1 => {
                        f = rnd(520) as i32 - 10;
                    }
                    2 => {
                        f += 1 + rnd(14) as i32;
                    }
                    3 => {
                        f += rnd(60) as i32;
                    }
                    4 => {
                        f += 20 + rnd(60) as i32;
                    }
                    5 => {
                        f += 7 + rnd(30) as i32;
                    }
                    _ => {
                        f += 30 + rnd(45) as i32;
                    }
                }
                sh.push(f);
            }
            let nm = if rnd(2) == 0 { 120 } else { 480 };
            let nos = if rnd(8) == 0 {
                None
            } else {
                Some(rnd(nm) as i32)
            };
            let Ok(ctl) = Controls::new(&sh, nos, self.frame_count) else {
                continue;
            };
            let pre = if it % 3 == 0 {
                self.pre
            } else {
                Pre {
                    rpm: self.car.idle
                        + (rnd(100000) as f32 / 100000.0)
                            * (self.car.redline - self.car.idle)
                            * 1.1,
                    rev_timer: (rnd(1000) as f32 / 1000.0) - 0.3,
                    launched: rnd(4) == 0,
                    engaged: rnd(2) == 0,
                    held: rnd(2500) as f32 / 1000.0,
                    launch_frame: 0,
                }
            };
            let mut st = State::init(&self.car, &self.tn, &pre);
            kernel::run(&mut st, &self.car, &self.tn, &ctl, self.dist, self.maxt, -1);
            if let Some(v) = st.metric_value(self.metric).filter(|v| !v.is_nan()) {
                FREE_VERIFIED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                FREE_VERIFIED[1].fetch_max(
                    (free / v * 1e6) as u64,
                    std::sync::atomic::Ordering::Relaxed,
                );
                if v < free {
                    return Err(format!(
                        "free verify: random race {v} below the control-free bound {free}: shifts {sh:?} nos {nos:?} pre {pre:?} tune {:?}",
                        self.tn
                    ));
                }
            }
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub fn search(
        &mut self,
        method: &str,
        c: Control,
        best: Option<f64>,
        span: i32,
        step: i32,
        pairwise: bool,
        threads: usize,
        mode: core_sweep::Mode,
    ) -> Result<(Control, f64, bool, usize), String> {
        if c.is_empty() || c[..c.len() - 1].iter().any(Option::is_none) {
            return Err("controls require shifts and optional NOS slot".into());
        }
        let mut ev = SearchEval {
            cache: self,
            misses: 0,
            threads,
            mode,
        };
        let (c, v, imp) = match method {
            "coord" => {
                let (c, v) = search::coord(&mut ev, c, span, step)?;
                (c, v, false)
            }
            "pairwise" => search::pairwise(
                &mut ev,
                c,
                best.ok_or_else(|| "pairwise requires best".to_string())?,
                span,
                step,
            )?,
            "fine" => {
                let (c, v) = search::fine(&mut ev, c)?;
                (c, v, false)
            }
            "control_stage" => {
                let (c, v) = search::control_stage(&mut ev, c, pairwise)?;
                (c, v, false)
            }
            "quick_controls" => {
                let (c, v) = search::quick_controls(&mut ev, c)?;
                (c, v, false)
            }
            _ => return Err("unknown search".into()),
        };
        Ok((c, v, imp, ev.misses))
    }
}
impl RaceCache {
    /// CSR2_FREE_VERIFY: check launch-table values of this cache's tune (any green state).
    pub fn free_check_values(&mut self, vals: &[f64]) -> Result<(), String> {
        if !free_verify() {
            return Ok(());
        }
        for &v in vals {
            if v.is_finite() {
                self.free_check(v, "launch table")?;
            }
        }
        Ok(())
    }
    pub fn run_key(&mut self, key: Control, ctl: Controls) -> Result<(f64, bool), String> {
        if let Some(&v) = self.map.get(&key) {
            return Ok((v, false));
        }
        let mut st = State::init(&self.car, &self.tn, &self.pre);
        kernel::run(&mut st, &self.car, &self.tn, &ctl, self.dist, self.maxt, -1);
        let v = st.metric_value(self.metric).unwrap_or(f64::INFINITY);
        self.free_check(v, "control")?;
        self.lower.remove(&key);
        self.map.insert(key, v);
        Ok((v, true))
    }
    /// Memoize several candidate batches (each with its own `vary`) in parallel (2026-09-30ao).
    pub fn prefetch(
        &mut self,
        base: &[Option<i32>],
        jobs: &[(Vec<usize>, Vec<Control>)],
        threads: usize,
        mode: core_sweep::Mode,
    ) -> Result<(), String> {
        self.prefetch_cut(base, jobs, threads, mode, f64::INFINITY)
    }
    /// `prefetch` with an incumbent (2026-09-30au): candidates may be abandoned as in
    /// `batch_values_cut`.
    pub fn prefetch_cut(
        &mut self,
        base: &[Option<i32>],
        jobs: &[(Vec<usize>, Vec<Control>)],
        threads: usize,
        mode: core_sweep::Mode,
        cutoff: f64,
    ) -> Result<(), String> {
        use rayon::prelude::*;
        let mut todo: Vec<(usize, Vec<Control>, Vec<Control>)> = Vec::new(); // (job, missing candidates, their keys)
        let mut key = base.to_vec();
        let mut seen = crate::pool::FxHashSet::default();
        for (ji, (vary, cands)) in jobs.iter().enumerate() {
            let mut miss = Vec::new();
            let mut keys = Vec::new();
            for cv in cands {
                key.copy_from_slice(base);
                for (&i, &x) in vary.iter().zip(cv) {
                    key[i] = x;
                }
                if !self.map.contains_key(&key)
                    && !self.lower.get(&key).is_some_and(|lb| lb >= cutoff)
                    && seen.insert(key.clone())
                {
                    miss.push(cv.clone());
                    keys.push(key.clone());
                }
            }
            if !miss.is_empty() {
                todo.push((ji, miss, keys));
            }
        }
        if todo.is_empty() {
            return Ok(());
        }
        let bound = self.bound_for(base, mode, cutoff)?;
        let (car, tn, pre, fc, dist, maxt, metric) = (
            &self.car,
            &self.tn,
            &self.pre,
            self.frame_count,
            self.dist,
            self.maxt,
            self.metric,
        );
        let outs: Vec<Result<Vec<_>, String>> = crate::pool::run(threads, || {
            todo.par_iter()
                .with_max_len(1)
                .map(|(ji, miss, _)| {
                    let inp = SweepInput {
                        base,
                        vary: &jobs[*ji].0,
                        cands: miss,
                    };
                    match &bound {
                        Some(b) => core_sweep::sweep_bounded(
                            car, tn, pre, &inp, fc, dist, maxt, metric, threads, b, cutoff,
                        ),
                        None => core_sweep::sweep(
                            car, tn, pre, &inp, fc, dist, maxt, metric, threads, mode,
                        )
                        .map(|v| v.into_iter().map(Ok).collect()),
                    }
                })
                .collect()
        });
        for ((ji, miss, keys), out) in todo.into_iter().zip(outs) {
            let out = out?;
            if bound.is_some() && prune_verify() {
                let inp = SweepInput {
                    base,
                    vary: &jobs[ji].0,
                    cands: &miss,
                };
                self.verify(&inp, &out, cutoff, threads)?;
            }
            for (k, r) in keys.into_iter().zip(out) {
                self.store(&k, r);
            }
        }
        Ok(())
    }
    pub fn batch_values(
        &mut self,
        base: &[Option<i32>],
        vary: &[usize],
        candidates: &[Control],
        threads: usize,
        mode: core_sweep::Mode,
    ) -> Result<(Vec<f64>, usize), String> {
        self.batch_values_cut(base, vary, candidates, threads, mode, f64::INFINITY)
    }
    /// `batch_values` with the caller's incumbent (2026-09-30au).  A candidate whose valid lower
    /// bound reaches `cutoff` mid-race is abandoned and reported by that bound (>= cutoff) instead
    /// of its exact value; it is remembered as a lower bound, never as an exact value, and is
    /// re-raced whenever a later call needs more than that bound proves.
    pub fn batch_values_cut(
        &mut self,
        base: &[Option<i32>],
        vary: &[usize],
        candidates: &[Control],
        threads: usize,
        mode: core_sweep::Mode,
        cutoff: f64,
    ) -> Result<(Vec<f64>, usize), String> {
        // 2026-10-06: no per-candidate key/candidate clones.  The keys of the missing candidates are
        // rebuilt from (base, vary, candidate) when their results are stored, and when every
        // candidate is missing (the usual case) the caller's slice is raced as it is.
        let mut vals = vec![0.0; candidates.len()];
        let mut todo_j: Vec<usize> = Vec::new();
        let mut key = base.to_vec();
        for (j, cv) in candidates.iter().enumerate() {
            key.copy_from_slice(base);
            for (&i, &x) in vary.iter().zip(cv) {
                key[i] = x;
            }
            if let Some(&v) = self.map.get(&key) {
                vals[j] = v;
                continue;
            }
            if let Some(lb) = self.lower.get(&key)
                && lb >= cutoff
            {
                vals[j] = lb;
                continue;
            }
            todo_j.push(j);
        }
        self.bound_diag(base, mode)?;
        if !todo_j.is_empty() {
            let todo_owned: Vec<Control>;
            let todo_c: &[Control] = if todo_j.len() == candidates.len() {
                candidates
            } else {
                todo_owned = todo_j.iter().map(|&j| candidates[j].clone()).collect();
                &todo_owned
            };
            let inp = SweepInput {
                base,
                vary,
                cands: todo_c,
            };
            let out: Vec<Result<Option<f64>, f64>> = match self.bound_for(base, mode, cutoff)? {
                Some(b) => {
                    let out = core_sweep::sweep_bounded(
                        &self.car,
                        &self.tn,
                        &self.pre,
                        &inp,
                        self.frame_count,
                        self.dist,
                        self.maxt,
                        self.metric,
                        threads,
                        &b,
                        cutoff,
                    )?;
                    if prune_verify() {
                        self.verify(&inp, &out, cutoff, threads)?;
                    }
                    out
                }
                None => core_sweep::sweep(
                    &self.car,
                    &self.tn,
                    &self.pre,
                    &inp,
                    self.frame_count,
                    self.dist,
                    self.maxt,
                    self.metric,
                    threads,
                    mode,
                )?
                .into_iter()
                .map(Ok)
                .collect(),
            };
            for (&j, r) in todo_j.iter().zip(out) {
                if let Ok(Some(x)) = r {
                    self.free_check(x, "sweep")?;
                }
                key.copy_from_slice(base);
                for (&i, &x) in vary.iter().zip(&candidates[j]) {
                    key[i] = x;
                }
                vals[j] = self.store(&key, r);
            }
        }
        Ok((vals, todo_j.len()))
    }
    /// CSR2_BOUND_DIAG=N (diagnostics): for every N-th batch whose base controls have an exact
    /// value, print how far below it the schedule bound is, taken at the exact state on a few
    /// frames of that race (percent of the value).  Shows where a car's bound is loose.
    fn bound_diag(&mut self, base: &[Option<i32>], mode: core_sweep::Mode) -> Result<(), String> {
        static EVERY: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
            std::env::var("CSR2_BOUND_DIAG")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        });
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if *EVERY == 0 {
            return Ok(());
        }
        let Some(&v) = self.map.get(base) else {
            return Ok(());
        };
        if !v.is_finite()
            || !N
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .is_multiple_of(*EVERY)
        {
            return Ok(());
        }
        let Some(b) = self.bound_for(base, mode, 1e300)? else {
            return Ok(());
        };
        let ctl = core_sweep::controls_of(base, self.frame_count)?;
        let sch = b.schedule(&ctl);
        let h = b.tied_handle();
        let mut st = State::init(&self.car, &self.tn, &self.pre);
        let mut line = format!(
            "[bound diag] value {:.4} tune {:?}/{:.0}/{:.2} gap%",
            v, self.tn.combined[1], self.tn.grip_n, self.tn.nos_start
        );
        let frames = (v / self.car.dt_d) as i32;
        for pct in [0, 10, 25, 50, 75, 90] {
            let stop = frames * pct / 100;
            if stop > 0 && !st.finished {
                kernel::run(
                    &mut st, &self.car, &self.tn, &ctl, self.dist, self.maxt, stop,
                );
            }
            if st.finished {
                break;
            }
            line += &format!(
                " @{}%:{:.3}",
                pct,
                100.0 * (v - b.tied_lb(&h, &st, &sch, f64::INFINITY)) / v
            );
        }
        eprintln!("{line}");
        Ok(())
    }
    /// CSR2_PRUNE_VERIFY=1 (diagnostics): race the batch exactly too and check the abandonment
    /// contract (finished lanes bit-identical, every bound >= cutoff and <= the exact value).
    fn verify(
        &self,
        inp: &SweepInput,
        out: &[Result<Option<f64>, f64>],
        cutoff: f64,
        threads: usize,
    ) -> Result<(), String> {
        let exact = core_sweep::sweep(
            &self.car,
            &self.tn,
            &self.pre,
            inp,
            self.frame_count,
            self.dist,
            self.maxt,
            self.metric,
            threads,
            core_sweep::Mode::Lanes,
        )?;
        for (j, (o, e)) in out.iter().zip(&exact).enumerate() {
            let ev = match e {
                Some(x) if !x.is_nan() => *x,
                _ => f64::INFINITY,
            };
            match o {
                Ok(m) => {
                    if m.map(f64::to_bits) != e.map(f64::to_bits) {
                        return Err(format!(
                            "prune verify: candidate {j} finished {m:?} exact {e:?}"
                        ));
                    }
                }
                Err(lb) => {
                    if !(*lb >= cutoff && *lb <= ev) {
                        return Err(format!(
                            "prune verify: candidate {j} bound {lb} cutoff {cutoff} exact {ev}"
                        ));
                    }
                }
            }
        }
        PRUNE_VERIFIED.fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    /// Record one candidate outcome: an exact metric (NaN = not reached = +inf) or an abandoning
    /// lower bound; returns the value the searches see.
    fn store(&mut self, k: &[Option<i32>], r: Result<Option<f64>, f64>) -> f64 {
        match r {
            Ok(m) => {
                let v = match m {
                    Some(x) if !x.is_nan() => x,
                    _ => f64::INFINITY,
                };
                self.lower.remove(k);
                self.map.insert_ref(k, v);
                v
            }
            Err(lb) => {
                if self.lower.get(k).is_none_or(|old| lb > old) {
                    self.lower.insert_ref(k, lb);
                }
                lb
            }
        }
    }
    /// The bound to race candidates of `base`'s control count against `cutoff`, if abandonment
    /// applies (finite cutoff, lane mode, a bound for this race, switch on, not `plain`).
    fn bound_for(
        &mut self,
        base: &[Option<i32>],
        mode: core_sweep::Mode,
        cutoff: f64,
    ) -> Result<Option<Arc<RaceBound>>, String> {
        if !(cutoff.is_finite()
            && mode == core_sweep::Mode::Lanes
            && prune_enabled()
            && prune_goal(self.metric))
            || self.plain
        {
            return Ok(None);
        }
        let base_ctl = core_sweep::controls_of(base, self.frame_count)?;
        Ok(self.race_bound(&base_ctl))
    }
}
struct SearchEval<'a> {
    cache: &'a mut RaceCache,
    misses: usize,
    threads: usize,
    mode: core_sweep::Mode,
}
impl Evaluator for SearchEval<'_> {
    fn input_grid(&self) -> Option<i32> {
        crate::kernel::car_grid(&self.cache.car)
    }
    fn run(&mut self, c: &[Option<i32>]) -> Result<f64, String> {
        let n = c.len() - 1;
        let shifts: Vec<_> = c[..n].iter().map(|v| v.unwrap()).collect();
        let ctl = Controls::new(&shifts, c[n], self.cache.frame_count)?;
        let (v, missed) = self.cache.run_key(c.to_vec(), ctl)?;
        self.misses += usize::from(missed);
        Ok(v)
    }
    fn speculate(&self) -> bool {
        self.threads > 1
            && crate::pool::speculation_enabled()
            && crate::pool::has_spare(self.threads)
            && self.mode == core_sweep::Mode::Lanes
    }
    fn prefetch(
        &mut self,
        c: &[Option<i32>],
        jobs: &[(Vec<usize>, Vec<Control>)],
    ) -> Result<(), String> {
        self.cache.prefetch(c, jobs, self.threads, self.mode)
    }
    fn prefetch_cut(
        &mut self,
        c: &[Option<i32>],
        jobs: &[(Vec<usize>, Vec<Control>)],
        cutoff: f64,
    ) -> Result<(), String> {
        self.cache
            .prefetch_cut(c, jobs, self.threads, self.mode, cutoff)
    }
    fn batch_cut(
        &mut self,
        c: &[Option<i32>],
        vary: &[usize],
        candidates: &[Control],
        cutoff: f64,
    ) -> Result<Vec<f64>, String> {
        let (v, misses) =
            self.cache
                .batch_values_cut(c, vary, candidates, self.threads, self.mode, cutoff)?;
        self.misses += misses;
        Ok(v)
    }
    fn batch(
        &mut self,
        c: &[Option<i32>],
        vary: &[usize],
        candidates: &[Control],
    ) -> Result<Vec<f64>, String> {
        let (v, misses) = self
            .cache
            .batch_values(c, vary, candidates, self.threads, self.mode)?;
        self.misses += misses;
        Ok(v)
    }
}

/// Mid-race candidate abandonment switch (2026-09-30au; CSR2_NO_PRUNE=1 disables it for A/B runs).
pub fn prune_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_NO_PRUNE").is_none());
    // track conditions: the dry-race bounds do not describe the race (TRACK_CONDITIONS.md)
    *ON && !crate::kernel::weather_active()
}

/// CSR2_PRUNE_VERIFY=1: check every bounded batch against an exact sweep (diagnostics).
pub fn prune_verify() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_PRUNE_VERIFY").is_some());
    *ON
}
/// Candidates checked by CSR2_PRUNE_VERIFY.
pub static PRUNE_VERIFIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Goals that race bounded (mid-race abandonment, launch-table cut): the half mile, and since
/// 2026-10-13 the quarter mile (CSR2_NO_PRUNE_QM=1 restores its plain sweep for A/B runs).
/// Quarter-mile searches were measured slower with abandonment on 2026-09-30av; with the
/// schedule bound (2026-10-06) they are faster with identical results (2026-10-13: Emira i4
/// open -29 %, Huracan / Mustang / GT-R fixed S6 -34 / -15 / -49 %).
pub fn prune_goal(metric: i32) -> bool {
    static QM: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_NO_PRUNE_QM").is_none());
    metric == 1 || (metric == 0 && *QM)
}

#[cfg(test)]
mod memo_tests {
    use super::*;

    #[test]
    fn compact_memo_matches_vector_keys_including_unusual_controls() {
        let mut memo = ControlMemo::default();
        let mut reference = crate::pool::FxHashMap::default();
        let mut keys = vec![
            vec![],
            vec![None],
            vec![Some(0)],
            vec![Some(65533)],
            vec![Some(65534)],
            vec![Some(-1)],
            vec![Some(i32::MAX)],
            vec![Some(i32::MIN)],
            vec![None; 9],
        ];
        let mut seed = 731u64;
        for n in 0..12000 {
            let mut key = Vec::new();
            for _ in 0..n % 11 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                key.push(if seed.is_multiple_of(7) {
                    None
                } else {
                    Some(((seed >> 32) % 70000) as i32 - 100)
                });
            }
            keys.push(key);
        }
        for (i, key) in keys.iter().enumerate() {
            memo.insert(key.clone(), i as f64);
            reference.insert(key.clone(), i as f64);
        }
        assert_eq!(memo.len(), reference.len());
        for key in &keys {
            assert_eq!(memo.get(key), reference.get(key));
        }
    }

    #[test]
    fn forks_share_snapshots_but_keep_new_writes_and_overrides_private() {
        let a = vec![Some(12), None];
        let b = vec![Some(-1); 9];
        let mut root = ControlMemo::default();
        root.insert(a.clone(), 1.0);
        root.insert(b.clone(), 2.0);
        let mut left = root.fork();
        let right = root.fork();
        assert!(Arc::ptr_eq(
            left.parent.as_ref().unwrap(),
            right.parent.as_ref().unwrap()
        ));
        root.insert(a.clone(), 3.0);
        left.insert(a.clone(), 4.0);
        left.insert(vec![Some(99)], 5.0);
        assert_eq!(root.get(&a), Some(&3.0));
        assert_eq!(left.get(&a), Some(&4.0));
        assert_eq!(right.get(&a), Some(&1.0));
        assert_eq!(right.get(&b), Some(&2.0));
        assert_eq!(right.get(&[Some(99)]), None);
        assert_eq!(root.len(), 2);
        assert_eq!(left.len(), 3);
        let nested = left.fork();
        left.insert(b.clone(), 6.0);
        assert_eq!(nested.get(&b), Some(&2.0));
        assert_eq!(nested.get(&a), Some(&4.0));
        let mut merged = ControlMemo::default();
        merged.absorb(&nested, false, None);
        assert_eq!(merged.get(&a), Some(&4.0));
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn compact_lower_rounds_only_down_and_round_trips_common_controls() {
        let c = vec![Some(1), Some(4093), None, Some(77)];
        let k = packed_lower(&c).unwrap();
        assert_eq!(unpack_lower(k), c);
        assert_eq!(std::mem::size_of::<(PackedLower, f32)>(), 16);
        for x in [
            7.866236686706543,
            1.0000000596046448,
            f32::MAX as f64 * 1.00000001,
        ] {
            assert!((conservative_lower_f32(x) as f64) <= x);
        }
        assert!(packed_lower(&[Some(4094)]).is_none());
        assert!(packed_lower(&[Some(1); 9]).is_none());
    }

    #[test]
    fn absorbing_bounds_keeps_maximum_and_excludes_exact_values() {
        let a = vec![Some(1)];
        let b = vec![Some(-1); 9];
        let mut exact = ControlMemo::default();
        exact.insert(a.clone(), 7.0);
        let mut lower = LowerMemo::default();
        lower.insert(b.clone(), 4.0);
        let mut branch = lower.fork();
        branch.insert(a.clone(), 3.0);
        branch.insert(b.clone(), 5.0);
        lower.absorb(&branch, Some(&exact));
        assert_eq!(lower.get(&a), None);
        assert_eq!(lower.get(&b), Some(5.0));
        let mut smaller = LowerMemo::default();
        smaller.insert(b.clone(), 2.0);
        lower.absorb(&smaller, None);
        assert_eq!(lower.get(&b), Some(5.0));
    }
}
