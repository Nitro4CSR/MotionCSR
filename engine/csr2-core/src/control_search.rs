//! Exact ordered ports of fastsearch. Candidate order, strict ties and batch boundaries
//! (including duplicate cache misses) are part of the result contract.
pub type Control = Vec<Option<i32>>;
pub type SearchResult = Result<(Control, f64), String>;
pub trait Evaluator {
    /// The input grid of the races (`kernel::car_grid`, 2026-10-30): move steps are multiples of
    /// it.  Required, so no evaluator falls back to every frame by accident.
    fn input_grid(&self) -> Option<i32>;
    fn run(&mut self, c: &[Option<i32>]) -> Result<f64, String>;
    fn batch(
        &mut self,
        c: &[Option<i32>],
        vary: &[usize],
        candidates: &[Control],
    ) -> Result<Vec<f64>, String>;
    /// 2026-09-30ao: whether speculative prefetching is worthwhile now (spare threads).
    fn speculate(&self) -> bool {
        false
    }
    /// Evaluate (memoize) several batches at once; decisions are still made by `batch` calls, which
    /// then read exact memoized values.  Default: nothing.
    fn prefetch(
        &mut self,
        _c: &[Option<i32>],
        _jobs: &[(Vec<usize>, Vec<Control>)],
    ) -> Result<(), String> {
        Ok(())
    }
    /// `batch` with the caller's incumbent (2026-09-30au).  An evaluator may return for a candidate,
    /// instead of its exact value, any valid lower bound that is `>= cutoff`: every search accepts
    /// only a batch minimum strictly below the incumbent, so such a candidate is never accepted and
    /// never the batch's first minimum below it.  Default: exact values.
    fn batch_cut(
        &mut self,
        c: &[Option<i32>],
        vary: &[usize],
        candidates: &[Control],
        _cutoff: f64,
    ) -> Result<Vec<f64>, String> {
        self.batch(c, vary, candidates)
    }
    /// `prefetch` with the incumbent at prefetch time (it only decreases while the prefetched
    /// batches are consumed, so a bound `>= cutoff` stays conclusive).  Default: `prefetch`.
    fn prefetch_cut(
        &mut self,
        c: &[Option<i32>],
        jobs: &[(Vec<usize>, Vec<Control>)],
        _cutoff: f64,
    ) -> Result<(), String> {
        self.prefetch(c, jobs)
    }
}
/// One candidate batch of a `coord` pass: the varied control indices and the candidates.
type CoordBatch = (Vec<usize>, Vec<Control>);

/// Candidate batches of one `coord` pass from control `from` on, for controls `c` (the exact batches
/// the serial pass would request if no control changes).
fn coord_jobs(
    c: &[Option<i32>],
    from: usize,
    span: i32,
    gstep: i32,
) -> Result<Vec<CoordBatch>, String> {
    let n = c.len() - 1;
    let mut jobs = Vec::new();
    for i in from..c.len() {
        let Some(base) = c[i] else {
            continue;
        };
        let (ok, other) = others(c, &[i]);
        if !ok {
            continue;
        }
        let mut candidates = Vec::new();
        for d in (-span..=span).step_by(gstep as usize) {
            let x = offset(base, d)?;
            if x > 0 && (i == n || !other.contains(&x)) {
                candidates.push(vec![Some(x)]);
            }
        }
        if !candidates.is_empty() {
            jobs.push((vec![i], candidates));
        }
    }
    Ok(jobs)
}
/// A search step in frames as a multiple of the input grid (2026-10-30): at 30 FPS only every
/// other frame takes an input, so every move is rounded up to a multiple of 2 frames; controls
/// that start on the grid stay on it.
fn grid_step(step: i32, grid: Option<i32>) -> i32 {
    let g = crate::kernel::grid_step(grid);
    (step + g - 1) / g * g
}
fn first_better(v: &[f64], best: f64) -> Option<usize> {
    let mut j = 0;
    for i in 1..v.len() {
        if v[i] < v[j] {
            j = i;
        }
    }
    if !v.is_empty() && v[j] < best {
        Some(j)
    } else {
        None
    }
}
fn others(c: &[Option<i32>], vary: &[usize]) -> (bool, Vec<i32>) {
    let n = c.len() - 1;
    let mut fixed = Vec::new();
    for (i, x) in c[..n].iter().enumerate() {
        if vary.contains(&i) {
            continue;
        }
        match x {
            Some(v) if *v > 0 && !fixed.contains(v) => fixed.push(*v),
            _ => return (false, fixed),
        }
    }
    (vary.contains(&n) || c[n].is_none_or(|x| x > 0), fixed)
}
fn offset(base: i32, delta: i32) -> Result<i32, String> {
    base.checked_add(delta)
        .ok_or_else(|| "frame arithmetic overflow".into())
}
fn check(c: &[Option<i32>], span: i32, step: i32) -> Result<(), String> {
    if c.is_empty() || span < 0 || step <= 0 {
        Err("missing NOS slot, negative span, or nonpositive step".into())
    } else {
        Ok(())
    }
}
pub fn coord<E: Evaluator>(ev: &mut E, mut c: Control, span: i32, step: i32) -> SearchResult {
    check(&c, span, step)?;
    let gstep = grid_step(step, ev.input_grid());
    let mut best = ev.run(&c)?;
    let n = c.len() - 1;
    loop {
        let before = best;
        let mut stale = true;
        for i in 0..c.len() {
            // 2026-09-30ao: with spare threads, memoize this pass's remaining batches in parallel;
            // re-done after every accepted change (the serial decisions below are unchanged).
            if stale && ev.speculate() {
                let jobs = coord_jobs(&c, i, span, gstep)?;
                if jobs.len() > 1 {
                    ev.prefetch_cut(&c, &jobs, best)?;
                }
                stale = false;
            }
            let Some(base) = c[i] else {
                continue;
            };
            let (ok, other) = others(&c, &[i]);
            if !ok {
                continue;
            }
            let mut candidates = Vec::new();
            for d in (-span..=span).step_by(gstep as usize) {
                let x = offset(base, d)?;
                if x > 0 && (i == n || !other.contains(&x)) {
                    candidates.push(vec![Some(x)]);
                }
            }
            if candidates.is_empty() {
                continue;
            }
            let vals = ev.batch_cut(&c, &[i], &candidates, best)?;
            if let Some(j) = first_better(&vals, best) {
                best = vals[j];
                c[i] = candidates[j][0];
                stale = true;
            }
        }
        if best == before {
            return Ok((c, best));
        }
    }
}
pub fn pairwise<E: Evaluator>(
    ev: &mut E,
    mut c: Control,
    mut best: f64,
    span: i32,
    step: i32,
) -> Result<(Control, f64, bool), String> {
    check(&c, span, step)?;
    let gstep = grid_step(step, ev.input_grid());
    let n = c.len() - 1;
    let idx: Vec<_> = (0..c.len()).filter(|&i| c[i].is_some()).collect();
    let mut improved = false;
    for ia in 0..idx.len() {
        for &b in &idx[ia + 1..] {
            let a = idx[ia];
            let (ok, other) = others(&c, &[a, b]);
            if !ok {
                continue;
            }
            let (ba, bb) = (c[a].unwrap(), c[b].unwrap());
            let mut candidates = Vec::new();
            for da in (-span..=span).step_by(gstep as usize) {
                let xa = offset(ba, da)?;
                if xa <= 0 || (a != n && other.contains(&xa)) {
                    continue;
                }
                for db in (-span..=span).step_by(gstep as usize) {
                    let xb = offset(bb, db)?;
                    if xb <= 0 || (b != n && (other.contains(&xb) || (a != n && xb == xa))) {
                        continue;
                    }
                    candidates.push(vec![Some(xa), Some(xb)]);
                }
            }
            if candidates.is_empty() {
                continue;
            }
            let vals = ev.batch_cut(&c, &[a, b], &candidates, best)?;
            if let Some(j) = first_better(&vals, best) {
                best = vals[j];
                improved = true;
                c[a] = candidates[j][0];
                c[b] = candidates[j][1];
            }
        }
    }
    Ok((c, best, improved))
}
pub fn fine<E: Evaluator>(ev: &mut E, c: Control) -> SearchResult {
    check(&c, 0, 1)?;
    let idx: Vec<_> = (0..c.len()).filter(|&i| c[i].is_some()).collect();
    if idx.len() > 5 {
        return coord(ev, c, 4, 1);
    }
    let best = ev.run(&c)?;
    let mut candidates = Vec::new();
    // every offset in -4..=4 frames on the input grid (9 at 60 FPS, 5 at 30 FPS)
    let g = grid_step(1, ev.input_grid());
    let steps: Vec<i32> = (-4..=4).step_by(g as usize).collect();
    let m = steps.len();
    for mut code in 0..m.pow(idx.len() as u32) {
        let mut cand = c.clone();
        for &i in idx.iter().rev() {
            cand[i] = Some(offset(c[i].unwrap(), steps[code % m])?);
            code /= m;
        }
        if others(&cand, &[]).0 {
            candidates.push(idx.iter().map(|&i| cand[i]).collect());
        }
    }
    let vals = ev.batch_cut(&c, &idx, &candidates, best)?;
    if let Some(j) = first_better(&vals, best) {
        let mut bc = c;
        for (&i, &x) in idx.iter().zip(&candidates[j]) {
            bc[i] = x;
        }
        Ok((bc, vals[j]))
    } else {
        Ok((c, best))
    }
}
pub fn control_stage<E: Evaluator>(ev: &mut E, c: Control, use_pairwise: bool) -> SearchResult {
    let (mut c, mut v) = coord(ev, c, 72, 4)?;
    if use_pairwise {
        loop {
            let (c2, _, imp) = pairwise(ev, c.clone(), v, 72, 8)?;
            if !imp {
                break;
            }
            (c, v) = coord(ev, c2, 72, 4)?;
        }
    }
    fine(ev, c)
}
pub fn quick_controls<E: Evaluator>(ev: &mut E, c: Control) -> SearchResult {
    let (mut c, mut v) = coord(ev, c, 72, 4)?;
    loop {
        let (c2, _, imp) = pairwise(ev, c.clone(), v, 72, 8)?;
        if !imp {
            break;
        }
        (c, v) = coord(ev, c2, 72, 4)?;
    }
    coord(ev, c, 4, 1)
}
