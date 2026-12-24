//! Ordered tune-search policies; evaluators and all loops execute without Python.
use std::collections::{BTreeSet, HashMap};
pub type Key = [usize; 3];
pub trait Evaluator {
    fn evaluate(&mut self, k: Key) -> Result<f64, String>;
    /// 2026-09-30ao: evaluate several independent keys (parallel where the evaluator supports it).
    /// Callers still consume the values in their serial order, so results are unchanged.
    fn evaluate_many(&mut self, keys: &[Key]) -> Result<Vec<f64>, String> {
        keys.iter().map(|&k| self.evaluate(k)).collect()
    }
    /// Called when a serial loop consumes a value that `evaluate_many` prefetched, at the point where
    /// the serial loop would have called `evaluate` (keeps visit bookkeeping in serial order).
    fn note(&mut self, _k: Key) {}
}
/// Evaluate the keys a serial loop is about to request, into `pre` (skipping memoized ones).
fn prefetch_keys<E: Evaluator>(
    ev: &mut E,
    memo: &HashMap<Key, f64>,
    pre: &mut HashMap<Key, f64>,
    keys: &[Key],
) -> Result<(), String> {
    let mut todo = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for &k in keys {
        if !memo.contains_key(&k) && !pre.contains_key(&k) && seen.insert(k) {
            todo.push(k);
        }
    }
    if todo.len() < 2 {
        return Ok(());
    }
    let vals = ev.evaluate_many(&todo)?;
    for (k, v) in todo.into_iter().zip(vals) {
        pre.insert(k, v);
    }
    Ok(())
}
pub struct SeedResult {
    pub value: f64,
    pub key: Key,
    pub evaluated: Vec<(Key, f64)>,
}
pub fn local_sweep<E: Evaluator>(
    ev: &mut E,
    dims: Key,
    mut key: Key,
    mut best: f64,
    passes: i64,
) -> Result<(f64, Key), String> {
    if dims.contains(&0) || (0..3).any(|a| key[a] >= dims[a]) {
        return Err("invalid tune axes/index".into());
    }
    for _ in 0..passes.max(0) {
        let before = best;
        for ax in [1, 0, 2] {
            if dims[ax] < 2 {
                continue;
            }
            // 2026-09-30ao: the axis' candidate keys do not depend on improvements inside the axis (only
            // the skipped index does), so they are evaluated in parallel first and consumed in order.
            let keys: Vec<Key> = (0..dims[ax])
                .map(|j| {
                    let mut k = key;
                    k[ax] = j;
                    k
                })
                .filter(|k| *k != key)
                .collect();
            let mut pre: HashMap<Key, f64> = HashMap::new();
            if keys.len() > 1 {
                let vals = ev.evaluate_many(&keys)?;
                for (k, v) in keys.iter().zip(vals) {
                    pre.insert(*k, v);
                }
            }
            for j in 0..dims[ax] {
                let mut k = key;
                k[ax] = j;
                if k == key {
                    continue;
                }
                let v = match pre.get(&k) {
                    Some(&v) => {
                        ev.note(k);
                        v
                    }
                    None => ev.evaluate(k)?,
                };
                if v < best {
                    best = v;
                    key = k;
                }
            }
        }
        if !(best < before) {
            break;
        }
    }
    Ok((best, key))
}
fn grid(n: usize, k: usize) -> Vec<usize> {
    if n <= 1 {
        return vec![0];
    }
    let mut v = BTreeSet::from([0, n - 1]);
    for i in 0..k {
        v.insert(((i * (n - 1)) as f64 / (k - 1) as f64).round_ties_even() as usize);
    }
    v.into_iter().collect()
}
pub fn seed_search<E: Evaluator>(
    ev: &mut E,
    axes: &[Vec<f64>; 3],
    passes: i64,
    stride: i64,
    radius: i64,
) -> Result<SeedResult, String> {
    let dims = axes.each_ref().map(Vec::len);
    if dims.contains(&0) {
        return Err("all tune axes must be non-empty".into());
    }
    let ni = (0..dims[1]).fold(0, |i, j| if axes[1][j] > axes[1][i] { j } else { i });
    let ti = (0..dims[2]).fold(0, |i, j| if axes[2][j] < axes[2][i] { j } else { i });
    let mut map = HashMap::new();
    let mut rows = Vec::new();
    let mut pre: HashMap<Key, f64> = HashMap::new();
    // 2026-09-30ao: `pre` holds values prefetched in parallel; `exact` still records rows in the
    // serial request order, so the evaluated list is unchanged.
    fn exact<E: Evaluator>(
        ev: &mut E,
        m: &mut HashMap<Key, f64>,
        p: &HashMap<Key, f64>,
        r: &mut Vec<(Key, f64)>,
        k: Key,
    ) -> Result<f64, String> {
        if let Some(&v) = m.get(&k) {
            return Ok(v);
        }
        let v = match p.get(&k) {
            Some(&v) => {
                ev.note(k);
                v
            }
            None => ev.evaluate(k)?,
        };
        m.insert(k, v);
        r.push((k, v));
        Ok(v)
    }
    {
        let mut ks = vec![[0, ni, ti]];
        for fi in (stride.max(1) as usize..dims[0]).step_by(stride.max(1) as usize) {
            ks.push([fi, ni, ti]);
        }
        prefetch_keys(ev, &map, &mut pre, &ks)?;
    }
    let mut bf = 0;
    let mut bv = exact(ev, &mut map, &pre, &mut rows, [0, ni, ti])?;
    for fi in (stride.max(1) as usize..dims[0]).step_by(stride.max(1) as usize) {
        let v = exact(ev, &mut map, &pre, &mut rows, [fi, ni, ti])?;
        if v < bv {
            bf = fi;
            bv = v;
        }
    }
    {
        let ks: Vec<Key> = ((bf as i64 - radius).max(0)
            ..(bf as i64 + radius + 1).min(dims[0] as i64))
            .map(|fi| [fi as usize, ni, ti])
            .collect();
        prefetch_keys(ev, &map, &mut pre, &ks)?;
    }
    for fi in (bf as i64 - radius).max(0)..(bf as i64 + radius + 1).min(dims[0] as i64) {
        exact(ev, &mut map, &pre, &mut rows, [fi as usize, ni, ti])?;
    }
    let mut best = f64::INFINITY;
    let mut key = None;
    let mut sorted: Vec<_> = map.keys().copied().collect();
    sorted.sort();
    for k in sorted {
        if map[&k] < best {
            best = map[&k];
            key = Some(k);
        }
    }
    if key.is_none() {
        for fi in grid(dims[0], 11) {
            for ni in grid(dims[1], 3) {
                for ti in grid(dims[2], 3) {
                    let k = [fi, ni, ti];
                    let v = exact(ev, &mut map, &pre, &mut rows, k)?;
                    if v < best {
                        best = v;
                        key = Some(k);
                    }
                }
            }
        }
        if key.is_none() {
            return Err(
                "no tune in the lattice finishes within max_time under these controls".into(),
            );
        }
    }
    let mut key = key.unwrap();
    for _ in 0..passes.max(0) {
        let before = best;
        for ax in [1, 0, 2] {
            let center = key;
            let mut local = (best, key);
            {
                let ks: Vec<Key> = (0..dims[ax])
                    .map(|j| {
                        let mut k = center;
                        k[ax] = j;
                        k
                    })
                    .collect();
                prefetch_keys(ev, &map, &mut pre, &ks)?;
            }
            for j in 0..dims[ax] {
                let mut k = center;
                k[ax] = j;
                let v = exact(ev, &mut map, &pre, &mut rows, k)?;
                if v < local.0 {
                    local = (v, k);
                }
            }
            if local.0 < best {
                (best, key) = local;
            }
        }
        if best == before {
            break;
        }
    }
    Ok(SeedResult {
        value: best,
        key,
        evaluated: rows,
    })
}
