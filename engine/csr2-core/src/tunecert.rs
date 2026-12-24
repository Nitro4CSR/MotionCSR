//! Lattice tune certificate (2026-10-10): the tunes of the FD x NR x TP lattice that beat a known
//! one under a fixed launch and fixed controls, found by racing every candidate tune on the exact
//! kernel.  Serves every goal: the 0-60 / 0-100 mph sprints and the speed traps, whose metric
//! the finish-time bounds of `tuneproof` do not describe, and the quarter / half mile wherever
//! those bounds cannot be built.
//!
//! It saves work only with facts that hold exactly:
//!
//! * **Composed tunes.**  A tune is put together from its final-drive, nitrous and tyre parts
//!   (`TuneSetup::compose`, the same operations as `TuneSetup::constants`).
//! * **Shared start.**  The nitrous ratio enters a race only through `nos_start`, `nos_hp` and
//!   `mass_nos`.  The kernel reads them only while nitrous is in use, which takes the nitrous
//!   input (on a fixed frame of the controls) or the clutch-launch boost; until then
//!   `nitrous_left` holds `nos_start` untouched.  So without the boost, every NR row of an
//!   (FD, TP) pair races exactly like the first one up to the frame of the nitrous input: that
//!   row races there once, and each row continues from that state with its own `nos_start`.  A
//!   race that never uses nitrous (it ends first, or the input comes before the HUD gate) is the
//!   same race for every row.
//! * **Bounds** (`Cut`), valid for every race of the kernel, that drop tunes which cannot beat
//!   the known one (`CSR2_NO_CERT_CUT=1` switches them off):
//!   - speed traps: no frame lets the speed grow past the redline speed of the top gear by more
//!     than one frame's grip-limited growth, so a tune whose bound is below the known trap speed
//!     is not raced at all;
//!   - 0-60 / 0-100 mph: a race short of the goal speed has a goal time of at least its clock
//!     plus the frames the grip-limited growth needs to reach the goal speed, so it stops once
//!     that is past the known time.
//!
//! Debug: `CSR2_CERT_VERIFY=1` checks every composed tune against `constants` and the result
//! against scalar reference races of every candidate key.

use rayon::prelude::*;

use crate::kernel::{Car, Controls, MAX_GEARS, Pre, State, Tune};
use crate::tune_search::Key;
use crate::tune_setup::{FdPart, NrPart, TpPart, TuneSetup};

/// The race of a lattice certificate: launch, controls, goal and tune lattice.
pub struct Lattice<'a> {
    pub car: &'a Car,
    pub pre: Pre,
    pub ctl: Controls,
    pub dist: f64,
    pub maxt: f64,
    pub metric: i32,
    pub setup: &'a TuneSetup,
    /// final drive, nitrous ratio and tyre pressure values
    pub axes: &'a [Vec<f64>; 3],
}

/// Candidate keys: per (FD, TP) pair its NR rows, ascending.
pub type Rows = Vec<((usize, usize), Vec<usize>)>;

/// The keys that beat the known tune, with their exact values.
#[derive(Clone, Debug, Default)]
pub struct LatticeRun {
    /// (value, key) ascending: every candidate key that beats the known tune
    pub below: Vec<(f64, Key)>,
    /// races run (a row continued from a shared start counts as one)
    pub raced: usize,
    /// rows given by the race of another row of their pair
    pub collapsed: usize,
    /// races stopped, or not started, because a bound shows they cannot beat the known tune
    pub stopped: usize,
}

/// The axis parts of the lattice's tunes.
struct Parts {
    fd: Vec<FdPart>,
    nr: Vec<NrPart>,
    tp: Vec<TpPart>,
}
impl Parts {
    #[inline]
    fn tune(&self, setup: &TuneSetup, k: Key) -> Tune {
        setup.compose(&self.fd[k[0]], &self.nr[k[1]], &self.tp[k[2]])
    }
}

/// (v, k) beats `known`: smaller value, ties by the smaller key (`min_value_key`).
#[inline]
fn beats(v: f64, k: Key, known: (f64, Key)) -> bool {
    v < known.0 || (v == known.0 && k < known.1)
}

/// Bounds that stop races which cannot beat the known tune (`Lattice::cut`).
enum Cut {
    None,
    /// 0-60 / 0-100 mph: the milestone index of the goal and its speed (mph); `vb60` / `vb`:
    /// the largest speeds (m/s) below 60 mph and below the goal speed; `grip`: the grip-curve
    /// factor bound of the growth bound (`grip_max`), if the car meets its preconditions.
    Sprint {
        goal: u8,
        th: f32,
        vb60: f64,
        vb: f64,
        grip: Option<f64>,
    },
    /// Speed traps.  `vred[f][g]`: the largest speed at which the engine is not over the redline
    /// in any gear >= g (final-drive row f); `gmax`: the largest grip-curve factor.
    Trap {
        vred: Vec<[f64; MAX_GEARS + 2]>,
        gmax: f64,
    },
}

/// Largest binary32 x >= 0 with `pred(x)` true, for `pred` true at 0 and monotone (true, then
/// false); `None` if it holds up to `hi`.
fn largest_f32(hi: f32, pred: impl Fn(f32) -> bool) -> Option<f32> {
    if pred(hi) {
        return None;
    }
    let (mut lo, mut up) = (0u32, hi.to_bits()); // pred(lo) true, pred(up) false
    while up - lo > 1 {
        let mid = lo + (up - lo) / 2;
        if pred(f32::from_bits(mid)) {
            lo = mid;
        } else {
            up = mid;
        }
    }
    Some(f32::from_bits(lo))
}

/// The largest grip-curve factor of the kernel's grip limit, with the signs a growth bound
/// needs (`None` otherwise): a grip limit >= 0, resistances >= 0 and a drive <= 0 over the redline.
fn grip_max(car: &Car) -> Option<f64> {
    // grip factor: the curve at wheelspin 0 .. spin_max (piecewise linear, also
    // where `curve_u` extrapolates), at the ends and at every sample in between
    let (gmin, gmax) = match &car.grip {
        None => (1.0f64, 1.0f64),
        Some(g) if car.grip_span == 0.0 => {
            let x = crate::kernel::curve_u(g, 0.0) as f64;
            (x, x)
        }
        Some(g) => {
            let us = [
                (0.0f32 - car.grip_lo) / car.grip_span,
                (car.spin_max.max(0.0) - car.grip_lo) / car.grip_span,
            ];
            let (lo, hi) = (us[0].min(us[1]), us[0].max(us[1]));
            let (mut mn, mut mx) = (f64::INFINITY, f64::NEG_INFINITY);
            let mut see = |x: f64| {
                mn = mn.min(x);
                mx = mx.max(x);
            };
            for u in us {
                see(crate::kernel::curve_u(g, u) as f64);
            }
            for (k, &x) in g.samples().iter().enumerate() {
                let u = g.step() as f64 * k as f64;
                if u >= lo as f64 && u <= hi as f64 {
                    see(x as f64);
                }
            }
            (mn, mx)
        }
    };
    // signs the bound relies on: a grip limit >= 0, resistances >= 0, and a drive
    // <= 0 over the redline
    let nonneg = [
        car.efric_max,
        car.peak_hp,
        car.misfire,
        car.tplm,
        car.limp,
        car.dampening,
    ];
    if !gmax.is_finite()
        || !(gmin >= 1e-6)
        || nonneg.iter().any(|x| !(*x >= 0.0))
        || !(car.dt > 0.0)
        || !(car.redline >= 0.0)
    {
        return None;
    }
    Some(gmax * (1.0 + 1e-5))
}

/// Bound on the speed gained in one frame (m/s): the drive is at most the grip limit and every
/// resistance is >= 0 (`grip_max`), and the mass is the tune's normal or nitrous mass.
fn grow(car: &Car, gmax: f64, tn: &Tune) -> Option<f64> {
    let m = (tn.mass_normal.min(tn.mass_nos)) as f64;
    if !(m > 0.0)
        || !(tn.k_drag >= 0.0)
        || !(tn.rolling >= 0.0)
        || !(tn.grip_n >= 0.0)
        || !(tn.grip_nos >= 0.0)
    {
        return None;
    }
    let limit = (tn.grip_n.max(tn.grip_nos)) as f64 * gmax;
    Some((car.dt as f64 * limit / m) * (1.0 + 1e-4) + 1e-4)
}

impl Cut {
    /// The bound of `lat`'s goal, or `Cut::None` where the car's constants do not meet its
    /// preconditions.
    fn new(lat: &Lattice, parts: &Parts) -> Cut {
        let car = lat.car;
        match lat.metric {
            crate::kernel::M_060 | crate::kernel::M_0100 => {
                let (goal, th) = if lat.metric == crate::kernel::M_060 {
                    (1u8, 60.0f32)
                } else {
                    (2, 100.0)
                };
                // The milestone time t = timer - over / accel is at least the timer of the frame
                // before the milestone frame when the speed before it is at most the threshold
                // speed of `over` (`-th * NEG_MPS_PER_MPH`): then over <= v - v_prev.  Speeds
                // below the threshold in mph must lie at or below it.
                let below = |th: f32| {
                    let thp = -(th * crate::kernel::NEG_MPS_PER_MPH);
                    largest_f32(1.0e4, |v| v * car.mph < th).filter(|&vb| vb <= thp)
                };
                match (below(60.0), below(th)) {
                    (Some(vb60), Some(vb)) if car.dt > 0.0 => Cut::Sprint {
                        goal,
                        th,
                        vb60: vb60 as f64,
                        vb: vb as f64,
                        grip: grip_max(car),
                    },
                    _ => Cut::None,
                }
            }
            crate::kernel::M_TRAP_QM | crate::kernel::M_TRAP_HM => {
                let Some(gmax) = grip_max(car) else {
                    return Cut::None;
                };
                let ng = car.ngears as usize;
                let diameter = car.r + car.r;
                let gden = diameter * car.pi_f32;
                let mut vred = Vec::with_capacity(parts.fd.len());
                for fp in &parts.fd {
                    // over_pre <= 0 of the kernel, in its binary32 operations
                    let mut row = [f64::INFINITY; MAX_GEARS + 2];
                    let mut suffix = 0.0f64;
                    for g in (1..=ng).rev() {
                        let c = fp.combined[g];
                        if !(c > 0.0) {
                            return Cut::None;
                        }
                        let Some(v) =
                            largest_f32(1.0e5, |v| ((v * 60.0f32) / gden) * c - car.redline <= 0.0)
                        else {
                            return Cut::None;
                        };
                        suffix = suffix.max(v as f64);
                        row[g] = suffix;
                    }
                    row[0] = row[1];
                    vred.push(row);
                }
                Cut::Trap { vred, gmax }
            }
            _ => Cut::None,
        }
    }

    /// Trap speed bound (mph) of a race in state `s` (between frames) with tune `tn` on
    /// final-drive row `f`.  In a frame whose engine is over the redline the drive is not
    /// positive, so the speed does not grow (nor in neutral); otherwise the speed is at most the
    /// redline speed of that frame's gear and grows by at most the grip limit over the mass.
    /// Every frame from `s` on keeps the speed at or below max(v, redline speed + that growth).
    fn trap_ub(car: &Car, vred: &[f64; MAX_GEARS + 2], gmax: f64, s: &State, tn: &Tune) -> f64 {
        let Some(grow) = grow(car, gmax, tn) else {
            return f64::INFINITY;
        };
        let vr = vred[(s.gear.max(1) as usize).min(MAX_GEARS + 1)];
        let v = (s.v as f64).max(vr * (1.0 + 1e-6) + grow);
        v * car.mph as f64 * (1.0 + 1e-6)
    }
}

impl Lattice<'_> {
    /// Race lane batches of `states` (one frame clock) with per-lane `tunes` to the end, or to
    /// frame `stop` (>= 0).  States are advanced in place.
    fn advance(&self, tunes: &[Tune], states: &mut [State], stop: i32) {
        let ((nr_fn, w), _) = crate::sweep::active_nr_variant();
        let ctls = vec![self.ctl; w];
        for (st, tn) in states.chunks_mut(w).zip(tunes.chunks(w)) {
            nr_fn(
                self.car,
                &tn[0],
                tn,
                st,
                &ctls[..st.len()],
                self.dist,
                self.maxt,
                stop,
            );
        }
    }

    #[inline]
    fn value(&self, s: &State) -> Option<f64> {
        s.metric_value(self.metric).filter(|x| !x.is_nan())
    }

    /// Race `states` (one frame clock, per-lane `tunes`) to the end; the sprint bound stops the
    /// races that can no longer beat `known` (`None`, counted in `stopped`).
    ///
    /// Sprint bound: a race short of the goal speed whose milestone frame is still to come gets
    /// a goal time t = timer - over / accel of that frame, which is at least the timer of the
    /// frame before it when the speed before it lies at or below the threshold speed of `over`
    /// (`Cut::new`).  That holds when the race already passed the milestone before the goal
    /// (60 mph for 0-100), and for 0-100 also short of 60 mph when one frame cannot take the
    /// speed from below 60 to 100 mph (`grow`).  With `grow`, the goal frame is also at least
    /// (goal speed - speed) / growth frames away.
    fn finish(
        &self,
        cut: &Cut,
        known: (f64, Key),
        tunes: &[Tune],
        states: &mut [State],
        stopped: &mut usize,
    ) -> Vec<Option<f64>> {
        let (goal, th, vb60, vb, grip) = match *cut {
            Cut::Sprint {
                goal,
                th,
                vb60,
                vb,
                grip,
            } if known.0.is_finite() => (goal, th, vb60, vb, grip),
            _ => {
                self.advance(tunes, states, -1);
                return states.iter().map(|s| self.value(s)).collect();
            }
        };
        let car = self.car;
        let dt = car.dt as f64;
        let margin = 1e-5;
        // smallest speed at the goal speed
        let vup = f32::from_bits((vb as f32).to_bits() + 1) as f64;
        // lower bound of the goal time of a race in state `s`, if the bound applies
        let lb = |s: &State, t: &Tune| -> Option<f64> {
            let d = grip.and_then(|g| grow(car, g, t));
            let below_goal = s.v * car.mph < th;
            let ok = (s.sm_idx + 1 == goal && below_goal)
                || (goal == 2
                    && s.sm_idx == 0
                    && s.v * car.mph < 60.0
                    && d.is_some_and(|d| vb60 + d <= vb));
            if !ok {
                return None;
            }
            let frames = match d {
                Some(d) if d > 0.0 => (((vup - s.v as f64) / d).ceil() - 1.0).max(0.0),
                _ => 0.0,
            };
            Some(s.milestone_timer as f64 + frames * dt * (1.0 - 1e-6) - margin)
        };
        let mut out: Vec<Option<f64>> = vec![None; states.len()];
        let mut idx: Vec<usize> = (0..states.len()).collect();
        let mut tn: Vec<Tune> = tunes.to_vec();
        let mut st: Vec<State> = states.to_vec();
        loop {
            let (mut ni, mut ntn, mut nst) = (Vec::new(), Vec::new(), Vec::new());
            for ((i, t), s) in idx.into_iter().zip(tn).zip(st) {
                if s.finished {
                    out[i] = self.value(&s);
                } else if lb(&s, &t).is_some_and(|b| b > known.0) {
                    *stopped += 1; // no value: it cannot beat `known`
                } else {
                    ni.push(i);
                    ntn.push(t);
                    nst.push(s);
                }
            }
            (idx, tn, st) = (ni, ntn, nst);
            if st.is_empty() {
                break;
            }
            let fi = st[0].frame_index;
            self.advance(&tn, &mut st, fi.saturating_add(4));
        }
        out
    }

    /// The rows of a few pairs: the keys that beat `known`, and the counts (raced, collapsed).
    fn pairs(
        &self,
        parts: &Parts,
        cut: &Cut,
        rows: &[((usize, usize), Vec<usize>)],
        known: (f64, Key),
    ) -> (Vec<(f64, Key)>, usize, usize, usize) {
        let mut out = Vec::new();
        let (mut raced, mut collapsed, mut stopped) = (0usize, 0usize, 0usize);
        // speed traps: keys whose trap speed bound at the green light cannot beat `known`
        let pruned: Rows;
        let rows = if let Cut::Trap { vred, gmax } = cut {
            let target = -known.0;
            let car = self.car;
            pruned = rows
                .iter()
                .map(|((f, t), r)| {
                    let keep: Vec<usize> = r
                        .iter()
                        .copied()
                        .filter(|&n| {
                            let tn = parts.tune(self.setup, [*f, n, *t]);
                            let s0 = State::init(car, &tn, &self.pre);
                            !(Cut::trap_ub(car, &vred[*f], *gmax, &s0, &tn) < target)
                        })
                        .collect();
                    stopped += r.len() - keep.len();
                    ((*f, *t), keep)
                })
                .filter(|(_, r)| !r.is_empty())
                .collect();
            &pruned[..]
        } else {
            rows
        };
        let tune = |k: Key| parts.tune(self.setup, k);
        let keep = |v: Option<f64>, k: Key, out: &mut Vec<(f64, Key)>| {
            if let Some(v) = v
                && beats(v, k, known)
            {
                out.push((v, k));
            }
        };
        if self.pre.launch_frame > 0 {
            // the clutch-launch boost uses nitrous from the launch: every row races on its own
            let keys: Vec<Key> = rows
                .iter()
                .flat_map(|((f, t), r)| r.iter().map(move |&n| [*f, n, *t]))
                .collect();
            let tns: Vec<Tune> = keys.iter().map(|&k| tune(k)).collect();
            let mut st: Vec<State> = tns
                .iter()
                .map(|t| State::init(self.car, t, &self.pre))
                .collect();
            let vals = self.finish(cut, known, &tns, &mut st, &mut stopped);
            for (k, v) in keys.iter().zip(vals) {
                keep(v, *k, &mut out);
            }
            return (out, keys.len(), 0, stopped);
        }
        // 1. the first row of every pair: to the nitrous input frame, and on to the end
        let nos = self.ctl.nos_frame;
        let reps: Vec<Key> = rows.iter().map(|((f, t), r)| [*f, r[0], *t]).collect();
        let tns: Vec<Tune> = reps.iter().map(|&k| tune(k)).collect();
        let mut st: Vec<State> = tns
            .iter()
            .map(|t| State::init(self.car, t, &self.pre))
            .collect();
        self.advance(&tns, &mut st, nos.max(0));
        // (races that ended before that frame are done; the rest share its clock)
        let mut end = st.clone();
        let open: Vec<usize> = (0..st.len()).filter(|&i| !st[i].finished).collect();
        let otns: Vec<Tune> = open.iter().map(|&i| tns[i]).collect();
        let mut ost: Vec<State> = open.iter().map(|&i| st[i]).collect();
        self.advance(&otns, &mut ost, -1);
        for (&i, s) in open.iter().zip(ost) {
            end[i] = s;
        }
        raced += reps.len();
        // 2. the other rows from the nitrous input frame, where the input takes (a race that
        // never used nitrous is the same race for every row)
        let mut keys = Vec::new();
        let mut btns = Vec::new();
        let mut bst = Vec::new();
        for (((k, s), e), (_, r)) in reps.iter().zip(&st).zip(&end).zip(rows) {
            let v = self.value(e);
            keep(v, *k, &mut out);
            if !e.has_used_nitrous {
                for &n in &r[1..] {
                    keep(v, [k[0], n, k[2]], &mut out);
                }
                collapsed += r.len() - 1;
                continue;
            }
            for &n in &r[1..] {
                let key = [k[0], n, k[2]];
                let tn = tune(key);
                let mut b = *s;
                b.nitrous_left = tn.nos_start;
                keys.push(key);
                btns.push(tn);
                bst.push(b);
            }
        }
        let vals = self.finish(cut, known, &btns, &mut bst, &mut stopped);
        raced += keys.len();
        for (k, v) in keys.iter().zip(vals) {
            keep(v, *k, &mut out);
        }
        (out, raced, collapsed, stopped)
    }

    /// Race the candidate keys `rows` (`None`: the whole lattice) and return every key that
    /// beats `known` (smaller value; equal value and smaller key), with its exact value.
    pub fn race(
        &self,
        rows: Option<Rows>,
        known: (f64, Key),
        threads: usize,
    ) -> Result<LatticeRun, String> {
        let [nf, nn, nt] = [self.axes[0].len(), self.axes[1].len(), self.axes[2].len()];
        if self.setup.gears() != self.car.ngears as usize {
            return Err("tune setup and car disagree on the gear count".into());
        }
        let parts = Parts {
            fd: self.axes[0]
                .iter()
                .map(|&v| self.setup.fd_part(v))
                .collect(),
            nr: self.axes[1]
                .iter()
                .map(|&v| self.setup.nr_part(v))
                .collect(),
            tp: self.axes[2]
                .iter()
                .map(|&v| self.setup.tp_part(v))
                .collect(),
        };
        let rows: Rows = match rows {
            Some(r) => r.into_iter().filter(|(_, n)| !n.is_empty()).collect(),
            None => (0..nf)
                .flat_map(|f| (0..nt).map(move |t| ((f, t), (0..nn).collect())))
                .collect(),
        };
        if rows.iter().any(|((f, t), r)| {
            *f >= nf
                || *t >= nt
                || r.windows(2).any(|w| w[0] >= w[1])
                || r.last().is_some_and(|&n| n >= nn)
        }) {
            return Err("lattice certificate: invalid candidate rows".into());
        }
        // tasks of a few lane batches of pairs each
        let ((_, w), _) = crate::sweep::active_nr_variant();
        let chunk = w * 4;
        let cut =
            if std::env::var_os("CSR2_NO_CERT_CUT").is_some() || crate::kernel::weather_active() {
                Cut::None
            } else {
                Cut::new(self, &parts)
            };
        let outs: Vec<_> = crate::pool::run(threads, || {
            rows.par_chunks(chunk)
                .with_max_len(1)
                .map(|ch| self.pairs(&parts, &cut, ch, known))
                .collect()
        });
        let mut run = LatticeRun::default();
        for (b, r, c, x) in outs {
            run.below.extend(b);
            run.raced += r;
            run.collapsed += c;
            run.stopped += x;
        }
        run.below
            .sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        if std::env::var_os("CSR2_CERT_VERIFY").is_some() {
            self.verify(&parts, &rows, known, &run, threads)?;
        }
        Ok(run)
    }

    /// Debug check of a run: composed tunes and scalar reference races of every candidate key.
    fn verify(
        &self,
        parts: &Parts,
        rows: &Rows,
        known: (f64, Key),
        run: &LatticeRun,
        threads: usize,
    ) -> Result<(), String> {
        let keys: Vec<Key> = rows
            .iter()
            .flat_map(|((f, t), r)| r.iter().map(move |&n| [*f, n, *t]))
            .collect();
        let g = self.car.ngears;
        let res: Vec<Result<Option<(f64, Key)>, String>> = crate::pool::run(threads, || {
            keys.par_iter()
                .map(|&k| {
                    let want = Tune::from_values(
                        g,
                        &self.setup.constants(
                            self.axes[0][k[0]],
                            self.axes[1][k[1]],
                            self.axes[2][k[2]],
                        )?,
                    )?;
                    let tn = parts.tune(self.setup, k);
                    assert!(
                        tn.bits_eq(&want),
                        "lattice certificate: composed tune of {k:?}"
                    );
                    let mut s = State::init(self.car, &tn, &self.pre);
                    crate::kernel::run(&mut s, self.car, &tn, &self.ctl, self.dist, self.maxt, -1);
                    Ok(self
                        .value(&s)
                        .filter(|&v| beats(v, k, known))
                        .map(|v| (v, k)))
                })
                .collect()
        });
        let mut want = Vec::new();
        for r in res {
            if let Some(x) = r? {
                want.push(x);
            }
        }
        want.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let bits = |v: &[(f64, Key)]| v.iter().map(|(x, k)| (x.to_bits(), *k)).collect::<Vec<_>>();
        eprintln!(
            "CERT_VERIFY tunecert {} keys, {} beat {:?}; first {:?}",
            keys.len(),
            run.below.len(),
            known,
            run.below.first()
        );
        assert_eq!(
            bits(&run.below),
            bits(&want),
            "lattice certificate differs from the scalar races"
        );
        Ok(())
    }
}
