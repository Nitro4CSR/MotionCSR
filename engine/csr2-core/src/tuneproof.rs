//! Certified tune-proof kernels, a line-by-line port of `native_tuneproof.c` (root
//! branch-and-bound over the FD x NR x TP lattice) and `native_tuneproof_line.inc` (NR-line
//! certification on the exact race kernel).
//!
//! Every expression keeps the C operation order in IEEE binary64 (and binary32 where the C code
//! uses `float`), so survivor sets, bounds and certified rows are bit-identical to the C module
//! (and, for the root collector, to the Python reference `tune_proof._collect_survivors_py`).
//! The C code calls `fma()` explicitly; [`Fma`] provides the same correctly rounded fused
//! multiply-add (hardware instruction where available, exact software fallback otherwise).
//!
//! One deliberate difference: the C line certifier's race kernel used a "no-spin" shortcut that
//! writes 0 instead of the true engine force when a proof shows base wheelspin is zero.  That only
//! changes the engine-force state field (wheelspin, speed and times are identical), which neither
//! the certifier nor the results read; the Rust kernel always computes the exact value.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::kernel::{self, Car, Controls, MAX_GEARS, Pre, State, Tune, curve_u};
use rayon::prelude::*;

pub const MAXG: usize = 12;

/// Test switch: use the software FMA (`libm::fma`) even where the CPU has FMA instructions, so the
/// golden test can check both paths on one machine. Both are exactly rounded, so results agree.
pub static FORCE_SOFT_FMA: AtomicBool = AtomicBool::new(false);

#[inline(always)]
fn ilog2i(x: usize) -> usize {
    // floor(log2(x)) for x >= 1 and 0 for x = 0: equals the reference loop
    // `r = 0; while (2 << r) <= x { r += 1 }` for every x
    (x | 1).ilog2() as usize
}

// ---------------------------------------------------------------------------------------------
// Fused multiply-add provider (exactly specified: one rounding).

pub trait Fma {
    fn fma(a: f64, b: f64, c: f64) -> f64;
}

/// Hardware FMA (used inside a `target_feature(enable = "fma")` context on x86-64, or on
/// targets where FMA is baseline, e.g. aarch64).
pub struct HwFma;
impl Fma for HwFma {
    #[inline(always)]
    fn fma(a: f64, b: f64, c: f64) -> f64 {
        a.mul_add(b, c)
    }
}

/// Correctly rounded software FMA (pure Rust, identical results on every platform).
pub struct SoftFma;
impl Fma for SoftFma {
    #[inline(always)]
    fn fma(a: f64, b: f64, c: f64) -> f64 {
        libm::fma(a, b, c)
    }
}

// ---------------------------------------------------------------------------------------------
// Part 1: root branch-and-bound

struct RangeTab {
    n: usize,
    mn: Vec<f64>,
    mx: Vec<f64>,
}

impl RangeTab {
    fn new(v: &[f64]) -> RangeTab {
        let n = v.len();
        let mut lv = 1usize;
        while (1usize << lv) <= n {
            lv += 1;
        }
        let mut mn = vec![0.0f64; n * lv];
        let mut mx = vec![0.0f64; n * lv];
        mn[..n].copy_from_slice(v);
        mx[..n].copy_from_slice(v);
        for k in 1..lv {
            let w = 1usize << (k - 1);
            let mut i = 0usize;
            while i + (1usize << k) <= n {
                let a = mn[(k - 1) * n + i];
                let b = mn[(k - 1) * n + i + w];
                mn[k * n + i] = if b < a { b } else { a };
                let a = mx[(k - 1) * n + i];
                let b = mx[(k - 1) * n + i + w];
                mx[k * n + i] = if b > a { b } else { a };
                i += 1;
            }
        }
        RangeTab { n, mn, mx }
    }

    #[inline(always)]
    fn min(&self, lo: usize, hi: usize) -> f64 {
        let k = ilog2i(hi - lo + 1);
        let a = self.mn[k * self.n + lo];
        let b = self.mn[k * self.n + hi + 1 - (1usize << k)];
        if b < a { b } else { a }
    }

    #[inline(always)]
    fn max(&self, lo: usize, hi: usize) -> f64 {
        let k = ilog2i(hi - lo + 1);
        let a = self.mx[k * self.n + lo];
        let b = self.mx[k * self.n + hi + 1 - (1usize << k)];
        if b > a { b } else { a }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TuneBox {
    pub fd0: i32,
    pub fd1: i32,
    pub nr0: i32,
    pub nr1: i32,
    pub tp0: i32,
    pub tp1: i32,
}

#[derive(Clone, Copy, Default)]
struct Level {
    a: f64,
    cap: f64,
}

/// Settings of one collect call (shared read-only by the worker threads).
struct CollectCtl {
    inc: f64,
    target: f64,
    ws: [f64; 3],
    nos: i32,
    pmv: i32,
    late: bool,
    grouped: bool,
    seedbits: Vec<u8>,
}

/// Output of one subtree: survivors and counters.
#[derive(Default)]
struct Part {
    flat: Vec<i32>,
    idx: Vec<usize>,
    count: u64,
    pruned: u64,
    checks: u64,
    pchecks: u64,
    ppruned: u64,
}

enum Visit {
    Skip,
    Leaf,
    Split(TuneBox, TuneBox),
}

/// Frontier entry of the parallel expansion: a leaf survivor or an unvisited subtree root.
enum Entry {
    Leaf(TuneBox),
    Box(TuneBox),
}

/// Level buffers of one root bound, reused across the bounds of a collect call.
#[derive(Default)]
struct Scratch {
    raw: [Level; MAXG],
    boosted: [Level; MAXG],
    other: [Level; MAXG],
}

pub struct Bounder {
    nfd: usize,
    nnr: usize,
    ntp: usize,
    ngr: usize,
    eff: RangeTab,
    active_base: RangeTab,
    fd: RangeTab,
    nr_factor: RangeTab,
    torque: RangeTab,
    window: RangeTab,
    traction: RangeTab,
    ratios: [f64; MAXG],
    radius: f64,
    tplm: f64,
    #[allow(dead_code)] // kept for field-for-field parity with the C Bounder
    redline: f64,
    modifiers: f64,
    plain_torque: f64,
    dt: f64,
    force_safety: f64,
    mass_safety: f64,
    speed_safety: f64,
    rect_force: f64,
    rect_min: f64,
    fdv: Vec<f64>,
    fd_argmin: Vec<usize>,
    caps: Vec<f64>,
}

/// Grouped survivors: (fd index, tp index, sorted NR indices) per line, or a flat list of
/// (fd, nr, tp) index triples in branch-and-bound order.
pub enum Survivors {
    Grouped(Vec<(i32, i32, Vec<u8>)>),
    Flat(Vec<i32>),
}

pub struct CollectOut {
    pub survivors: Survivors,
    pub count: u64,
    pub pruned: u64,
    pub checks: u64,
    pub phased_checks: u64,
    pub phased_pruned: u64,
}

/// Combined root-collector + exact NR-line certificate result.  This is an orchestration
/// container only: the existing sound Bounder::collect and LineCtx::certify kernels are unchanged.
#[derive(Debug, Clone, Default)]
pub struct CertificateBatchOut {
    pub rows: Vec<(i32, i32, i32, f64)>,
    pub count: u64,
    pub pruned: u64,
    pub checks: u64,
    pub phased_checks: u64,
    pub phased_pruned: u64,
    pub lines: i64,
    pub frames: i64,
    pub leaf_sims: i64,
    pub lb_calls: i64,
    pub pruned_pre: i64,
    pub pruned_bb: i64,
    pub pruned_leaf: i64,
    pub finished: i64,
    pub prefix_snapshots: i64,
}

impl Bounder {
    /// Bounder(eff, active_base, fd, nr_factor, torque_nos, window, traction, ratios, scalars[11])
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        eff: &[f64],
        active_base: &[f64],
        fd: &[f64],
        nr_factor: &[f64],
        torque: &[f64],
        window: &[f64],
        traction: &[f64],
        ratios: &[f64],
        sc: &[f64],
    ) -> Result<Bounder, String> {
        if eff.len() != active_base.len()
            || eff.len() != fd.len()
            || nr_factor.len() != torque.len()
            || nr_factor.len() != window.len()
            || sc.len() != 11
            || ratios.len() > MAXG
        {
            return Err("inconsistent bounder axes".into());
        }
        let nf = fd.len();
        let mut rat = [0.0f64; MAXG];
        rat[..ratios.len()].copy_from_slice(ratios);
        let fd_tab = RangeTab::new(fd);
        let mut lv = 1usize;
        while (1usize << lv) <= nf {
            lv += 1;
        }
        let mut fd_argmin = vec![0usize; nf * lv];
        for (i, a) in fd_argmin.iter_mut().enumerate().take(nf) {
            *a = i;
        }
        for k in 1..lv {
            let w = 1usize << (k - 1);
            let mut i = 0usize;
            while i + (1usize << k) <= nf {
                let a = fd_argmin[(k - 1) * nf + i];
                let b2 = fd_argmin[(k - 1) * nf + i + w];
                fd_argmin[k * nf + i] = if fd[b2] < fd[a] { b2 } else { a };
                i += 1;
            }
        }
        let (radius, tplm, redline, modifiers, plain_torque, dt) =
            (sc[0], sc[1], sc[2], sc[3], sc[4], sc[5]);
        let (force_safety, mass_safety, speed_safety, rect_force, rect_min) =
            (sc[6], sc[7], sc[8], sc[9], sc[10]);
        let ngr = ratios.len();
        let mut caps = vec![0.0f64; nf * ngr.max(1)];
        for f in 0..nf {
            let mut min_fd = fd[f];
            if 1e-9 > min_fd {
                min_fd = 1e-9;
            }
            for i in 0..ngr {
                let ratio = rat[i];
                caps[f * ngr + i] = if ratio <= 0.0 {
                    0.0
                } else {
                    (redline / (ratio * min_fd))
                        * (2.0 * std::f64::consts::PI * radius / 60.0)
                        * speed_safety
                        * rect_force
                };
            }
        }
        Ok(Bounder {
            nfd: nf,
            nnr: nr_factor.len(),
            ntp: traction.len(),
            ngr,
            eff: RangeTab::new(eff),
            active_base: RangeTab::new(active_base),
            fd: fd_tab,
            nr_factor: RangeTab::new(nr_factor),
            torque: RangeTab::new(torque),
            window: RangeTab::new(window),
            traction: RangeTab::new(traction),
            ratios: rat,
            radius,
            tplm,
            redline,
            modifiers,
            plain_torque,
            dt,
            force_safety,
            mass_safety,
            speed_safety,
            rect_force,
            rect_min,
            fdv: fd.to_vec(),
            fd_argmin,
            caps,
        })
    }

    pub fn dims(&self) -> (usize, usize, usize) {
        (self.nfd, self.nnr, self.ntp)
    }

    #[inline(always)]
    fn fd_argmin_q(&self, lo: usize, hi: usize) -> usize {
        let k = ilog2i(hi - lo + 1);
        let n = self.fd.n;
        let a = self.fd_argmin[k * n + lo];
        let c = self.fd_argmin[k * n + hi + 1 - (1usize << k)];
        if self.fdv[c] < self.fdv[a] { c } else { a }
    }

    #[inline(always)]
    fn make_levels(
        &self,
        x: &TuneBox,
        torque: f64,
        mass: f64,
        overshoot_mass: f64,
        out: &mut [Level; MAXG],
    ) -> usize {
        let traction =
            self.traction.max(x.tp0 as usize, x.tp1 as usize) * self.force_safety * self.rect_force;
        let mut max_fd = self.fd.max(x.fd0 as usize, x.fd1 as usize);
        max_fd = if max_fd > 0.0 { max_fd } else { 0.0 };
        let cbase = self.fd_argmin_q(x.fd0 as usize, x.fd1 as usize) * self.ngr;
        let caps = &self.caps[cbase..cbase + self.ngr];
        let ov = (traction / overshoot_mass) * self.dt * self.speed_safety * self.rect_force;
        let mut k = 0usize;
        for (&ratio, &cap) in self.ratios[..self.ngr].iter().zip(caps) {
            if ratio <= 0.0 {
                continue;
            }
            let force = (torque * self.rect_force * ratio * max_fd * 1.3558180332183838
                / self.radius
                * self.tplm
                * self.modifiers)
                * self.force_safety
                * self.rect_force;
            let f = if traction < force { traction } else { force };
            out[k].a = f / mass;
            out[k].cap = cap + ov;
            k += 1;
        }
        k
    }

    /// Lower bound of the finish time over every tune in box `x` (unphased when nos_frame < 0).
    pub fn root_lb(&self, x: &TuneBox, target: f64, nos_frame: i32, late_compat: bool) -> f64 {
        let mut sc = Scratch::default();
        self.root_lb_s(x, target, nos_frame, late_compat, &mut sc)
    }

    #[inline(always)]
    fn root_lb_s(
        &self,
        x: &TuneBox,
        target: f64,
        nos_frame: i32,
        late_compat: bool,
        sc: &mut Scratch,
    ) -> f64 {
        let (f0, f1) = (x.fd0 as usize, x.fd1 as usize);
        let (n0, n1) = (x.nr0 as usize, x.nr1 as usize);
        let min_eff = self.eff.min(f0, f1);
        let active = self.active_base.min(f0, f1) * self.nr_factor.min(n0, n1);
        let mut pos = [0.0f64; 2];
        let mut np = 0usize;
        if min_eff > 0.0 {
            pos[np] = min_eff;
            np += 1;
        }
        if active > 0.0 {
            pos[np] = active;
            np += 1;
        }
        let mraw = if np == 0 {
            1e-9
        } else if np == 1 {
            pos[0]
        } else if pos[1] < pos[0] {
            pos[1]
        } else {
            pos[0]
        };
        let mut m_all = mraw * self.mass_safety * self.rect_min;
        if 1e-9 > m_all {
            m_all = 1e-9;
        }
        let m_norm = if min_eff > 0.0 {
            let mut m = min_eff * self.mass_safety * self.rect_min;
            if 1e-9 > m {
                m = 1e-9;
            }
            m
        } else {
            m_all
        };
        let w = self.window.max(n0, n1);
        let tq_nos = self.torque.max(n0, n1);
        let Scratch {
            raw,
            boosted,
            other,
        } = sc;
        let n_raw = self.make_levels(x, tq_nos, m_all, m_all, raw);
        let nb = canon_levels(&mut raw[..n_raw], boosted);
        if nos_frame < 0 {
            let tq = if late_compat {
                self.plain_torque
            } else {
                tq_nos
            };
            let n_raw = self.make_levels(x, tq, m_norm, m_all, raw);
            let no = canon_levels(&mut raw[..n_raw], other);
            let ph = [(w, &boosted[..nb]), (f64::INFINITY, &other[..no])];
            return direct_lb(&ph, target);
        }
        let mut t0 = (nos_frame as f64) * self.dt;
        if 0.0 > t0 {
            t0 = 0.0;
        }
        let n_raw = self.make_levels(x, self.plain_torque, m_norm, m_all, raw);
        let no = canon_levels(&mut raw[..n_raw], other);
        let ph = [
            (t0, &other[..no]),
            (t0 + w, &boosted[..nb]),
            (f64::INFINITY, &other[..no]),
        ];
        direct_lb(&ph, target)
    }

    /// One branch-and-bound visit of box `b` (seed skip, bound check, leaf or split), with the
    /// counters of the reference loop.
    #[inline(always)]
    fn visit(&self, b: &TuneBox, c: &CollectCtl, sc: &mut Scratch, p: &mut Part) -> Visit {
        let (nn, nt) = (self.nnr, self.ntp);
        let vol = ((b.fd1 - b.fd0 + 1) as i64)
            * ((b.nr1 - b.nr0 + 1) as i64)
            * ((b.tp1 - b.tp0 + 1) as i64);
        if vol == 1 {
            let k = ((b.fd0 as usize) * nn + b.nr0 as usize) * nt + b.tp0 as usize;
            if c.seedbits[k >> 3] & (1u8 << (k & 7)) != 0 {
                return Visit::Skip;
            }
        }
        if c.nos >= 0 && c.pmv > 0 && vol <= c.pmv as i64 {
            // phased LB >= unphased LB (effective-time dominance): the unphased check
            // cannot add pruning here
            p.pchecks += 1;
            if self.root_lb_s(b, c.target, c.nos, c.late, sc) > c.inc {
                p.pruned += vol as u64;
                p.ppruned += vol as u64;
                return Visit::Skip;
            }
        } else {
            p.checks += 1;
            if self.root_lb_s(b, c.target, -1, c.late, sc) > c.inc {
                p.pruned += vol as u64;
                return Visit::Skip;
            }
        }
        if vol == 1 {
            p.count += 1;
            return Visit::Leaf;
        }
        // _split_box: max((len*w, axis)) over axes with len > 1; ties -> larger axis
        let len = [b.fd1 - b.fd0 + 1, b.nr1 - b.nr0 + 1, b.tp1 - b.tp0 + 1];
        let mut axis: i32 = -1;
        let mut score = 0.0f64;
        for (i, &n) in len.iter().enumerate() {
            if n <= 1 {
                continue;
            }
            let sc = (n as f64) * c.ws[i];
            if axis < 0 || sc > score || (sc == score && (i as i32) > axis) {
                axis = i as i32;
                score = sc;
            }
        }
        let (mut c1, mut c2) = (*b, *b);
        match axis {
            0 => {
                let mid = (b.fd0 + b.fd1) / 2;
                c1.fd1 = mid;
                c2.fd0 = mid + 1;
            }
            1 => {
                let mid = (b.nr0 + b.nr1) / 2;
                c1.nr1 = mid;
                c2.nr0 = mid + 1;
            }
            _ => {
                let mid = (b.tp0 + b.tp1) / 2;
                c1.tp1 = mid;
                c2.tp0 = mid + 1;
            }
        }
        Visit::Split(c1, c2)
    }

    #[inline(always)]
    fn emit(&self, b: &TuneBox, grouped: bool, p: &mut Part) {
        if grouped {
            p.idx
                .push(((b.fd0 as usize) * self.ntp + b.tp0 as usize) * self.nnr + b.nr0 as usize);
        } else {
            p.flat.extend_from_slice(&[b.fd0, b.nr0, b.tp0]);
        }
    }

    /// Depth-first branch-and-bound of the subtree under `root`, in the reference order.
    fn dfs(&self, root: TuneBox, c: &CollectCtl) -> Part {
        let mut p = Part::default();
        let mut sc = Scratch::default();
        let mut stack: Vec<TuneBox> = Vec::with_capacity(256);
        stack.push(root);
        while let Some(b) = stack.pop() {
            match self.visit(&b, c, &mut sc, &mut p) {
                Visit::Leaf => self.emit(&b, c.grouped, &mut p),
                Visit::Split(c1, c2) => {
                    stack.push(c2);
                    stack.push(c1); // LIFO: first child popped next
                }
                Visit::Skip => {}
            }
        }
        p
    }

    /// Root branch-and-bound: survivors of every box whose bound does not exceed `inc`.
    ///
    /// With `threads > 1` the top of the tree is expanded breadth-first until there are enough
    /// independent subtrees, which then run in parallel.  Every box is still visited exactly once
    /// with the same checks, the counters are sums, and the subtree outputs are concatenated in
    /// depth-first order, so the result is identical to the sequential loop for every thread count.
    #[allow(clippy::too_many_arguments)]
    pub fn collect(
        &self,
        inc: f64,
        target: f64,
        ws: [f64; 3],
        seeds: &[i64],
        nos: i32,
        pmv: i32,
        late: bool,
        grouped: bool,
        threads: usize,
    ) -> Result<CollectOut, String> {
        let (nf, nn, nt) = (self.nfd, self.nnr, self.ntp);
        let total = nf * nn * nt;
        let mut seedbits = vec![0u8; total.div_ceil(8)];
        for &k in seeds {
            if k < 0 || (k as usize) >= total {
                return Err("seed index".into());
            }
            let k = k as usize;
            seedbits[k >> 3] |= 1u8 << (k & 7);
        }
        if grouped && nn > 256 {
            return Err("grouped survivors need <=256 NR values".into());
        }
        let c = CollectCtl {
            inc,
            target,
            ws,
            nos,
            pmv,
            late,
            grouped,
            seedbits,
        };
        let mut top = Part::default();
        let mut frontier: Vec<Entry> = Vec::new();
        if total > 0 {
            frontier.push(Entry::Box(TuneBox {
                fd0: 0,
                fd1: nf as i32 - 1,
                nr0: 0,
                nr1: nn as i32 - 1,
                tp0: 0,
                tp1: nt as i32 - 1,
            }));
        }
        let parts: Vec<Part> = if threads <= 1 {
            frontier
                .iter()
                .map(|e| {
                    if let Entry::Box(b) = e {
                        self.dfs(*b, &c)
                    } else {
                        Part::default()
                    }
                })
                .collect()
        } else {
            let want = threads * 32;
            let mut sc = Scratch::default();
            loop {
                let nbox = frontier
                    .iter()
                    .filter(|e| matches!(e, Entry::Box(_)))
                    .count();
                if nbox == 0 || nbox >= want {
                    break;
                }
                let mut next = Vec::with_capacity(frontier.len() * 2);
                for e in frontier {
                    match e {
                        Entry::Leaf(b) => next.push(Entry::Leaf(b)),
                        Entry::Box(b) => match self.visit(&b, &c, &mut sc, &mut top) {
                            Visit::Leaf => next.push(Entry::Leaf(b)),
                            Visit::Split(c1, c2) => {
                                next.push(Entry::Box(c1));
                                next.push(Entry::Box(c2));
                            }
                            Visit::Skip => {}
                        },
                    }
                }
                frontier = next;
            }
            let boxes: Vec<TuneBox> = frontier
                .iter()
                .filter_map(|e| {
                    if let Entry::Box(b) = e {
                        Some(*b)
                    } else {
                        None
                    }
                })
                .collect();
            crate::pool::run(threads, || {
                boxes.par_iter().map(|b| self.dfs(*b, &c)).collect()
            })
        };
        let (mut count, mut pruned, mut checks, mut pchecks, mut ppruned) =
            (top.count, top.pruned, top.checks, top.pchecks, top.ppruned);
        for p in &parts {
            count += p.count;
            pruned += p.pruned;
            checks += p.checks;
            pchecks += p.pchecks;
            ppruned += p.ppruned;
        }
        // survivors in depth-first order: frontier leaves in place, subtree outputs in order
        let mut flat: Vec<i32> = Vec::new();
        let mut line_bits: Vec<u8> = if grouped {
            vec![0u8; nf * nt * nn]
        } else {
            Vec::new()
        };
        let mut parts_it = parts.iter();
        for e in &frontier {
            match e {
                Entry::Leaf(b) => {
                    if grouped {
                        line_bits[((b.fd0 as usize) * nt + b.tp0 as usize) * nn + b.nr0 as usize] =
                            1;
                    } else {
                        flat.extend_from_slice(&[b.fd0, b.nr0, b.tp0]);
                    }
                }
                Entry::Box(_) => {
                    let p = parts_it.next().expect("one part per subtree");
                    if grouped {
                        for &k in &p.idx {
                            line_bits[k] = 1;
                        }
                    } else {
                        flat.extend_from_slice(&p.flat);
                    }
                }
            }
        }
        let survivors = if grouped {
            let mut out = Vec::new();
            for fi in 0..nf {
                for ti in 0..nt {
                    let bits = &line_bits[(fi * nt + ti) * nn..(fi * nt + ti + 1) * nn];
                    let nis: Vec<u8> = bits
                        .iter()
                        .enumerate()
                        .filter(|(_, b)| **b != 0)
                        .map(|(i, _)| i as u8)
                        .collect();
                    if !nis.is_empty() {
                        out.push((fi as i32, ti as i32, nis));
                    }
                }
            }
            Survivors::Grouped(out)
        } else {
            Survivors::Flat(flat)
        };
        Ok(CollectOut {
            survivors,
            count,
            pruned,
            checks,
            phased_checks: pchecks,
            phased_pruned: ppruned,
        })
    }

    /// Run the already-certified root collector and NR-line certifier as one Rust orchestration
    /// boundary.  Survivor line order, constant incumbent, line pre-bound mode, and row order are
    /// intentionally identical to the Python `_collect_survivors` + `_evaluate_survivors_certified`
    /// loop.  Exact seed evaluation and final `(value, key)` tie-breaking stay outside this helper.
    #[allow(clippy::too_many_arguments)]
    pub fn collect_certify(
        &self,
        line: &mut LineCtx,
        inc: f64,
        target: f64,
        ws: [f64; 3],
        seeds: &[i64],
        nos: i32,
        pmv: i32,
        late: bool,
        threads: usize,
        stride: i32,
        strong_stride: i32,
    ) -> Result<CertificateBatchOut, String> {
        let CollectOut {
            survivors,
            count,
            pruned,
            checks,
            phased_checks,
            phased_pruned,
        } = self.collect(inc, target, ws, seeds, nos, pmv, late, true, threads)?;
        let grouped = match survivors {
            Survivors::Grouped(v) => v,
            Survivors::Flat(_) => {
                return Err("internal certificate orchestration expected grouped survivors".into());
            }
        };
        let mut out = CertificateBatchOut {
            count,
            pruned,
            checks,
            phased_checks,
            phased_pruned,
            ..CertificateBatchOut::default()
        };
        let lines: Vec<(usize, usize, Vec<u8>)> = grouped
            .into_iter()
            .map(|(fi, ti, nis)| (fi as usize, ti as usize, nis))
            .collect();
        let certs = line.certify_lines(&lines, inc, stride, true, strong_stride, threads)?;
        for ((fi, ti, nis), cert) in lines.iter().zip(certs) {
            let (fi, ti) = (*fi as i32, *ti as i32);
            out.lines += 1;
            out.frames += cert.frames;
            out.leaf_sims += cert.leaf_sims;
            out.lb_calls += cert.lb_calls;
            out.pruned_pre += cert.pruned_pre;
            out.pruned_bb += cert.pruned_bb;
            out.pruned_leaf += cert.pruned_leaf;
            out.finished += cert.finished;
            if cert.pruned_pre != nis.len() as i64 {
                out.prefix_snapshots += 1;
            }
            for (ni, value) in cert.rows {
                out.rows.push((fi, ni, ti, value));
            }
        }
        Ok(out)
    }
}

/// Reference bound schedule (2026-09-29am): rollout bound at every branch-and-bound node, as in the
/// C module.  The golden test uses it to check rows *and* work counters bit for bit; the default
/// schedule (FANTASY_MIN_NR) yields identical rows with less work.
pub static CERT_REFERENCE_SCHEDULE: AtomicBool = AtomicBool::new(false);

/// Debug / benchmark switch: race certificate leaves with the scalar kernel (2026-09-29am).
pub static FORCE_SCALAR_LEAVES: AtomicBool = AtomicBool::new(false);

/// Early-stop margin of prune-only rollouts in seconds (CSR2_FANT_ABORT: margin, or "off").
fn fant_abort_margin() -> f64 {
    static M: std::sync::LazyLock<f64> =
        std::sync::LazyLock::new(|| match std::env::var("CSR2_FANT_ABORT").ok().as_deref() {
            Some("off") => f64::INFINITY,
            Some(v) => v.parse().unwrap_or(0.05),
            None => 0.05,
        });
    *M
}

/// Envelope check period of prune-only rollouts in frames (CSR2_FANT_ENV: period, or 0 / "off").
fn fant_env_period() -> i32 {
    static M: std::sync::LazyLock<i32> =
        std::sync::LazyLock::new(|| match std::env::var("CSR2_FANT_ENV").ok().as_deref() {
            Some("off") => 0,
            Some(v) => v.parse().unwrap_or(32).max(0),
            None => 32,
        });
    *M
}

/// Breadth-first certificate chunks (CSR2_CERT_BFS=0 switches back to line by line).
fn cert_bfs() -> bool {
    static M: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("CSR2_CERT_BFS").map_or(true, |v| v != "0"));
    *M
}

/// Smallest NR interval of one line that still gets the rollout bound at a branch-and-bound node
/// (2026-09-29am; tuned on 18 production certificates: 1.7x faster, identical results).
const FANTASY_MIN_NR: usize = 8;
/// Adaptive rollout schedule (2026-09-30ap): warm-up evaluations per level, resampling period and
/// the prune rate (percent) below which a level's rollouts are skipped.
const FANT_WARMUP: u32 = 32;
const FANT_RESAMPLE: u32 = 8;
const FANT_MIN_PRUNE_PCT: u64 = 35;
/// Leaf-race bound checks (2026-09-30aq): a lane whose cheap bound is more than LEAF_GAP_FAR
/// (LEAF_GAP_MID) seconds below the incumbent is next checked after 4 (2) strides.
const LEAF_GAP_FAR: f64 = 0.08;
const LEAF_GAP_MID: f64 = 0.03;
const LEAF_GAP_VFAR: f64 = 0.25;
const LEAF_K_VFAR: i32 = 8;

/// B&B level of a node with `n` NR survivors for the adaptive rollout schedule (0 is the root).
fn fantasy_level(n: usize) -> usize {
    if n >= 50 {
        1
    } else if n >= 25 {
        2
    } else {
        3
    }
}

/// Control schedule consumed by the cheap bound (2026-09-29an): maximal frame runs of equal gear and
/// equal (tc > 0), with the run's largest throttle x clutch, plus the NOS arm frame, the frame
/// horizon and the gear in force at the end of the input window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Schedule {
    /// first frame the segments describe (0 unless built from a mid-race state)
    pub start: i32,
    pub jn: i32,
    pub arm_frame: i32,
    pub g_last: usize,
    pub seg_b: Vec<i32>,
    pub seg_g: Vec<u8>,
    pub seg_tc: Vec<f64>,
}

/// Control-independent frame clock of a race horizon (shared by every schedule of one car).
#[derive(Clone, Debug)]
pub struct FrameClock {
    jn: i32,
    /// frames whose start time is below max_time
    fsim: usize,
    /// timer at the start of each frame (f32 accumulation, as the automaton)
    stimer: Vec<f32>,
    /// 2026-09-30av: clutch after the shift frame of an upshift into gear >= 2 (`ramp0`) and the
    /// number of further frames until the clutch reaches 1 (`ramp_len`); every such ramp starts
    /// from clutch 0 with the same delay, so its frames are identical wherever it happens.
    ramp0: f32,
    ramp_len: i32,
}

impl FrameClock {
    pub fn new(car: &Car, maxt: f64) -> Result<Self, String> {
        if !(maxt / car.dt_d < 1.0e9) {
            return Err("max_time too large".into());
        }
        let jn = (maxt / car.dt_d) as i32 + 4;
        let ju = jn as usize;
        let mut stimer = vec![0.0f32; ju + 1];
        let mut timer = 0.0f32;
        let mut t = 0.0f64;
        let mut fsim = ju;
        let mut found = false;
        for (fr, st) in stimer.iter_mut().enumerate().take(ju) {
            *st = timer;
            if !found && !(t < maxt) {
                fsim = fr;
                found = true;
            }
            timer += car.dt;
            t += car.dt_d;
        }
        stimer[ju] = timer;
        // the clutch automaton of an upshift into gear >= 2 (as in `build_schedule_into`)
        let step_of = |cl: f32| {
            let mut c = cl + car.dt / car.cd_other;
            c = kernel::pymin(1.0f32, c);
            c = kernel::pymax(0.0f32, c);
            if (c + car.eps_clutch) >= 1.0f32 {
                c = 1.0;
            }
            c
        };
        let ramp0 = step_of(0.0);
        let mut c = ramp0;
        let mut ramp_len = 0i32;
        while c < 1.0f32 && ramp_len < 1_000_000 {
            c = step_of(c);
            ramp_len += 1;
        }
        Ok(FrameClock {
            jn,
            fsim,
            stimer,
            ramp0,
            ramp_len,
        })
    }
}

/// Event-driven replay of the kernel's control automaton (2026-09-29an).  Produces exactly the
/// segments of the per-frame replay in `LineCtx::new` (unit-tested), but jumps over frames where
/// nothing changes (gear engaged, clutch closed, no shift / NOS / input-window event), so it costs
/// O(shifts x clutch-ramp frames) instead of O(horizon).
pub fn build_schedule(car: &Car, pre: &Pre, ctl: &Controls, clock: &FrameClock) -> Schedule {
    let mut out = Schedule::default();
    build_schedule_into(car, pre, ctl, clock, &mut out);
    out
}

/// `build_schedule` into a reused buffer.
pub fn build_schedule_into(
    car: &Car,
    pre: &Pre,
    ctl: &Controls,
    clock: &FrameClock,
    out: &mut Schedule,
) {
    build_schedule_from_into(car, pre, ctl, clock, None, out)
}

/// `build_schedule_into` from the exact mid-race state `from` on (2026-10-06): the automaton's
/// whole state at a frame is (gear, launched, clutch, clutch delay), which the kernel state
/// carries with the same arithmetic, so the segments from that frame on are those of the full
/// schedule.  The result describes frames >= `from.frame_index` only: `start` says so, the first
/// segment begins there (a user must not assume how long its gear has been engaged), and
/// `arm_frame` / `g_last` only report events from there on.
pub fn build_schedule_from_into(
    car: &Car,
    pre: &Pre,
    ctl: &Controls,
    clock: &FrameClock,
    from: Option<&State>,
    out: &mut Schedule,
) {
    let jn = clock.jn;
    let mut seg_b = std::mem::take(&mut out.seg_b);
    let mut seg_g = std::mem::take(&mut out.seg_g);
    let mut seg_tc = std::mem::take(&mut out.seg_tc);
    seg_b.clear();
    seg_g.clear();
    seg_tc.clear();
    let mut push = |a: i32, b: i32, g: u8, tc: f64| {
        let ns = seg_b.len();
        if ns > 0
            && seg_g[ns - 1] == g
            && ((seg_tc[ns - 1] > 0.0) == (tc > 0.0))
            && seg_b[ns - 1] == a
        {
            seg_b[ns - 1] = b;
            if tc > seg_tc[ns - 1] {
                seg_tc[ns - 1] = tc;
            }
        } else {
            seg_b.push(b);
            seg_g.push(g);
            seg_tc.push(tc);
        }
    };
    let mut gear: i32 = 0;
    let mut launched = pre.launched;
    let mut sidx = 0usize;
    let mut clutch = 0.0f32;
    let mut clutch_delay = car.cd_first;
    let mut arm_frame: i32 = -1;
    let w = {
        let mut w = if (clock.fsim as i64) < ctl.frame_count as i64 {
            clock.fsim as i64
        } else {
            ctl.frame_count as i64
        };
        if w < 1 {
            w = 1;
        }
        w as i32
    };
    let mut g_last: Option<usize> = None;
    let mut fr = 0i32;
    if let Some(s0) = from.filter(|s0| s0.frame_index > 0) {
        gear = s0.gear;
        launched = s0.has_launched;
        clutch = s0.clutch;
        clutch_delay = s0.clutch_delay;
        fr = s0.frame_index;
    }
    let start = fr;
    while fr < jn {
        let in_range = fr < ctl.frame_count;
        while sidx < ctl.nshifts && ctl.shifts[sidx] < fr {
            sidx += 1;
        }
        let steady = gear >= 1 && launched && clutch >= 1.0f32;
        if steady {
            // next frame at which anything can change
            let mut next = jn;
            if sidx < ctl.nshifts && ctl.shifts[sidx] >= fr && ctl.shifts[sidx] < next {
                next = ctl.shifts[sidx];
            }
            if ctl.nos_frame >= fr && ctl.nos_frame < next {
                next = ctl.nos_frame;
            }
            if in_range && ctl.frame_count < next {
                next = ctl.frame_count;
            }
            if next > fr {
                let tc = if in_range { 1.0f64 } else { 0.0f64 };
                if g_last.is_none() && w > fr && w - 1 < next {
                    g_last = Some(gear as usize);
                }
                push(fr, next, gear as u8, tc);
                fr = next;
                continue;
            }
        }
        // 2026-09-30av: the frames after an upshift into gear >= 2 up to the clutch reaching 1
        // have throttle 0 (clutch < 1 at frame start), so they form one tc = 0 run of the gear;
        // skip them at once when nothing else can happen inside (still in the input window; an
        // upshift request there is ignored because the clutch is not engaged; a NOS input only
        // arms).  Identical segments to the per-frame replay (tested).
        if gear >= 2 && launched && clutch.to_bits() == clock.ramp0.to_bits() && clock.ramp_len > 0
        {
            let r = clock.ramp_len;
            if fr + r <= ctl.frame_count && fr + r <= jn {
                if ctl.nos_frame >= fr
                    && ctl.nos_frame < fr + r
                    && clock.stimer[ctl.nos_frame as usize] >= car.nos_gate
                {
                    arm_frame = ctl.nos_frame;
                }
                if g_last.is_none() && w > fr && w - 1 < fr + r {
                    g_last = Some(gear as usize);
                }
                while sidx < ctl.nshifts && ctl.shifts[sidx] < fr + r {
                    sidx += 1;
                }
                push(fr, fr + r, gear as u8, 0.0);
                clutch = 1.0;
                fr += r;
                continue;
            }
        }
        // one exact automaton frame (as LineCtx::new)
        let mut throttle = if !in_range {
            0.0f32
        } else if gear <= 1 || clutch >= 1.0f32 {
            1.0f32
        } else {
            0.0f32
        };
        // (first gear as `kernel::step`: on the green frame, or the frame after a manual launch)
        let up = (in_range && sidx < ctl.nshifts && ctl.shifts[sidx] == fr)
            || (in_range && gear < 1 && fr >= pre.launch_frame + (pre.launch_frame > 0) as i32);
        if in_range
            && ctl.nos_frame >= 0
            && fr == ctl.nos_frame
            && clock.stimer[fr as usize] >= car.nos_gate
        {
            arm_frame = fr;
        }
        if up && gear < car.ngears && (gear == 0 || clutch >= 1.0f32) {
            let old = gear;
            gear += 1;
            clutch = 0.0;
            clutch_delay = if old == 0 { car.cd_first } else { car.cd_other };
        }
        if gear != 0 && !launched {
            launched = true;
            throttle = 1.0;
        }
        if gear != 0 && clutch < 1.0f32 {
            let step = car.dt / clutch_delay;
            let mut cl = clutch + step;
            cl = kernel::pymin(1.0f32, cl);
            cl = kernel::pymax(0.0f32, cl);
            if (cl + car.eps_clutch) >= 1.0f32 {
                cl = 1.0;
            }
            clutch = cl;
        }
        if g_last.is_none() && fr == w - 1 {
            g_last = Some(gear as usize);
        }
        push(fr, fr + 1, gear as u8, (throttle as f64) * (clutch as f64));
        fr += 1;
    }
    *out = Schedule {
        start,
        jn,
        arm_frame,
        g_last: g_last.unwrap_or(gear as usize),
        seg_b,
        seg_g,
        seg_tc,
    };
}

// ---------------------------------------------------------------------------------------------
// Control-free bound (2026-10-06)

/// Lower bound on the goal time of EVERY tune of a lattice box under EVERY control set and
/// EVERY green state.  It proves that a whole region of the tune space cannot beat an incumbent
/// without racing anything there.
///
/// A real race is dominated frame by frame by a family of "fantasy" runs.  Per frame the bound
/// uses the inequalities of the cheap certificate bound (`cheap_lb_core`): drive acceleration at
/// most `min(torque * k[gear] * throttle * clutch, grip cap) / mass`, resistance from below,
/// and no drive above the gear's redline speed.  Instead of one control schedule it admits all:
///
/// * Gears only go up, one per shift.  The shift frame drives with clutch `ramp0` at most; the
///   following `ramp_len` frames have the throttle closed (the clutch ramp of an upshift into
///   gear >= 2, as in `build_schedule_into`), so the car only loses speed to the resistance.
///   Any frame may be a shift frame.
/// * The NOS window may start on any frame or never (it runs once, uninterrupted).
/// * Torque.  With `h = min(wheel-speed rpm of the gear, redline)` and the deficit
///   `e = max(0, h - rpm)` at a frame's start, `kernel::step` gives for a launched car in gear
///   (clutch k at the frame's start; the drive torque is sampled at the frame's NEW rpm):
///     - wheelspin branch (`rpm += wheelspin + 1`, taken only when rpm is above the wheel rpm):
///       the new rpm stays above the wheel rpm;
///     - otherwise `rpm' = clamp(rpm + k * (wheel - rpm) / 2)`: the deficit of the new rpm is
///       at most `(1 - k / 2) * e`.
///
///   So the new rpm is never further below `h` than `(1 - k/2) e`, and the next frame's deficit
///   is at most that plus the rise of `h`, i.e. `rpm-per-speed * (speed gain of the frame)+`.
///   At the launch the wheel rpm is 0 (no deficit), and an upshift lowers the wheel rpm (the
///   deficit cannot grow).  Hence, with the clutch closed, the deficit is at most
///   `2 * rpm-per-speed * (largest recent speed gain)` plus a remainder that halves every
///   frame, and the drive torque is at most the largest torque at or above `h - e / 2`.
///   Rev limiter, wheelspin and fake-graph frames need no special case: they never push the
///   rpm below the wheel rpm.
///
/// The frame maps are made monotone in the speed by construction (a table of the supremum over
/// all lower speeds), so the componentwise maximum of (speed, distance) over every way to be in
/// a gear on a frame dominates every real state there.  Rounding is covered by the certificate's
/// slack constants.  The bound was checked against every exact race of the Huracan regression
/// and millions of random control sets / green states (`CSR2_FREE_VERIFY`, `CSR2_FREE_STRESS`).
pub struct FreeBound {
    line: LineCtx,
    clock: FrameClock,
}

/// Frames a tied gear spends on the coarse deficit bound before the refined one applies.
const FREE_J: usize = 6;
/// Speed resolution of the frame-map tables (m/s).
const FREE_CELL: f64 = 0.1;
/// Spacing of the NOS window starts that are tried (each window is widened to cover the gap).
const FREE_ARM_STRIDE: i32 = 8;

/// Frame maps and constants of one FD row (see `LineCtx::tied_setup`).
#[derive(Clone)]
pub struct TiedSetup {
    cap_n: f64,
    #[allow(dead_code)]
    cap_nos: f64,
    cap_use: f64,
    inv_use: f64,
    inv_loss_nos: f64,
    iv: NosIv,
    rolling_lb: f64,
    nlen: i32,
    fac: f64,
    r_len: usize,
    ramp0: f64,
    r1: usize,
    decel_ok: bool,
    ng: usize,
    dt: f64,
    half: f64,
    jn: i32,
    /// tables[1][1] is empty: the coarse table stands in for it
    lean: bool,
    /// tables[tier][0 plain | 1 NOS possible | 2 NOS certain (`ext`)][gear]
    tables: Vec<Vec<Vec<FreeTab>>>,
    /// orbits[mode * (MAX_GEARS + 1) + gear] of the refined maps, built on first use
    orbits: Vec<std::sync::OnceLock<TiedOrbit>>,
    /// upshift blocks[mode * (MAX_GEARS + 1) + gear], built on first use
    blocks: Vec<std::sync::OnceLock<TiedBlock>>,
}

/// Frame-map sets created by the stores, upshift blocks built, nanoseconds in schedule-bound
/// walks (incl. building what they need) and in building the map sets (CSR2_PRUNE_STATS).
pub static TIED_BUILDS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The frame maps of one tune, shared by every `RaceBound` of that tune (2026-10-06).
pub type TiedHandle = std::sync::Arc<std::sync::OnceLock<Option<TiedSetup>>>;

/// A small most-recently-used store of `TiedHandle`s by tune id.  The maps of a tune are about
/// a megabyte and take milliseconds to build; a search works on a few tunes at a time, so a
/// bounded store shared by all bounds of one request keeps both small.  Dropping an entry only
/// costs a rebuild.
pub struct TiedCache {
    cap: usize,
    slots: std::sync::Mutex<Vec<(u64, TiedHandle)>>,
}

impl TiedCache {
    pub fn new(cap: usize) -> Self {
        TiedCache {
            cap: cap.max(1),
            slots: Default::default(),
        }
    }

    pub fn get(&self, id: u64) -> TiedHandle {
        let mut g = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = g.iter().position(|x| x.0 == id) {
            let e = g.remove(pos);
            let h = e.1.clone();
            g.insert(0, e);
            return h;
        }
        let h: TiedHandle = Default::default();
        g.insert(0, (id, h.clone()));
        g.truncate(self.cap);
        TIED_BUILDS[0].fetch_add(1, Ordering::Relaxed);
        h
    }
}

/// The frames of an upshift into a gear as one map (2026-10-06): the shift frame (peak torque x
/// the first clutch value), the `ramp_len` closed-throttle frames of the clutch ramp and the
/// first `FREE_J` closed-clutch frames (coarse rpm deficit).  Every one of these frame maps is
/// monotone and non-expansive up to the rounding factor `fac` (a higher speed never gains more:
/// the gains of the tied tables do not grow with the speed, the resistance does), so for a speed
/// `v` in the cell starting at `a`
///     speed after the block      <= v_out(a) + lip * (v - a)
///     distance within the block  <= d_out(a) + n * dt * lip * (v - a)
/// with the values of the walk from `a` (`lip` = `fac^n`).  `NaN`: no statement for that cell.
struct TiedBlock {
    /// the block applies to this gear / mode at all (non-expansive maps)
    ok: bool,
    /// per cell: bits of (v_out, d_out), filled on first use (`BLOCK_UNSET` until then)
    v: Vec<std::sync::atomic::AtomicU64>,
    d: Vec<std::sync::atomic::AtomicU64>,
    lip: f64,
}

impl Clone for TiedBlock {
    fn clone(&self) -> Self {
        let cp = |x: &Vec<std::sync::atomic::AtomicU64>| {
            x.iter()
                .map(|a| std::sync::atomic::AtomicU64::new(a.load(Ordering::Relaxed)))
                .collect()
        };
        TiedBlock {
            ok: self.ok,
            v: cp(&self.v),
            d: cp(&self.d),
            lip: self.lip,
        }
    }
}

/// A cell of a `TiedBlock` not computed yet (not the bits of any value the walk produces).
const BLOCK_UNSET: u64 = u64::MAX;

/// Orbits of one monotone frame map F (2026-10-06): `asc` from speed 0 and `desc` from the top
/// of the table, `x[k + 1] = F(x[k])`, with the distance sums `p[k] = dt * (x[1] + .. + x[k])`.
/// For a speed `v <= x[j]`, monotonicity gives `F^n(v) <= x[j + n]`: a whole run of frames of the
/// same map is bounded by two table reads (as the certificate's `tail_lb` orbit).
#[derive(Clone, Default)]
struct TiedOrbit {
    asc: Vec<f64>,
    asc_p: Vec<f64>,
    /// `asc` ends at a value F does not raise: every later iterate stays at or below it
    asc_ext: bool,
    desc: Vec<f64>,
    desc_p: Vec<f64>,
    /// every later iterate of `desc` stays at or below its last value
    desc_ext: bool,
    /// per speed cell edge a_i = i * FREE_CELL: how many `asc` values are below it, and how
    /// many `desc` values are at or above it (they bracket the search for a speed in a cell)
    asc_ix: Vec<u16>,
    desc_ix: Vec<u16>,
    /// 2026-10-14: a second ascending orbit from speed 0 for states below `asc[0]` (a gear
    /// entered far below its usual speed, e.g. after a very early upshift), which the walk
    /// otherwise steps frame by frame (`low_ext`, `low_ix` as for `asc`)
    low: Vec<f64>,
    low_p: Vec<f64>,
    low_ext: bool,
    low_ix: Vec<u16>,
}

impl TiedOrbit {
    /// Index of the first `asc` value at or above `v` (`v <= asc.last()`).
    #[inline(always)]
    fn asc_at(&self, v: f64) -> usize {
        let i = (v * (1.0 / FREE_CELL)) as usize;
        // a_lo <= v < a_hi (one cell of slack either way for the rounding of the product)
        let lo = self
            .asc_ix
            .get(i.saturating_sub(1))
            .map_or(0, |&k| k as usize);
        let hi = self
            .asc_ix
            .get(i + 2)
            .map_or(self.asc.len(), |&k| k as usize);
        lo + self.asc[lo..hi].partition_point(|x| *x < v)
    }

    /// Index of the first `low` value at or above `v` (`v <= low.last()`).
    #[inline(always)]
    fn low_at(&self, v: f64) -> usize {
        let i = (v * (1.0 / FREE_CELL)) as usize;
        let lo = self
            .low_ix
            .get(i.saturating_sub(1))
            .map_or(0, |&k| k as usize);
        let hi = self
            .low_ix
            .get(i + 2)
            .map_or(self.low.len(), |&k| k as usize);
        lo + self.low[lo..hi].partition_point(|x| *x < v)
    }

    /// Index of the last `desc` value at or above `v` (`v <= desc[0]`).
    #[inline(always)]
    fn desc_at(&self, v: f64) -> usize {
        let i = (v * (1.0 / FREE_CELL)) as usize;
        let lo = self.desc_ix.get(i + 2).map_or(0, |&k| k as usize);
        let hi = self
            .desc_ix
            .get(i.saturating_sub(1))
            .map_or(self.desc.len(), |&k| k as usize);
        lo + self.desc[lo..hi].partition_point(|y| *y >= v) - 1
    }
}

/// CSR2_TIED_NOBLOCK=1: the walk without upshift blocks (diagnostics / A-B).
fn tied_blocks_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_TIED_NOBLOCK").is_none());
    *ON
}

/// CSR2_TIED_NOLOW=1: the walk without the low orbits (`TiedOrbit::low`; diagnostics / A-B).
fn low_orbits_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_TIED_NOLOW").is_none());
    *ON
}

const TIED_ASC_CAP: usize = 8192;
const TIED_DESC_CAP: usize = 512;
/// Shortest run of frames taken as one orbit jump.
const TIED_JUMP_MIN: i32 = 6;

#[derive(Clone)]
struct FreeTab {
    /// supremum of the frame map over all cells below this one
    prev: Vec<f64>,
    /// signed speed gain of a frame starting in this cell (cells entirely above the gear's
    /// redline speed: the speed loss, stored negated)
    c: Vec<f64>,
}

/// Whether any gear takes the two-sided torque range of `tied_setup`.
fn tables_tier1_spin_free(nospin: &[bool]) -> bool {
    nospin.iter().any(|&x| x)
}

impl FreeBound {
    /// `line`: the certificate rows of the box (any number of FD, TP and NR rows).
    pub fn new(line: LineCtx) -> Result<Self, String> {
        let clock = FrameClock::new(&line.car, line.max_time)?;
        Ok(FreeBound { line, clock })
    }

    /// Whether every tune of the box is provably slower than `value` (strictly), whatever the
    /// controls and the green state.
    pub fn exceeds(&self, value: f64) -> bool {
        if !(value.is_finite()) {
            return false;
        }
        (0..self.line.nfd).all(|fi| self.line.free_lb_fd(&self.clock, fi, Some(value)) > value)
    }

    /// The bound itself (the minimum over the box).
    pub fn lb(&self) -> f64 {
        (0..self.line.nfd)
            .map(|fi| self.line.free_lb_fd(&self.clock, fi, None))
            .fold(f64::INFINITY, f64::min)
    }
}

impl LineCtx {
    /// Lower bound on the goal time of the race continuing from the exact state `s0` under the
    /// control schedule `sch` (2026-10-06): `cheap_lb_core`'s walk along the schedule, with the
    /// frame maps of `FreeBound` instead of peak torque and a frozen resistance.
    ///
    /// Per frame the schedule gives the gear and throttle x clutch (it is the exact control
    /// automaton, independent of the physics):
    /// * closed throttle (`tc == 0`): no drive, the speed falls at least by the resistance;
    /// * a shift frame or a launch-ramp frame: peak torque x `tc`, as the cheap bound;
    /// * clutch closed: the tied map of the gear, with the coarse rpm deficit for the first
    ///   `FREE_J` closed frames of the gear and the refined one after (`FreeBound`).
    ///
    /// NOS: on the frames where the NOS is certainly in use (armed with more than two frames
    /// left, or from the schedule's arm frame on) the NOS mass and grip apply to the drive and
    /// the resistance alike; on the few frames around the end of the window the most favourable
    /// of both, as the cheap bound.  The speed bound is an upper bound of the true speed, and
    /// every map is monotone, so the walk dominates the race frame by frame.
    /// With `stop_above`: returns early once the bound provably exceeds it.
    fn tied_lb_core(
        &self,
        ts: &TiedSetup,
        clock: &FrameClock,
        s0: &State,
        sch: &Schedule,
        stop_above: f64,
    ) -> f64 {
        let l = self;
        if l.ms_rec(s0) {
            return l.ms_time(s0) - TIME_SLACK;
        }
        let iv = &ts.iv;
        let (dt, half, jn, ng) = (ts.dt, ts.half, ts.jn.min(sch.jn), ts.ng);
        let stimer = &clock.stimer;
        let mut fr = s0.frame_index;
        if fr < 0 {
            return f64::NEG_INFINITY;
        }
        // Frames on which the NOS may be in use [nb0, nb1) and on which it certainly is
        // [cb0, cb1).  From its first frame of use `a` (now if armed, else the schedule's arm
        // frame; the pool does not change before) the kernel uses it on every frame that starts
        // with `nitrous_left > 0` and subtracts `dt` in binary32 each time: frames a + j with
        // j < x, x = nitrous_left / dt.  Each of the at most x subtractions errs by at most half
        // an ulp of the pool (<= pool * 2^-24), in total pool^2 / (dt * 2^24) seconds; for
        // pool < 800 dt that is below 0.04 frames, so the frames j < x - 0.05 certainly use it
        // and the frames j >= x + 0.05 certainly do not.  For larger pools: two frames less of
        // certain use and the cheap bound's allowance of three frames more.
        let (mut nb0, mut nb1, mut cb0, mut cb1) = (fr, fr, fr, fr);
        let left = s0.nitrous_left as f64;
        let start = if s0.nitrous_armed {
            (s0.nitrous_left > 0.0f32).then_some(fr)
        } else if sch.arm_frame >= fr {
            Some(sch.arm_frame)
        } else {
            None
        };
        if let Some(a) = start {
            let pool = if s0.nitrous_armed {
                left
            } else {
                iv.pool_start as f64
            };
            nb0 = a;
            nb1 = a.saturating_add((pool / dt).ceil() as i32 + 3);
            if !s0.launch_boost_active && ts.tables[0].len() > 2 && left > 0.0 {
                let x = left / dt;
                if left < 800.0 * dt {
                    let n_sure = (x - 0.05).ceil();
                    let n_may = (x + 0.05).ceil();
                    if n_sure >= 1.0 {
                        cb0 = a;
                        cb1 = a.saturating_add(n_sure as i32);
                    }
                    let tight = a.saturating_add(n_may as i32);
                    if tight < nb1 {
                        nb1 = tight;
                    }
                } else if x.floor() < 1.0e8 && x.floor() > 2.0 {
                    cb0 = a;
                    cb1 = a.saturating_add(x.floor() as i32 - 2);
                }
            }
        }
        let blocks_on = tied_blocks_enabled();
        let mut v = s0.v as f64;
        let mut d = s0.dist as f64;
        let nseg = sch.seg_b.len();
        let mut si = 0usize;
        while fr < jn {
            let now = stimer[fr as usize] as f64;
            if now - TIME_SLACK > stop_above {
                return now - TIME_SLACK;
            }
            while si < nseg && sch.seg_b[si] <= fr {
                si += 1;
            }
            if si >= nseg {
                return f64::NEG_INFINITY; // no schedule for this frame: no statement
            }
            let g = sch.seg_g[si] as usize;
            let tc = sch.seg_tc[si];
            if g < 1 || g > ng {
                return f64::NEG_INFINITY;
            }
            let boost = fr >= nb0 && fr < nb1;
            let sure = fr >= cb0 && fr < cb1;
            // frames the gear has had its clutch closed (< 0: not closed)
            let closed: i64 = if !(tc >= 1.0) {
                -1
            } else if g == 1 {
                fr as i64 - (ts.r1 as i64 + 1)
            } else {
                (fr - if si > 0 { sch.seg_b[si - 1] } else { sch.start }) as i64
            };
            let mode = if sure { 2 } else { boost as usize };
            // an upshift into this gear: shift frame, clutch ramp and the first closed frames in
            // one table read (`TiedBlock`), when the schedule has exactly that shape here and the
            // NOS state does not change inside
            if blocks_on && closed < 0 && g >= 2 && tc == ts.ramp0 && si + 2 < nseg {
                let n = 1 + ts.r_len as i32 + FREE_J as i32;
                let e = fr + n;
                if sch.seg_b[si] == fr + 1
                    && sch.seg_g[si + 1] as usize == g
                    && sch.seg_tc[si + 1] == 0.0
                    && sch.seg_b[si + 1] == fr + 1 + ts.r_len as i32
                    && sch.seg_g[si + 2] as usize == g
                    && sch.seg_tc[si + 2] >= 1.0
                    && sch.seg_b[si + 2] >= e
                    && e <= jn
                    && ![nb0, nb1, cb0, cb1].iter().any(|&b| b > fr && b < e)
                {
                    let blk = ts.blocks[mode * (MAX_GEARS + 1) + g]
                        .get_or_init(|| l.tied_block(ts, g, mode));
                    let ix = v * (1.0 / FREE_CELL);
                    if blk.ok && ix >= 0.0 && ix < (blk.v.len() as f64) - 2.0 {
                        let mut i = ix as usize;
                        if (i as f64) * FREE_CELL > v {
                            i -= 1;
                        } else if ((i + 1) as f64) * FREE_CELL <= v {
                            i += 1;
                        }
                        let over = v - (i as f64) * FREE_CELL;
                        let (bv, bd) = l.tied_block_cell(ts, blk, g, mode, i);
                        let vo = bv + blk.lip * over;
                        let nf = n as f64;
                        let dsum = bd + nf * dt * blk.lip * over;
                        let dout =
                            (d + dsum * (1.0 + 1e-12) + nf * 1e-9) * (1.0 + 2.0 * nf * D_RND);
                        // (NaN: no block for this cell; a finish inside: frame by frame)
                        if !vo.is_nan() && dout <= half {
                            v = vo;
                            d = dout;
                            fr = e;
                            continue;
                        }
                    }
                }
            }
            if closed >= FREE_J as i64 {
                // a run of frames of one refined map: to the end of the schedule segment or the
                // next change of the NOS state, in one orbit jump
                let mut e = sch.seg_b[si].min(jn);
                for bnd in [nb0, nb1, cb0, cb1] {
                    if bnd > fr && bnd < e {
                        e = bnd;
                    }
                }
                let n = e - fr;
                if n >= TIED_JUMP_MIN {
                    let o = ts.orbits[mode * (MAX_GEARS + 1) + g]
                        .get_or_init(|| l.tied_orbit(ts, g, mode));
                    // the orbit point at or above v, and whether the orbit may be read past its end
                    let pick = if v < o.asc[0] {
                        (low_orbits_enabled() && !o.low.is_empty() && v <= o.low[o.low.len() - 1])
                            .then(|| (&o.low, &o.low_p, o.low_at(v), o.low_ext))
                    } else if v <= o.asc[o.asc.len() - 1] {
                        Some((&o.asc, &o.asc_p, o.asc_at(v), o.asc_ext))
                    } else if v <= o.desc[0] {
                        Some((&o.desc, &o.desc_p, o.desc_at(v), o.desc_ext))
                    } else {
                        None
                    };
                    if let Some((x, p, j, ext)) = pick {
                        let len = x.len();
                        // (an orbit that ends at its cap without a fixed point: jump to its end and
                        // go on from there; the same run, cut short)
                        let (nu, e) = if j + (n as usize) < len || ext {
                            (n as usize, e)
                        } else {
                            let m = (len - 1).saturating_sub(j);
                            (m, fr + m as i32)
                        };
                        if nu >= 1 {
                            let last = len - 1;
                            let val = |k: usize| if k <= last { x[k] } else { x[last] };
                            let pre = |k: usize| {
                                if k <= last {
                                    p[k]
                                } else {
                                    p[last] + ((k - last) as f64) * dt * x[last]
                                }
                            };
                            let pj = pre(j);
                            // distance bound after m frames of the run (rounding as `tail_lb`)
                            let dist_after = |m: usize| -> f64 {
                                let mf = m as f64;
                                (d + (pre(j + m) - pj) * (1.0 + 1e-12) + mf * 1e-9)
                                    * (1.0 + 2.0 * mf * D_RND)
                            };
                            let d_nu = dist_after(nu);
                            if d_nu > half {
                                // smallest m with the bound past the goal (`dist_after` grows
                                // with m): from a linear guess, step to it (2026-10-14; the same
                                // m as the bisection it replaces, in fewer evaluations)
                                let frac = (half - d) / (d_nu - d);
                                let mut m = if frac.is_finite() {
                                    ((frac * nu as f64).ceil() as usize).clamp(1, nu)
                                } else {
                                    nu
                                };
                                if dist_after(m) > half {
                                    while m > 1 && dist_after(m - 1) > half {
                                        m -= 1;
                                    }
                                } else {
                                    while m < nu && !(dist_after(m) > half) {
                                        m += 1;
                                    }
                                }
                                let cf = fr as usize + m - 1;
                                let dprev = dist_after(m - 1) * (1.0 + D_RND) + 1e-9;
                                return (stimer[cf] as f64) + (half - dprev) / val(j + m)
                                    - TIME_SLACK;
                            }
                            v = val(j + nu);
                            d = dist_after(nu);
                            fr = e;
                            continue;
                        }
                    }
                }
            }
            let tied = if closed >= 0 {
                l.tied_map(ts, g, mode, (closed >= FREE_J as i64) as usize, v)
            } else {
                None
            };
            let vn = if !(tc > 0.0) {
                l.walk_coast(ts, mode, v)
            } else if let Some(x) = tied {
                x
            } else {
                l.walk_peak(ts, g, mode, tc, v)
            };
            let d0 = d * (1.0 + D_RND) + 1e-9;
            let dn = d0 + dt * vn;
            if dn > half {
                return now + (half - d0) / vn - TIME_SLACK;
            }
            v = vn;
            d = dn;
            fr += 1;
        }
        f64::INFINITY
    }

    /// Control-free bound of FD row `fi` over all TP and NR rows.  With `need`: returns early
    /// with `NEG_INFINITY` once the bound is known not to exceed it.
    /// The monotone frame maps of FD row `fi` over all TP and NR rows of the line (see
    /// `FreeBound`), or `None` where the argument does not apply.  `ext` (2026-10-06, the
    /// schedule bound `tied_lb`): a third table set for frames with the NOS certainly in use, and
    /// the tighter treatment of the cell that holds a gear's redline speed.
    fn tied_setup(
        &self,
        clock: &FrameClock,
        fi: usize,
        ext: bool,
        lean: bool,
    ) -> Option<TiedSetup> {
        let l = self;
        let car = &l.car;
        let f = &l.fd[fi];
        // TP rows: the most favourable grip caps and rolling factor of the box
        let mut cap_n = 0.0f64;
        let mut cap_nos = 0.0f64;
        let mut roll_mult = f32::INFINITY;
        for t in &l.tp {
            cap_n = cap_n.max(t.cap_n);
            cap_nos = cap_nos.max(t.cap_nos);
            if t.roll_mult < roll_mult {
                roll_mult = t.roll_mult;
            }
        }
        // smallest grip force and largest rolling factor of the box (the no-wheelspin test and
        // the largest speed loss of a frame, see `upper` below)
        let mut grip_min = f64::INFINITY;
        let mut roll_mult_hi = 0.0f32;
        for t in &l.tp {
            grip_min = grip_min.min(t.grip_n as f64).min(t.grip_nos as f64);
            if t.roll_mult > roll_mult_hi {
                roll_mult_hi = t.roll_mult;
            }
        }
        let nis: Vec<u8> = (0..l.nr.len() as u8).collect();
        if nis.is_empty() || l.tp.is_empty() {
            return None;
        }
        let iv = l.nos_interval(fi, &nis, 0, nis.len() - 1);
        let dt = car.dt as f64;
        let half = l.target;
        let jn = clock.jn;
        let ng = car.ngears as usize;
        if !(1..=MAX_GEARS).contains(&ng) || !(dt > 0.0) {
            return None;
        }
        let rolling_lb = ((roll_mult * f.rollbase) as f64) * Q_DN;
        let cap_use = if cap_nos > cap_n { cap_nos } else { cap_n };
        let inv_use = if iv.inv_m_nos > f.inv_m_norm {
            iv.inv_m_nos
        } else {
            f.inv_m_norm
        };
        let inv_loss_nos = if iv.inv_m_nos_dn < f.inv_m_norm_dn {
            iv.inv_m_nos_dn
        } else {
            f.inv_m_norm_dn
        };
        let nlen = ((iv.pool_start as f64) / dt).ceil() as i32 + 3;
        let fac = 1.0 + 3.2e-7;
        let idle = car.idle as f64;
        let redline = car.redline as f64;
        let fspan = car.force_span as f64;
        let ts: Vec<f64> = car.torque.samples().iter().map(|&x| x as f64).collect();
        let nts = ts.len();
        // the rpm argument needs: a sane sampled curve with non-negative torque (so the upward
        // rounding factors bound it), a positive NOS torque constant, and gear ratios that fall
        // with the gear (an upshift lowers the wheel rpm).  Otherwise: peak torque everywhere.
        let mut tied_ok = fspan > 0.0
            && idle > 1.0
            && redline > idle
            && nts >= 2
            && ts.iter().all(|&x| x >= 0.0 && x.is_finite())
            && iv.nos_c_up >= 0.0;
        for g in 2..=ng {
            if !(f.combined[g] > 0.0 && f.combined[g] <= f.combined[g - 1]) {
                tied_ok = false;
            }
        }
        let decel_ok = car.peak_hp >= 0.0;
        // wheel rpm per unit speed (from above)
        let gpm: Vec<f64> = (0..=ng)
            .map(|g| {
                (f.combined[g] as f64) * 60.0 / (2.0 * (car.r as f64) * (car.pi_f32 as f64))
                    * (1.0 + 1e-5)
            })
            .collect();
        let vtop = f.vc[1..=ng].iter().cloned().fold(0.0f64, f64::max);
        if !(vtop.is_finite() && vtop > 0.0 && vtop < 1.0e4) {
            return None;
        }
        let ncell = ((vtop * 1.05 + 5.0) / FREE_CELL).ceil() as usize + 2;
        let kq = if tied_ok {
            ((nts - 1) as f64) / fspan
        } else {
            0.0
        };
        let r_len = clock.ramp_len.max(0) as usize;
        let ramp0 = (clock.ramp0 as f64).min(1.0);
        // clutch automaton (as `FrameClock::new`): frames until the clutch is closed after the
        // launch, and the factor by which a deficit shrinks over the ramp frames of an upshift
        let step_cl = |cl: f32, cd: f32| {
            let mut c = cl + car.dt / cd;
            c = kernel::pymin(1.0f32, c);
            c = kernel::pymax(0.0f32, c);
            if (c + car.eps_clutch) >= 1.0f32 {
                c = 1.0;
            }
            c
        };
        let r1 = {
            let mut c = step_cl(0.0, car.cd_first);
            let mut n = 0usize;
            while c < 1.0f32 && n < 1_000_000 {
                c = step_cl(c, car.cd_first);
                n += 1;
            }
            n
        };
        let shrink = {
            let mut c = step_cl(0.0, car.cd_other);
            let mut p = 1.0f64;
            let mut n = 0;
            while c < 1.0f32 && n < 1_000_000 {
                p *= 1.0 - (c as f64) * 0.5;
                c = step_cl(c, car.cd_other);
                n += 1;
            }
            p * (1.0 + 1e-6)
        };
        let tmax_any = if iv.tmax_nos > l.tmax_plain {
            iv.tmax_nos
        } else {
            l.tmax_plain
        };
        let cap_any = if cap_use > cap_n { cap_use } else { cap_n };
        let inv_any = if inv_use > f.inv_m_norm {
            inv_use
        } else {
            f.inv_m_norm
        };
        // largest one-frame speed gain per gear (any NOS state): closed clutch / shift frame
        let cmax: Vec<f64> = (0..=ng)
            .map(|g| dt * (tmax_any * f.k[g]).min(cap_any) * inv_any * fac)
            .collect();
        let csf: Vec<f64> = (0..=ng)
            .map(|g| dt * (tmax_any * f.k[g] * ramp0).min(cap_any) * inv_any * fac)
            .collect();
        // coarse deficit bound per gear (rpm), valid on every closed-clutch frame of the gear:
        // gear 1 collects at most one frame gain per launch-ramp frame; an upshift carries the
        // previous gear's deficit plus the shift frame's gain through the ramp; with the clutch
        // closed the deficit is at most max(itself, 2 * rpm-per-speed * gain).
        let mut e0 = vec![0.0f64; ng + 1];
        e0[1] = (r1 as f64 + 3.0) * gpm[1] * cmax[1] + 1.0;
        for g in 2..=ng {
            let at0 = shrink * (e0[g - 1] + gpm[g] * csf[g]) + 1.0;
            e0[g] = at0.max(2.0 * gpm[g] * cmax[g] + 1.0);
        }
        // Two-sided rpm tie (2026-10-06, `ext` only).  The deficit argument bounds the rpm from
        // below, which pins the torque only on the falling side of the curve.  From above: with
        // the clutch closed and no wheelspin, `kernel::step` sets rpm' = (rpm + wheel rpm) / 2
        // (clamped to idle from below), so the excess X = rpm - wheel rpm obeys
        //     X' <= X / 2 + rpm-per-speed * (speed lost in the frame)+ .
        // Wheelspin is zero at the end of every frame of a gear >= 2 whose largest engine force
        // (peak torque incl. NOS x the gear's force factor) stays below the smallest grip force,
        // unless the fake-graph offset applies, which needs speed x mph < first_gear_max_mph.
        // After FREE_J such frames the excess is at most X0 / 2^FREE_J plus twice the largest
        // per-frame speed loss in rpm; X0 <= redline + horizon x (spin_max + 1), since only the
        // wheelspin branch can lift the rpm above the redline, by at most that much per frame.
        // The drive torque is sampled at the new rpm <= max(idle, wheel rpm + X / 2).
        let nospin: Vec<bool> = (0..=ng)
            .map(|g| {
                ext && tied_ok
                    && g >= 2
                    && grip_min > 0.0
                    && grip_min.is_finite()
                    && tmax_any * f.kef[g] * (1.0 + 1e-5) <= grip_min * (1.0 - 1e-5)
            })
            .collect();
        let fake_v = if car.has_spin() {
            (f.first_gear_mph as f64) / (car.mph as f64) * (1.0 + 1e-5)
        } else {
            0.0
        };
        let rolling_ub = ((roll_mult_hi * f.rollbase) as f64) * Q_UP;
        let x0 = redline + (jn as f64) * ((car.spin_max as f64).max(0.0) + 1.0);
        let x_ok = x0.is_finite() && fake_v.is_finite() && rolling_ub.is_finite();
        // tables[tier][boost][gear]; built on demand per NOS state
        // `certain`: tables of frames on which the NOS is known to be in use (the NOS mass and
        // grip apply to the drive and to the resistance alike; `ext` only)
        // 2026-10-07: range maxima of the sampled torque (+ NOS quotient) in O(1) instead of a walk
        // over the samples of every cell: sparse tables over w[j] = ts[j] + nosq(r_j), one without
        // and one with the NOS term.  The same maxima as the walk.
        let sparse = |c_nos: f64| -> Vec<Vec<f64>> {
            if !tied_ok || !(tables_tier1_spin_free(&nospin) && x_ok) {
                return Vec::new();
            }
            let w: Vec<f64> = (0..nts)
                .map(|j| {
                    let r = idle + (j as f64) / kq;
                    ts[j] + if c_nos > 0.0 { c_nos / r } else { 0.0 }
                })
                .collect();
            let mut sp = vec![w];
            let mut k = 1usize;
            while (1usize << k) <= nts {
                let half = 1usize << (k - 1);
                let prev = &sp[k - 1];
                let cur: Vec<f64> = (0..=nts - (1usize << k))
                    .map(|i| {
                        if prev[i + half] > prev[i] {
                            prev[i + half]
                        } else {
                            prev[i]
                        }
                    })
                    .collect();
                sp.push(cur);
                k += 1;
            }
            sp
        };
        let sp_plain = sparse(0.0);
        let sp_boost = if iv.nos_c_up > 0.0 {
            sparse(iv.nos_c_up)
        } else {
            Vec::new()
        };
        let certain = std::cell::Cell::new(false);
        let build = |boost: bool,
                     tier: usize,
                     cpos: &Vec<Vec<f64>>|
         -> (Vec<FreeTab>, Vec<Vec<f64>>) {
            let sure = certain.get();
            let c_nos = if boost { iv.nos_c_up } else { 0.0 };
            let tmaxg = if boost { iv.tmax_nos } else { l.tmax_plain };
            let cap = if sure {
                cap_nos
            } else if boost {
                cap_use
            } else {
                cap_n
            };
            let inv = if sure {
                iv.inv_m_nos
            } else if boost {
                inv_use
            } else {
                f.inv_m_norm
            };
            let invl = if sure {
                iv.inv_m_nos_dn
            } else if boost {
                inv_loss_nos
            } else {
                f.inv_m_norm_dn
            };
            let nosq = |r: f64| if c_nos > 0.0 { c_nos / r } else { 0.0 };
            // largest T(r_j) + c / r_j over the curve breakpoints j >= i
            let mut suf = vec![f64::NEG_INFINITY; nts + 1];
            if tied_ok {
                for j in (0..nts).rev() {
                    let r = idle + (j as f64) / kq;
                    suf[j] = suf[j + 1].max(ts[j] + nosq(r));
                }
            }
            // largest T(r') + c / r' over all r' >= r (T is piecewise linear and constant
            // outside its span, c / r' convex: the maximum is at r or at a breakpoint above)
            // largest T(r') + c / r' over lo <= r' <= hi (the ends and the breakpoints between)
            let trange = |lo: f64, hi: f64| -> f64 {
                let at = |r: f64| -> f64 {
                    let r = if r < idle { idle } else { r };
                    let x = (r - idle) * kq;
                    let t = if x >= (nts - 1) as f64 {
                        ts[nts - 1]
                    } else {
                        let i = x.floor() as usize;
                        let fr = x - i as f64;
                        ts[i] * (1.0 - fr) + ts[i + 1] * fr
                    };
                    t + nosq(r)
                };
                let mut m = at(lo);
                let top = at(hi);
                if top > m {
                    m = top;
                }
                let j0 = (((lo - idle) * kq).floor() as i64).max(0);
                let j1 = (((hi - idle) * kq).ceil() as i64).min(nts as i64 - 1);
                let sp = if c_nos > 0.0 { &sp_boost } else { &sp_plain };
                if !sp.is_empty() {
                    // the samples the walk below takes: r_j in [lo - 1e-6, hi + 1e-6] (r_j grows
                    // with j, so they are consecutive)
                    let inside = |j: i64| {
                        let r = idle + (j as f64) / kq;
                        r >= lo - 1e-6 && r <= hi + 1e-6
                    };
                    let (mut ja, mut jb) = (j0, j1);
                    while ja <= jb && !inside(ja) {
                        ja += 1;
                    }
                    while jb >= ja && !inside(jb) {
                        jb -= 1;
                    }
                    if ja <= jb {
                        let (ja, jb) = (ja as usize, jb as usize);
                        let k = (usize::BITS - 1 - (jb - ja + 1).leading_zeros()) as usize;
                        let (x, y) = (sp[k][ja], sp[k][jb + 1 - (1usize << k)]);
                        let x = if y > x { y } else { x };
                        if x > m {
                            m = x;
                        }
                    }
                    return m;
                }
                let mut j = j0;
                while j <= j1 {
                    let r = idle + (j as f64) / kq;
                    if r >= lo - 1e-6 && r <= hi + 1e-6 {
                        let x = ts[j as usize] + nosq(r);
                        if x > m {
                            m = x;
                        }
                    }
                    j += 1;
                }
                m
            };
            let tsuf = |r: f64| -> f64 {
                let r = if r < idle { idle } else { r };
                let x = (r - idle) * kq;
                if x >= (nts - 1) as f64 {
                    return ts[nts - 1] + nosq(r);
                }
                let i = x.floor() as usize;
                let fr = x - i as f64;
                let here = ts[i] * (1.0 - fr) + ts[i + 1] * fr + nosq(r);
                here.max(suf[i + 1])
            };
            let mut per_g: Vec<FreeTab> = Vec::with_capacity(ng + 1);
            per_g.push(FreeTab {
                prev: Vec::new(),
                c: Vec::new(),
            });
            let mut gains: Vec<Vec<f64>> = vec![Vec::new(); ng + 1];
            for g in 1..=ng {
                let vc = f.vc[g];
                // tier 1: the speeds of the last FREE_J frames are above this cell minus the window
                let wshift = ((FREE_J as f64) * cmax[g] / FREE_CELL).ceil() as usize + 2;
                let mut sufc = vec![0.0f64; ncell + 1];
                if tier == 1 {
                    for i in (0..ncell).rev() {
                        sufc[i] = sufc[i + 1].max(cpos[g][i]);
                    }
                }
                // the gear's table ends a little above its redline speed (a closed clutch does
                // not go faster; beyond it callers use the peak-torque frame).  Above the redline
                // speed the car only loses speed (`decel_ok`): those cells have no gain, so the
                // gains beyond the table are the zeros they are initialised with.
                let keep = if decel_ok {
                    (((vc * 1.02 + 3.0) / FREE_CELL).ceil() as usize + 2).min(ncell)
                } else {
                    ncell
                };
                let mut tab = FreeTab {
                    prev: vec![0.0; keep],
                    c: vec![0.0; keep],
                };
                let mut gain = vec![0.0f64; ncell];
                let mut run = 0.0f64;
                // cell `i` of `tab.prev`, `tab.c` and `gain` alike
                #[allow(clippy::needless_range_loop)]
                for i in 0..keep {
                    let a = i as f64 * FREE_CELL;
                    let b = a + FREE_CELL;
                    let e = if tier == 0 {
                        e0[g]
                    } else {
                        let lo = i.saturating_sub(wshift);
                        let e1 = e0[g] / ((1u64 << FREE_J) as f64) + 2.0 * gpm[g] * sufc[lo] + 0.5;
                        if e1 < e0[g] { e1 } else { e0[g] }
                    };
                    let tq = if tied_ok {
                        // wheel rpm from below at the cell's lowest speed
                        let h = ((f.combined[g] as f64) * 60.0 * a
                            / (2.0 * (car.r as f64) * (car.pi_f32 as f64))
                            * (1.0 - 1e-5))
                            .min(redline);
                        let mut x = tsuf(h - e * 0.5 - 0.25);
                        // refined maps of a no-wheelspin gear: the rpm is also tied from above
                        if tier == 1 && nospin[g] && x_ok {
                            // speeds of the last frames: at least `a - back`, at most `b + 3`
                            let back = ((FREE_J + r_len + 2) as f64) * cmax[g] + 0.5;
                            let vb = b + 3.0;
                            let loss = dt
                                * ((f.k_drag as f64) * (1.0 + 1e-5) * vb * vb
                                    + rolling_ub
                                    + (car.efric_max as f64) * Q_UP)
                                * inv_any
                                * (1.0 + 1e-5);
                            if a - back >= fake_v && (FREE_J as f64 + 1.0) * loss <= 3.0 - FREE_CELL
                            {
                                let xs = x0 / ((1u64 << FREE_J) as f64) + 2.0 * gpm[g] * loss + 1.0;
                                let top = (gpm[g] * b + xs * 0.5 + 0.25).max(idle);
                                let y = trange(h - e * 0.5 - 0.25, top);
                                if y < x {
                                    x = y;
                                }
                            }
                        }
                        let x = x * Q_UP * (1.0 + 2e-6);
                        if x < tmaxg { x } else { tmaxg }
                    } else {
                        tmaxg
                    };
                    let mut acc = tq * f.k[g];
                    if acc > cap {
                        acc = cap;
                    }
                    acc *= inv;
                    let (c, x);
                    if b <= vc {
                        // net gain, resistance at the cell's lowest speed
                        c = dt * (acc - l.resist_lb(f.drag_lb, rolling_lb, a) * invl);
                        x = b + c;
                    } else if a > vc && decel_ok {
                        // above the redline speed the rev limiter replaces the drive by
                        // `-0.5 * frac * peak_hp <= 0`: the speed falls at least by the resistance
                        c = -dt * l.resist_lb(f.drag_lb, rolling_lb, a) * invl;
                        x = b + c;
                    } else if ext && decel_ok {
                        // the cell holding the redline speed (`ext`): at or below it the frame
                        // gains the net drive, above it the car only loses speed (as the cells
                        // above); `c` is the net gain, the loss is recomputed by the caller
                        let res = dt * l.resist_lb(f.drag_lb, rolling_lb, a) * invl;
                        c = dt * acc - res;
                        x = if vc + c > b - res { vc + c } else { b - res };
                    } else {
                        c = dt * acc;
                        x = if vc + c > b { vc + c } else { b };
                    }
                    tab.prev[i] = run;
                    tab.c[i] = c;
                    let x = x * fac;
                    if x > run {
                        run = x;
                    }
                    gain[i] = if c > 0.0 { c * fac } else { 0.0 };
                }
                gains[g] = gain;
                per_g.push(tab);
            }
            (per_g, gains)
        };
        // tier 0 of both NOS states first (the refined deficit needs the gains of either)
        let none: Vec<Vec<f64>> = Vec::new();
        let (t0p, g0p) = build(false, 0, &none);
        let (t0b, g0b) = build(true, 0, &none);
        let cpos: Vec<Vec<f64>> = (0..=ng)
            .map(|g| {
                if g == 0 {
                    Vec::new()
                } else {
                    g0p[g]
                        .iter()
                        .zip(&g0b[g])
                        .map(|(a, b)| if a > b { *a } else { *b })
                        .collect()
                }
            })
            .collect();
        let (t1p, _) = build(false, 1, &cpos);
        // `lean`: no refined table for frames with the NOS merely possible (the schedule bound
        // has at most a frame or two of those; `tied_map` uses the coarse table there)
        let t1b = if lean {
            (0..=ng)
                .map(|_| FreeTab {
                    prev: Vec::new(),
                    c: Vec::new(),
                })
                .collect()
        } else {
            build(true, 1, &cpos).0
        };
        let mut tables = vec![vec![t0p, t0b], vec![t1p, t1b]];
        if ext {
            certain.set(true);
            let (t0c, _) = build(true, 0, &none);
            let (t1c, _) = build(true, 1, &cpos);
            certain.set(false);
            tables[0].push(t0c);
            tables[1].push(t1c);
        }
        Some(TiedSetup {
            cap_n,
            cap_nos,
            cap_use,
            inv_use,
            inv_loss_nos,
            iv,
            rolling_lb,
            nlen,
            fac,
            r_len,
            ramp0,
            r1,
            decel_ok,
            ng,
            dt,
            half,
            jn,
            lean,
            orbits: (0..tables[0].len() * (MAX_GEARS + 1))
                .map(|_| Default::default())
                .collect(),
            blocks: (0..tables[0].len() * (MAX_GEARS + 1))
                .map(|_| Default::default())
                .collect(),
            tables,
        })
    }

    /// The closed-clutch frame map of gear `g` (`mode`: 0 plain, 1 NOS possible, 2 NOS certain;
    /// `tier`: 0 coarse / 1 refined rpm deficit) at the speed bound `v`: an upper bound of the
    /// next speed of every real state at or below `v`.  `None` outside the table.
    #[inline(always)]
    fn tied_map(&self, ts: &TiedSetup, g: usize, mode: usize, tier: usize, v: f64) -> Option<f64> {
        // (the coarse deficit bounds the refined one: its map is valid on every closed frame)
        let tier = if ts.lean && mode == 1 { 0 } else { tier };
        let tab = &ts.tables[tier][mode][g];
        let ix = v * (1.0 / FREE_CELL);
        if !(ix >= 0.0) || !(ix < (tab.c.len() as f64) - 2.0) {
            return None;
        }
        let mut i = ix as usize;
        // the cell [a, a + FREE_CELL) holding v (the product above may round across an edge)
        if (i as f64) * FREE_CELL > v {
            i -= 1;
        } else if ((i + 1) as f64) * FREE_CELL <= v {
            i += 1;
        }
        let f = &self.fd[0];
        let c = tab.c[i];
        let vc = f.vc[g];
        let a = i as f64 * FREE_CELL;
        let b = a + FREE_CELL;
        let here = if b <= vc || (a > vc && ts.decel_ok) {
            v + c
        } else if ts.decel_ok {
            // the cell of the redline speed: net gain up to it, only the loss above
            let invl = match mode {
                2 => ts.iv.inv_m_nos_dn,
                1 => ts.inv_loss_nos,
                _ => f.inv_m_norm_dn,
            };
            let res = ts.dt * self.resist_lb(f.drag_lb, ts.rolling_lb, a) * invl;
            if v <= vc {
                v + c
            } else if vc + c > v - res {
                vc + c
            } else {
                v - res
            }
        } else if vc + c > v {
            vc + c
        } else {
            v
        } * ts.fac;
        let x = if tab.prev[i] > here {
            tab.prev[i]
        } else {
            here
        };
        Some(if x < 0.0 { 0.0 } else { x })
    }

    /// Closed-throttle frame of the walk (`mode` as `tied_map`): no drive, the speed falls at
    /// least by the resistance (the map v -> v - dt * resistance(v) / mass is increasing).
    #[inline(always)]
    fn walk_coast(&self, ts: &TiedSetup, mode: usize, v: f64) -> f64 {
        let f = &self.fd[0];
        let invl = match mode {
            2 => ts.iv.inv_m_nos_dn,
            1 => ts.inv_loss_nos,
            _ => f.inv_m_norm_dn,
        };
        let x = v - ts.dt * self.resist_lb(f.drag_lb, ts.rolling_lb, v) * invl;
        (if x > 0.0 { x } else { 0.0 }) * ts.fac
    }

    /// Peak-torque frame of gear `g` with throttle x clutch `tc` (`FreeBound`'s shift / launch
    /// frame; `mode` as `tied_map`).
    #[inline(always)]
    fn walk_peak(&self, ts: &TiedSetup, g: usize, mode: usize, tc: f64, v: f64) -> f64 {
        let f = &self.fd[0];
        let iv = &ts.iv;
        let (tmaxg, cap, inv, invl) = match mode {
            2 => (iv.tmax_nos, ts.cap_nos, iv.inv_m_nos, iv.inv_m_nos_dn),
            1 => (iv.tmax_nos, ts.cap_use, ts.inv_use, ts.inv_loss_nos),
            _ => (self.tmax_plain, ts.cap_n, f.inv_m_norm, f.inv_m_norm_dn),
        };
        let vc = f.vc[g];
        let mut a = tmaxg * f.k[g] * (if tc < 1.0 { tc } else { 1.0 });
        if a > cap {
            a = cap;
        }
        a *= inv;
        let la = if v <= vc {
            self.resist_lb(f.drag_lb, ts.rolling_lb, v) * invl
        } else {
            0.0
        };
        let ap = if a - la < 0.0 { 0.0 } else { a - la };
        let c = ts.dt * ap;
        (if c <= 0.0 {
            v
        } else if v >= vc {
            if vc + c > v { vc + c } else { v }
        } else {
            v + c
        }) * ts.fac
    }

    /// The upshift block into gear `g` (see `TiedBlock`); its cells are filled on first use.
    fn tied_block(&self, ts: &TiedSetup, g: usize, mode: usize) -> TiedBlock {
        TIED_BUILDS[1].fetch_add(1, Ordering::Relaxed);
        let n = 1 + ts.r_len + FREE_J;
        let tab = &ts.tables[0][mode][g];
        let cells = tab.c.len();
        // the argument needs every map of the block to be non-expansive (up to `fac`): the gains
        // of the tied table must not grow with the speed (and the shift frame must stay below
        // the gear's redline speed, where its map steps up: checked per cell)
        let ok = ts.decel_ok
            && ts.r_len >= 1
            && ts.ramp0 < 1.0
            && tab.c.windows(2).all(|w| w[1] <= w[0]);
        let unset = || {
            (0..if ok { cells } else { 0 })
                .map(|_| std::sync::atomic::AtomicU64::new(BLOCK_UNSET))
                .collect::<Vec<_>>()
        };
        TiedBlock {
            ok,
            v: unset(),
            d: unset(),
            lip: ts.fac.powi(n as i32) * (1.0 + 1e-9),
        }
    }

    /// (speed after, distance within) the upshift block into gear `g` from the lower edge of
    /// cell `i`; NaN: no statement for this cell.
    fn tied_block_cell(
        &self,
        ts: &TiedSetup,
        blk: &TiedBlock,
        g: usize,
        mode: usize,
        i: usize,
    ) -> (f64, f64) {
        let (bv, bd) = (
            blk.v[i].load(Ordering::Relaxed),
            blk.d[i].load(Ordering::Relaxed),
        );
        if bv != BLOCK_UNSET && bd != BLOCK_UNSET {
            return (f64::from_bits(bv), f64::from_bits(bd));
        }
        let a = i as f64 * FREE_CELL;
        let (mut vo, mut dout) = (f64::NAN, f64::NAN);
        if a + FREE_CELL < self.fd[0].vc[g] {
            let mut v = self.walk_peak(ts, g, mode, ts.ramp0, a);
            let mut dsum = v;
            for _ in 0..ts.r_len {
                v = self.walk_coast(ts, mode, v);
                dsum += v;
            }
            let mut ok = true;
            for _ in 0..FREE_J {
                match self.tied_map(ts, g, mode, 0, v) {
                    Some(x) => {
                        v = x;
                        dsum += v;
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                vo = v;
                dout = ts.dt * dsum;
            }
        }
        // (two threads may fill a cell at once: both write the same bits)
        blk.v[i].store(vo.to_bits(), Ordering::Relaxed);
        blk.d[i].store(dout.to_bits(), Ordering::Relaxed);
        (vo, dout)
    }

    fn tied_orbit(&self, ts: &TiedSetup, g: usize, mode: usize) -> TiedOrbit {
        let mut o = TiedOrbit::default();
        let dt = ts.dt;
        // ascending, from well below the speeds at which the gear is entered (a slower state
        // is walked frame by frame)
        let mut x = if g >= 2 {
            (self.fd[0].vc[g - 1] * 0.45 / FREE_CELL).floor() * FREE_CELL
        } else {
            0.0
        };
        if !(x >= 0.0 && x.is_finite()) {
            x = 0.0;
        }
        let mut p = 0.0f64;
        o.asc.push(x);
        o.asc_p.push(p);
        while o.asc.len() < TIED_ASC_CAP {
            let Some(y) = self.tied_map(ts, g, mode, 1, x) else {
                break;
            };
            if !(y > x) {
                o.asc_ext = y <= x;
                break;
            }
            p += dt * y;
            o.asc.push(y);
            o.asc_p.push(p);
            x = y;
        }
        // descending from the top of the table
        let mut x = ((ts.tables[1][mode][g].c.len().max(4) - 4) as f64) * FREE_CELL;
        let mut p = 0.0f64;
        o.desc.push(x);
        o.desc_p.push(p);
        while let Some(y) = self.tied_map(ts, g, mode, 1, x) {
            if !(y < x) {
                o.desc_ext = y <= x;
                break;
            }
            if o.desc.len() >= TIED_DESC_CAP {
                // still falling: every later iterate is below the last stored value
                o.desc_ext = true;
                break;
            }
            p += dt * y;
            o.desc.push(y);
            o.desc_p.push(p);
            x = y;
        }
        let cells = ts.tables[1][mode][g]
            .c
            .len()
            .max(ts.tables[0][mode][g].c.len())
            + 3;
        o.asc_ix = (0..cells)
            .map(|i| o.asc.partition_point(|x| *x < i as f64 * FREE_CELL) as u16)
            .collect();
        // the low orbit (see `TiedOrbit::low`): from 0 up to where it meets `asc[0]`
        if o.asc[0] > 0.0 && low_orbits_enabled() {
            let mut x = 0.0f64;
            let mut p = 0.0f64;
            o.low.push(x);
            o.low_p.push(p);
            while o.low.len() < TIED_ASC_CAP {
                let Some(y) = self.tied_map(ts, g, mode, 1, x) else {
                    break;
                };
                if !(y > x) {
                    o.low_ext = y <= x;
                    break;
                }
                p += dt * y;
                o.low.push(y);
                o.low_p.push(p);
                x = y;
                if x >= o.asc[0] {
                    break;
                }
            }
            o.low_ix = (0..cells)
                .map(|i| o.low.partition_point(|x| *x < i as f64 * FREE_CELL) as u16)
                .collect();
        }
        o.desc_ix = (0..cells)
            .map(|i| o.desc.partition_point(|y| *y >= i as f64 * FREE_CELL) as u16)
            .collect();
        o
    }

    fn free_lb_fd(&self, clock: &FrameClock, fi: usize, need: Option<f64>) -> f64 {
        let l = self;
        let f = &l.fd[fi];
        let Some(ts) = self.tied_setup(clock, fi, true, false) else {
            return f64::NEG_INFINITY;
        };
        let cap_nos = ts.cap_nos;
        // Manual launch (2026-10-08): a race may let the clutch in after green and run the
        // clutch-launch nitrous boost (0.1 s) from then on (first gear one frame later), besides
        // its NOS window.
        // Such a race, taken from its launch frame on, is a race of this family with the NOS
        // possibly in use also on its first `boost_frames` frames, and its clock is later by the
        // frames before the launch (counting them as 0 keeps a lower bound).
        let boost_frames: i32 = if kernel::manual_launch() {
            ((kernel::LAUNCH_BOOST_TIME as f64) / ts.dt).ceil() as i32 + 2
        } else {
            0
        };
        // frames every NOS window of a family certainly covers (2026-10-06): a window lasts at
        // least `sure_len` frames for every NR row of the box
        let pool_min =
            l.nr.iter()
                .map(|n| n.nos_start)
                .fold(f32::INFINITY, f32::min);
        let sure_len = if pool_min > 0.0f32 && pool_min.is_finite() {
            ((pool_min as f64) / ts.dt).floor() as i32 - 2
        } else {
            0
        };
        let TiedSetup {
            cap_n,
            cap_use,
            inv_use,
            inv_loss_nos,
            ref iv,
            rolling_lb,
            nlen,
            fac,
            r_len,
            ramp0,
            r1,
            decel_ok,
            ng,
            dt,
            half,
            jn,
            ref tables,
            ..
        } = ts;

        #[derive(Clone, Copy)]
        struct St {
            v: f64,
            d: f64,
            on: bool,
        }
        let off = St {
            v: 0.0,
            d: 0.0,
            on: false,
        };
        let stimer = &clock.stimer;
        // one fantasy family with the NOS window [a0, a1); lowers `best`
        // (2026-10-06) `[c0, c1)`: the frames on which the NOS is in use in every race of the
        // family; there its mass and grip apply to the drive and to the resistance alike.
        let run = |a0: i32, a1: i32, c0: i32, c1: i32, best: &mut f64| {
            // peak-torque frame of gear g with throttle x clutch `tcf`, or a closed-throttle frame
            let frame =
                |v: f64, d: f64, g: usize, tcf: f64, coast: bool, fr: i32| -> (f64, f64, f64) {
                    let boost = (fr >= a0 && fr < a1) || fr < boost_frames;
                    let sure = fr >= c0 && fr < c1;
                    let vn = if coast {
                        // closed throttle: no drive, the speed falls at least by the resistance
                        // (the map v -> v - dt * resistance(v) / mass is increasing)
                        let invl = if sure {
                            iv.inv_m_nos_dn
                        } else if boost {
                            inv_loss_nos
                        } else {
                            f.inv_m_norm_dn
                        };
                        let x = v - dt * l.resist_lb(f.drag_lb, rolling_lb, v) * invl;
                        (if x > 0.0 { x } else { 0.0 }) * fac
                    } else {
                        let vc = f.vc[g];
                        let tmaxg = if boost { iv.tmax_nos } else { l.tmax_plain };
                        let cap = if sure {
                            cap_nos
                        } else if boost {
                            cap_use
                        } else {
                            cap_n
                        };
                        let inv = if sure {
                            iv.inv_m_nos
                        } else if boost {
                            inv_use
                        } else {
                            f.inv_m_norm
                        };
                        let invl = if sure {
                            iv.inv_m_nos_dn
                        } else if boost {
                            inv_loss_nos
                        } else {
                            f.inv_m_norm_dn
                        };
                        let mut a = tmaxg * f.k[g] * tcf;
                        if a > cap {
                            a = cap;
                        }
                        a *= inv;
                        let la = if v <= vc {
                            l.resist_lb(f.drag_lb, rolling_lb, v) * invl
                        } else {
                            0.0
                        };
                        let ap = if a - la < 0.0 { 0.0 } else { a - la };
                        let c = dt * ap;
                        (if c <= 0.0 {
                            v
                        } else if v >= vc {
                            if vc + c > v { vc + c } else { v }
                        } else {
                            v + c
                        }) * fac
                    };
                    let d0 = d * (1.0 + D_RND) + 1e-9;
                    (vn, d0, d0 + dt * vn)
                };
            // closed-clutch frame of gear g from the table of `tier`
            let tied = |v: f64, d: f64, g: usize, tier: usize, fr: i32| -> (f64, f64, f64) {
                let boost = (fr >= a0 && fr < a1) || fr < boost_frames;
                let sure = fr >= c0 && fr < c1;
                let tab = &tables[tier][if sure { 2 } else { boost as usize }][g];
                let ix = (v / FREE_CELL).floor();
                if !(ix >= 0.0) || ix as usize + 1 >= tab.c.len() {
                    return frame(v, d, g, 1.0, false, fr);
                }
                let i = ix as usize;
                let c = tab.c[i];
                let vc = f.vc[g];
                let a = i as f64 * FREE_CELL;
                let b = a + FREE_CELL;
                let here = (if b <= vc || (a > vc && decel_ok) {
                    v + c
                } else if decel_ok {
                    // the cell of the redline speed: net gain up to it, only the loss above
                    let invl = if sure {
                        iv.inv_m_nos_dn
                    } else if boost {
                        inv_loss_nos
                    } else {
                        f.inv_m_norm_dn
                    };
                    let res = dt * l.resist_lb(f.drag_lb, rolling_lb, a) * invl;
                    if v <= vc {
                        v + c
                    } else if vc + c > v - res {
                        vc + c
                    } else {
                        v - res
                    }
                } else if vc + c > v {
                    vc + c
                } else {
                    v
                }) * fac;
                let mut vn = if tab.prev[i] > here {
                    tab.prev[i]
                } else {
                    here
                };
                if vn < 0.0 {
                    vn = 0.0;
                }
                let d0 = d * (1.0 + D_RND) + 1e-9;
                (vn, d0, d0 + dt * vn)
            };
            let cross = |fr: i32, d0: f64, dn: f64, vn: f64, best: &mut f64| -> bool {
                if dn > half {
                    let tm = (stimer[fr as usize] as f64) + (half - d0) / vn - TIME_SLACK;
                    if tm < *best {
                        *best = tm;
                    }
                    true
                } else {
                    false
                }
            };
            let merge = |slot: &mut St, v: f64, d: f64| {
                if !slot.on {
                    *slot = St { v, d, on: true };
                } else {
                    if v > slot.v {
                        slot.v = v;
                    }
                    if d > slot.d {
                        slot.d = d;
                    }
                }
            };
            let mut g1 = St {
                v: 0.0,
                d: 0.0,
                on: true,
            };
            // cls[g][m]: gear g >= 2 with the clutch closed for m frames (m = FREE_J: or more)
            let mut cls = vec![[off; FREE_J + 1]; ng + 1];
            let horizon = jn as usize + r_len + 4;
            // arr[g][frame]: states entering gear g's first closed-clutch frame
            let mut arr: Vec<Vec<St>> = vec![vec![off; horizon]; ng + 1];
            let mut any = vec![off; ng + 1];
            let mut fr = 0i32;
            while fr < jn {
                if (stimer[fr as usize] as f64) - TIME_SLACK > *best {
                    break;
                }
                any[1] = g1;
                for g in 2..=ng {
                    let a = arr[g][fr as usize];
                    if a.on {
                        merge(&mut cls[g][0], a.v, a.d);
                    }
                    let mut m = off;
                    for c in cls[g].iter() {
                        if c.on {
                            merge(&mut m, c.v, c.d);
                        }
                    }
                    any[g] = m;
                }
                // upshifts into gear g on this frame, from any state of gear g - 1
                for g in 2..=ng {
                    let src = any[g - 1];
                    if !src.on {
                        continue;
                    }
                    let (mut v, d0, mut d) = frame(src.v, src.d, g, ramp0, false, fr);
                    if cross(fr, d0, d, v, best) {
                        continue;
                    }
                    let mut alive = true;
                    for j in 1..=r_len {
                        let ff = fr + j as i32;
                        if ff >= jn {
                            alive = false;
                            break;
                        }
                        let (vn, dz, dn) = frame(v, d, g, 0.0, true, ff);
                        if cross(ff, dz, dn, vn, best) {
                            alive = false;
                            break;
                        }
                        v = vn;
                        d = dn;
                    }
                    if alive {
                        let at = fr as usize + 1 + r_len;
                        if at < horizon {
                            merge(&mut arr[g][at], v, d);
                        }
                    }
                }
                if g1.on {
                    // gear 1: launch ramp at peak torque, then the coarse, then the refined bound
                    let f0 = r1 + 1;
                    let (vn, d0, dn) = if (fr as usize) < f0 {
                        frame(g1.v, g1.d, 1, 1.0, false, fr)
                    } else if (fr as usize) < f0 + FREE_J {
                        tied(g1.v, g1.d, 1, 0, fr)
                    } else {
                        tied(g1.v, g1.d, 1, 1, fr)
                    };
                    if cross(fr, d0, dn, vn, best) {
                        g1.on = false;
                    } else {
                        g1.v = vn;
                        g1.d = dn;
                    }
                }
                for (g, cl) in cls.iter_mut().enumerate().take(ng + 1).skip(2) {
                    let old = *cl;
                    let mut new = [off; FREE_J + 1];
                    for (m, c) in old.iter().enumerate() {
                        if !c.on {
                            continue;
                        }
                        let (vn, d0, dn) = tied(c.v, c.d, g, if m >= FREE_J { 1 } else { 0 }, fr);
                        if cross(fr, d0, dn, vn, best) {
                            continue;
                        }
                        merge(&mut new[if m < FREE_J { m + 1 } else { FREE_J }], vn, dn);
                    }
                    *cl = new;
                }
                fr += 1;
            }
        };
        if let Some(need) = need {
            // NOS on every frame dominates every window: one run often settles the question
            let mut all = f64::INFINITY;
            run(0, i32::MAX, 0, 0, &mut all);
            if all > need {
                return all;
            }
        }
        let mut best = f64::INFINITY;
        run(0, 0, 0, 0, &mut best);
        let mut a = 0i32;
        while a < jn {
            if need.is_some_and(|n| !(best > n)) {
                return f64::NEG_INFINITY;
            }
            if (stimer[a as usize] as f64) - TIME_SLACK > best {
                break;
            }
            run(
                a,
                (a + FREE_ARM_STRIDE - 1).saturating_add(nlen),
                a + FREE_ARM_STRIDE - 1,
                a.saturating_add(sure_len),
                &mut best,
            );
            a += FREE_ARM_STRIDE;
        }
        if need.is_some_and(|n| !(best > n)) {
            return f64::NEG_INFINITY;
        }
        best
    }
}
/// Manual launch (2026-10-08): the race bounds know neither the neutral frames before a late
/// launch nor the clutch-launch nitrous boost, so they make no statement from a state of a late
/// launch until the car is in gear and the boost is over (from then on the state and the
/// schedule are those of any launched race).
#[inline(always)]
fn bound_applies(s: &State) -> bool {
    !s.launch_boost_active && (s.launch_frame == 0 || s.gear >= 1)
}

/// Valid lower bound on the goal time of one tune under arbitrary controls (2026-09-29an): the
/// certificate's cheap bound on a 1 x 1 x 1 tune lattice, evaluated against a per-candidate control
/// schedule.  Used to abandon control-search candidates that provably cannot beat the incumbent.
#[derive(Clone)]
pub struct RaceBound {
    line: LineCtx,
    iv: NosIv,
    clock: FrameClock,
    /// where the frame maps of the schedule bound `tied_lb` live (2026-10-06): a store shared
    /// with the other bounds of the request, and this tune's id in it
    tied_cache: std::sync::Arc<TiedCache>,
    tied_id: u64,
    /// Check/drop counters by race-fraction bucket, shared by every bound of one search context
    /// (2026-09-30au; they steer which frames are checked, never a value).
    pub policy: std::sync::Arc<PrunePolicy>,
}

/// Payoff statistics of mid-race abandonment checks (2026-09-30au): per 5 % bucket of the
/// incumbent's time, how many checks ran and how many dropped their lane.
#[derive(Default)]
pub struct PrunePolicy {
    pub checks: [std::sync::atomic::AtomicU64; 20],
    pub drops: [std::sync::atomic::AtomicU64; 20],
    pub batches: std::sync::atomic::AtomicU64,
    /// 2026-10-06: recent pay-off of the schedule bound before a sweep's batches (candidates
    /// tried, candidates pruned, sweeps seen) and of launch-table pruning (states handled,
    /// states pruned, calls seen).  They decide whether the next sweep / call tries at all.
    pub judge: [std::sync::atomic::AtomicU64; 3],
    pub pres: [std::sync::atomic::AtomicU64; 3],
}

/// Smallest recent success rate at which a pruning pass keeps running on every call.
const PAYOFF_MIN: f64 = 0.25;

/// Whether a pruning pass with the recent record `stat` = [tried, pruned, calls] should run now:
/// always while there is little record, while it pays, and on every 16th call regardless (so
/// the record follows the search).  The decision only spends or saves work.
pub fn payoff_gate(stat: &[std::sync::atomic::AtomicU64; 3]) -> bool {
    let call = stat[2].fetch_add(1, Ordering::Relaxed);
    let tried = stat[0].load(Ordering::Relaxed);
    let pruned = stat[1].load(Ordering::Relaxed);
    tried < 4096 || (pruned as f64) >= PAYOFF_MIN * (tried as f64) || call.is_multiple_of(16)
}

/// Record the outcome of a pruning pass (the record is halved now and then, so it stays recent).
pub fn payoff_note(stat: &[std::sync::atomic::AtomicU64; 3], tried: u64, pruned: u64) {
    let t = stat[0].fetch_add(tried, Ordering::Relaxed) + tried;
    stat[1].fetch_add(pruned, Ordering::Relaxed);
    if t > (1 << 18) {
        // (not atomic as a pair: the ratio is only a hint)
        stat[0].store(t / 2, Ordering::Relaxed);
        let p = stat[1].load(Ordering::Relaxed);
        stat[1].store(p / 2, Ordering::Relaxed);
    }
}

impl PrunePolicy {
    /// The process-wide statistics of one goal metric (0 quarter mile, 1 half mile, else other):
    /// every build screened in a request shares what the earlier ones learned.
    pub fn shared(metric: i32) -> std::sync::Arc<PrunePolicy> {
        static P: std::sync::LazyLock<[std::sync::Arc<PrunePolicy>; 3]> =
            std::sync::LazyLock::new(Default::default);
        P[metric.clamp(0, 2) as usize].clone()
    }
}

impl RaceBound {
    /// `line` must be built on exactly one FD, TP and NR row (the race's tune).
    pub fn new(line: LineCtx) -> Result<Self, String> {
        Self::with_policy(line, Default::default())
    }

    /// `new` sharing the check statistics `policy` with other bounds.
    pub fn with_policy(line: LineCtx, policy: std::sync::Arc<PrunePolicy>) -> Result<Self, String> {
        if line.nfd != 1 || line.ntp != 1 || line.nnr != 1 {
            return Err("race bound needs a 1 x 1 x 1 tune lattice".into());
        }
        let iv = line.nos_interval(0, &[0], 0, 0);
        let clock = FrameClock::new(&line.car, line.max_time)?;
        Ok(RaceBound {
            line,
            iv,
            clock,
            tied_cache: std::sync::Arc::new(TiedCache::new(1)),
            tied_id: 0,
            policy,
        })
    }

    /// The schedule bound from the exact state `s` (see `LineCtx::tied_lb_core`); `NEG_INFINITY`
    /// where it makes no statement.  `stop_above` as in `lb_above`.
    pub fn tied_lb(&self, h: &TiedHandle, s: &State, sch: &Schedule, stop_above: f64) -> f64 {
        if !bound_applies(s) {
            return f64::NEG_INFINITY;
        }
        static TIMED: std::sync::LazyLock<bool> =
            std::sync::LazyLock::new(|| std::env::var_os("CSR2_PRUNE_STATS").is_some());
        let t0 = (*TIMED).then(std::time::Instant::now);
        let lb = match h.get_or_init(|| {
            let t = std::time::Instant::now();
            let r = self.line.tied_setup(&self.clock, 0, true, true);
            TIED_BUILDS[3].fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
            r
        }) {
            Some(ts) => self.line.tied_lb_core(ts, &self.clock, s, sch, stop_above),
            None => f64::NEG_INFINITY,
        };
        if let Some(t0) = t0 {
            TIED_BUILDS[2].fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        lb
    }

    /// This tune's frame maps (kept by the caller for a batch of `tied_lb` calls).
    pub fn tied_handle(&self) -> TiedHandle {
        self.tied_cache.get(self.tied_id)
    }

    /// Keep the frame maps in `cache` under `id`; `id` must identify the tune (car, rows and
    /// horizon of this bound) among everything that uses the cache.
    pub fn share_tied(&mut self, cache: std::sync::Arc<TiedCache>, id: u64) {
        self.tied_cache = cache;
        self.tied_id = id;
    }

    /// The control schedule of `ctl` from the green state `pre` (launch-table lanes).
    pub fn schedule_pre(&self, pre: &Pre, ctl: &Controls) -> Schedule {
        build_schedule(&self.line.car, pre, ctl, &self.clock)
    }

    /// `describes` without the green state.
    pub fn describes_tune(&self, car: &Car, tn: &Tune, dist: f64, maxt: f64, metric: i32) -> bool {
        let l = &self.line;
        l.metric == metric
            && l.distance.to_bits() == dist.to_bits()
            && l.max_time.to_bits() == maxt.to_bits()
            && l.compose_tune(0, 0, 0).bits_eq(tn)
            && l.car.bits_eq(car)
    }

    /// The control-free bound of this one tune (see `FreeBound`; diagnostics and verification).
    pub fn free_lb(&self) -> f64 {
        self.line.free_lb_fd(&self.clock, 0, None)
    }

    pub fn schedule(&self, ctl: &Controls) -> Schedule {
        build_schedule(&self.line.car, &self.line.pre, ctl, &self.clock)
    }

    /// `schedule` into a reused buffer (no allocation once warm).
    pub fn schedule_into(&self, ctl: &Controls, out: &mut Schedule) {
        build_schedule_into(&self.line.car, &self.line.pre, ctl, &self.clock, out)
    }

    /// The schedule of `ctl` from the exact mid-race state `s` on (`build_schedule_from_into`):
    /// for bounds taken at `s` or later states of the same race.
    pub fn schedule_from_into(&self, s: &State, ctl: &Controls, out: &mut Schedule) {
        build_schedule_from_into(
            &self.line.car,
            &self.line.pre,
            ctl,
            &self.clock,
            Some(s),
            out,
        )
    }

    /// `lb` with an early exit once the bound provably exceeds `stop_above` (the returned value
    /// is then still a valid lower bound, above `stop_above`).
    pub fn lb_above(&self, s: &State, sch: &Schedule, stop_above: f64) -> f64 {
        if !bound_applies(s) {
            return f64::NEG_INFINITY;
        }
        self.line.cheap_lb_core(
            0,
            0,
            s,
            &self.iv,
            stop_above,
            sch.jn,
            sch.arm_frame,
            sch.g_last,
            &sch.seg_b,
            &sch.seg_g,
            &sch.seg_tc,
        )
    }

    /// Whether this bound describes exactly the race of (car, tune, green state, distance,
    /// max_time, metric) (2026-09-30au): the lattice's composed tune, car, green state and race
    /// limits must be bit-identical, otherwise the bound must not be used.
    pub fn describes(
        &self,
        car: &Car,
        tn: &Tune,
        pre: &Pre,
        dist: f64,
        maxt: f64,
        metric: i32,
    ) -> bool {
        let l = &self.line;
        l.metric == metric
            && l.distance.to_bits() == dist.to_bits()
            && l.max_time.to_bits() == maxt.to_bits()
            && l.compose_tune(0, 0, 0).bits_eq(tn)
            && l.pre.bits_eq(pre)
            && l.car.bits_eq(car)
    }

    /// Lower bound on the goal time from `s` (a state of this tune's race under `sch`'s controls).
    pub fn lb(&self, s: &State, sch: &Schedule) -> f64 {
        if !bound_applies(s) {
            return f64::NEG_INFINITY;
        }
        self.line.cheap_lb_core(
            0,
            0,
            s,
            &self.iv,
            f64::INFINITY,
            sch.jn,
            sch.arm_frame,
            sch.g_last,
            &sch.seg_b,
            &sch.seg_g,
            &sch.seg_tc,
        )
    }
}

impl LineCtx {
    /// This context's own control schedule (tests: `build_schedule` must reproduce it).
    pub fn own_schedule(&self) -> Schedule {
        Schedule {
            start: 0,
            jn: self.jn,
            arm_frame: self.arm_frame,
            g_last: self.g_last,
            seg_b: self.seg_b.clone(),
            seg_g: self.seg_g.clone(),
            seg_tc: self.seg_tc.clone(),
        }
    }

    pub fn frame_clock(&self) -> Result<FrameClock, String> {
        FrameClock::new(&self.car, self.max_time)
    }

    pub fn pre_state(&self) -> Pre {
        self.pre
    }

    /// Goal metric of the bound (kernel metric code: 0 quarter-mile time, 1 half-mile time).
    pub fn goal_metric(&self) -> i32 {
        self.metric
    }
}

/// Canonicalise a level set into ascending distinct caps with suffix-max accelerations (the
/// arithmetic on (best, nxt) is unchanged, so results equal the reference loop).
#[inline(always)]
fn canon_levels(tmp: &mut [Level], out: &mut [Level; MAXG]) -> usize {
    // insertion sort in place: the same comparisons and moves as the reference's sort into a
    // separate array, so the same order
    let n = tmp.len();
    for i in 1..n {
        let x = tmp[i];
        let mut j = i;
        while j > 0 && tmp[j - 1].cap > x.cap {
            tmp[j] = tmp[j - 1];
            j -= 1;
        }
        tmp[j] = x;
    }
    let mut m = 0usize;
    for &t in tmp.iter() {
        if m > 0 && t.cap == out[m - 1].cap {
            if t.a > out[m - 1].a {
                out[m - 1].a = t.a;
            }
        } else {
            out[m] = t;
            m += 1;
        }
    }
    if m >= 2 {
        let mut k = m as isize - 2;
        while k >= 0 {
            let ku = k as usize;
            if out[ku + 1].a > out[ku].a {
                out[ku].a = out[ku + 1].a;
            }
            k -= 1;
        }
    }
    m
}

#[inline(always)]
fn direct_lb(ph: &[(f64, &[Level])], target: f64) -> f64 {
    let mut t = 0.0f64;
    let mut d = 0.0f64;
    let mut v = 0.0f64;
    let eps = 1e-12f64;
    for &(t_end, lv) in ph {
        let n = lv.len();
        let mut k = 0usize;
        while t < t_end {
            while k < n && !(lv[k].cap > v) {
                k += 1;
            }
            // reference: best = max a over cap > v (0 if none, only positive a count)
            let best = if k < n && lv[k].a > 0.0 { lv[k].a } else { 0.0 };
            let nxt = if best > eps && k < n {
                lv[k].cap
            } else {
                f64::INFINITY
            };
            if best <= eps || nxt == f64::INFINITY {
                if v <= eps {
                    if t_end == f64::INFINITY {
                        return f64::INFINITY;
                    }
                    t = t_end;
                    break;
                }
                let span = t_end - t;
                if span == f64::INFINITY || d + v * span >= target {
                    return t + (target - d) / v;
                }
                d += v * span;
                t = t_end;
                break;
            }
            let dt_v = (nxt - v) / best;
            let te = t_end - t;
            let dt = if te < dt_v { te } else { dt_v };
            let dx = v * dt + 0.5 * best * dt * dt;
            if d + dx >= target {
                let rem = target - d;
                let mut q = v * v + 2.0 * best * rem;
                if 0.0 > q {
                    q = 0.0;
                }
                return t + (q.sqrt() - v) / best;
            }
            d += dx;
            t += dt;
            v = if dt == dt_v { nxt } else { v + best * dt };
        }
    }
    t + (target - d) / (if v > eps { v } else { eps })
}

// ---------------------------------------------------------------------------------------------
// Part 2: NR-line certification

const Q_UP: f64 = 1.0 + 2e-6;
const Q_DN: f64 = 1.0 - 2e-6;
const V_RND: f64 = 1.0 + 1.5e-7;
const D_RND: f64 = 1.5e-7;
const TIME_SLACK: f64 = 2e-5;
const VC_UP: f64 = 1.0 + 2e-6;
const ORB_MAX: usize = 2048;

#[derive(Clone)]
struct FdRow {
    combined: [f32; MAX_GEARS + 1],
    first_gear_mph: f32,
    eff_mass: f32,
    k_drag: f32,
    rollbase: f32,
    tuned_mass: f32,
    k: [f64; MAX_GEARS + 1],
    vc: [f64; MAX_GEARS + 1],
    drag_lb: f64,
    inv_m_norm: f64,
    inv_m_norm_dn: f64,
    k_dn: [f64; MAX_GEARS + 1],
    vc_dn: [f64; MAX_GEARS + 1],
    cg_dn: [f64; MAX_GEARS + 1],
    cg_up: [f64; MAX_GEARS + 1],
    drag_up: f64,
    kef: [f64; MAX_GEARS + 1],
    kef_dn: [f64; MAX_GEARS + 1],
}

#[derive(Clone, Copy)]
struct TpRow {
    grip_n: f32,
    grip_nos: f32,
    roll_mult: f32,
    cap_n: f64,
    cap_nos: f64,
    cap_lo: f64,
}

#[derive(Clone, Copy)]
struct NrRow {
    nos_start: f32,
    nos_hp: f32,
    nitfac: f32,
    tmax_nos: f64,
}

#[derive(Clone, Copy, Default)]
struct NosIv {
    tmax_nos: f64,
    inv_m_nos: f64,
    inv_m_nos_dn: f64,
    nos_c_up: f64,
    nos_c_dn: f64,
    pool_start: f32,
}

/// Leaf-race checks of one chunk (2026-10-01aw): the cheap bound at the lane's exact state,
/// next check after 1 / 2 / 4 / LEAF_K_VFAR strides by the gap to the incumbent (aq schedule).
struct LeafCheck<'a> {
    ctx: &'a LineCtx,
    fi: usize,
    ti: usize,
    ivs: &'a [NosIv],
    due: Vec<i32>,
    drop_frame: Vec<i32>,
    inc: f64,
    stride: i32,
    reference: bool,
    calls: i64,
}

impl crate::sweep::LaneCheck for LeafCheck<'_> {
    fn next_due(&self, id: usize) -> i32 {
        self.due[id]
    }

    fn check(&mut self, id: usize, st: &State) -> Option<f64> {
        let c = self.ctx;
        self.calls += 1;
        let lb = c.cheap_lb_core(
            self.fi,
            self.ti,
            st,
            &self.ivs[id],
            self.inc,
            c.jn,
            c.arm_frame,
            c.g_last,
            &c.seg_b,
            &c.seg_g,
            &c.seg_tc,
        );
        if lb > self.inc {
            self.drop_frame[id] = st.frame_index;
            return Some(lb);
        }
        let gap = self.inc - lb;
        let k = if self.reference || gap.is_nan() {
            1
        } else if gap > LEAF_GAP_VFAR {
            LEAF_K_VFAR
        } else if gap > LEAF_GAP_FAR {
            4
        } else if gap > LEAF_GAP_MID {
            2
        } else {
            1
        };
        self.due[id] = st.frame_index + self.stride * k;
        None
    }

    fn defer(&mut self, id: usize, frame: i32) {
        self.due[id] = frame + self.stride;
    }
}

/// One rollout's loop state (2026-10-01aw): `LineCtx::roll_init` computes it from the exact
/// state, `LineCtx::roll_step` advances it one frame; `fantasy_lb` is init + steps (the same
/// arithmetic as the former single loop, golden-tested).
#[derive(Clone, Copy)]
struct Roll {
    fi: usize,
    ti: usize,
    t: TpRow,
    iv: NosIv,
    stop_above: f64,
    half: f64,
    rolling_lb: f64,
    dt_f: f64,
    cap_use: f64,
    inv_use: f64,
    fdt: f32,
    v150: f64,
    dstep: f64,
    dgrow: f64,
    inv_use_r: f64,
    kn: FastCoef,
    ku: FastCoef,
    rb: bool,
    rolling_up: f64,
    inv_heavy: f64,
    inv_light: f64,
    efric_up: f64,
    inv150: f64,
    tqn1: i32,
    fake_flag: bool,
    fake_spin_up: f64,
    fake_spin_dn: f64,
    gn: f64,
    gx: f64,
    gf_min: f64,
    gf_max: f64,
    hi_on: bool,
    spin_max: f64,
    env_period: i32,
    use_tail: bool,
    s0: State,
    v: f64,
    d: f64,
    j: i32,
    armed: bool,
    left: f32,
    v_lo: f64,
    rpm_lo: f64,
    rpm_hi: f64,
    ws_prev_zero: bool,
    ws_hi_prev: f64,
    gear_prev: i32,
    using_prev: bool,
    ntq_prev: bool,
    carry_rng: Option<(u64, u64, f64, f64)>,
    carry_nos: Option<(u64, f64)>,
}

#[derive(Clone, Copy)]
struct FastCoef {
    g: f64,
    c1lin: f64,
    c1sat: f64,
    a_mul_d: f64,
    a_mul_r: f64,
    a_sat: f64,
}

#[derive(Clone)]
struct Orbit {
    fi: i32,
    ti: i32,
    n: usize,
    v: Vec<f64>,
    p: Vec<f64>,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct LineStats {
    pub cheap_calls: i64,
    pub orbit_builds: i64,
    pub orbit_steps: i64,
    pub tail_hits: i64,
    pub tail_nan: i64,
    pub rollout_frames: i64,
    pub env_calls: i64,
    pub env_prunes: i64,
}

impl LineStats {
    fn add(&mut self, o: &LineStats) {
        self.cheap_calls += o.cheap_calls;
        self.orbit_builds += o.orbit_builds;
        self.orbit_steps += o.orbit_steps;
        self.tail_hits += o.tail_hits;
        self.tail_nan += o.tail_nan;
        self.rollout_frames += o.rollout_frames;
        self.env_calls += o.env_calls;
        self.env_prunes += o.env_prunes;
    }
}

/// Result of certifying one FD x TP line.
#[derive(Debug, Clone, Default)]
pub struct CertifyOut {
    /// (NR index, exact value) of every finished leaf
    pub rows: Vec<(i32, f64)>,
    pub frames: i64,
    pub leaf_sims: i64,
    pub lb_calls: i64,
    pub pruned_pre: i64,
    pub pruned_bb: i64,
    pub pruned_leaf: i64,
    pub finished: i64,
}

#[derive(Clone)]
pub struct LineCtx {
    pub car: Car,
    nfd: usize,
    ntp: usize,
    nnr: usize,
    fd: Vec<FdRow>,
    tp: Vec<TpRow>,
    nr: Vec<NrRow>,
    tmax_plain: f64,
    gmax: f64,
    pre: Pre,
    ctl: Controls,
    distance: f64,
    max_time: f64,
    roll_ramp_hi: f64,
    // physics-independent control schedule
    jn: i32,
    arm_frame: i32,
    a_ctrl: i32,
    g_last: usize,
    sg: Vec<u8>,
    stc: Vec<f64>,
    stimer: Vec<f32>,
    st_t: Vec<f64>,
    orb: Orbit,
    use_tail: bool,
    pub stats: LineStats,
    /// 2026-09-30ap: adaptive rollout-bound schedule, (evaluations, prunes) per B&B level
    /// (root, >= 50, 25..49, < 25 survivors); see `fantasy_worth`.
    fant_adapt: [(u32, u32); 4],
    /// 2026-09-30aq: the next line's pre-NOS state, precomputed in a lane batch (`certify_chunk`).
    pre_ready: Option<State>,
    /// 2026-09-30av: the running rollout only decides a prune (may stop early, see `fantasy_lb`).
    fant_abort: bool,
    /// rollouts without the envelope check (the AVX-512 lane path's setting; test reference)
    env_off: bool,
    nseg: usize,
    #[allow(dead_code)] // kept for field-for-field parity with the C LineCtx
    seg_a: Vec<i32>,
    seg_b: Vec<i32>,
    seg_g: Vec<u8>,
    seg_tc: Vec<f64>,
    nospin_enabled: bool,
    #[allow(dead_code)] // C LineCtx parity
    tq_curve_max: f64,
    rpm_bound: bool,
    tq_n: usize,
    sk: Vec<f64>,
    idle_d: f64,
    redline_d: f64,
    tq_scale: f64,
    overrev_acc: f64,
    #[allow(dead_code)] // C LineCtx parity
    gmin: f64,
    hp2tq_d: f64,
    tq_smx: Vec<f64>,
    tq_smn: Vec<f64>,
    gr_n: usize,
    gr_smx: Vec<f64>,
    grip_lo_d: f64,
    grip_span_d: f64,
    g0_up: f64,
    g0_dn: f64,
    mph_d: f64,
    rpm_hi_on: bool,
    metric: i32,
    target: f64,
}

fn sparse_max_min(v: &[f64], want_min: bool) -> (Vec<f64>, Option<Vec<f64>>) {
    let n = v.len();
    let mut lv = 1usize;
    while (1usize << lv) <= n {
        lv += 1;
    }
    let mut mx = vec![0.0f64; n * lv];
    let mut mn = if want_min {
        Some(vec![0.0f64; n * lv])
    } else {
        None
    };
    mx[..n].copy_from_slice(v);
    if let Some(m) = mn.as_mut() {
        m[..n].copy_from_slice(v);
    }
    for kx in 1..lv {
        let w = 1usize << (kx - 1);
        let mut i = 0usize;
        while i + (1usize << kx) <= n {
            let a = mx[(kx - 1) * n + i];
            let b = mx[(kx - 1) * n + i + w];
            mx[kx * n + i] = if a > b { a } else { b };
            if let Some(m) = mn.as_mut() {
                let a = m[(kx - 1) * n + i];
                let b = m[(kx - 1) * n + i + w];
                m[kx * n + i] = if a < b { a } else { b };
            }
            i += 1;
        }
    }
    (mx, mn)
}

impl LineCtx {
    /// LineCtx(engine scalars, torque, spin, grip, grip axis (lo, span, offset), fd rows, tp rows,
    /// nr rows, (tmax_plain, gmax), pre-race state, shift frames, nos frame, frame_count,
    /// distance, max_time)
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mut car: Car,
        gaxis: [f64; 3],
        fd_rows: &[Vec<f64>],
        tp_rows: &[Vec<f64>],
        nr_rows: &[Vec<f64>],
        fx: [f64; 2],
        pre: Pre,
        ctl: Controls,
        dist: f64,
        maxt: f64,
    ) -> Result<LineCtx, String> {
        car.grip_lo = gaxis[0] as f32;
        car.grip_span = gaxis[1] as f32;
        car.mult_after_launch_hold_offset = gaxis[2] as f32;
        let g = car.ngears as usize;
        let tmax_plain = fx[0] * Q_UP;
        let gmax = fx[1] * Q_UP;
        let gmin = match &car.grip {
            Some(gr) => {
                let mut gm = f64::INFINITY;
                for &x in gr.samples() {
                    if (x as f64) < gm {
                        gm = x as f64;
                    }
                }
                gm * Q_DN
            }
            None => 1.0 * Q_DN,
        };
        let base = (car.ft as f64) / (car.r as f64)
            * (car.tplm as f64)
            * (car.misfire as f64)
            * (car.limp as f64)
            * (car.dampening as f64);
        let mut fd = Vec::with_capacity(fd_rows.len());
        for v in fd_rows {
            if v.len() != g + 5 {
                return Err(format!("fd row: need {} values", g + 5));
            }
            let mut r = FdRow {
                combined: [0.0; MAX_GEARS + 1],
                first_gear_mph: v[g] as f32,
                eff_mass: v[g + 1] as f32,
                k_drag: v[g + 2] as f32,
                rollbase: v[g + 3] as f32,
                tuned_mass: v[g + 4] as f32,
                k: [0.0; MAX_GEARS + 1],
                vc: [0.0; MAX_GEARS + 1],
                drag_lb: 0.0,
                inv_m_norm: 0.0,
                inv_m_norm_dn: 0.0,
                k_dn: [0.0; MAX_GEARS + 1],
                vc_dn: [0.0; MAX_GEARS + 1],
                cg_dn: [0.0; MAX_GEARS + 1],
                cg_up: [0.0; MAX_GEARS + 1],
                drag_up: 0.0,
                kef: [0.0; MAX_GEARS + 1],
                kef_dn: [0.0; MAX_GEARS + 1],
            };
            for (c, &x) in r.combined[1..=g].iter_mut().zip(&v[..g]) {
                *c = x as f32;
            }
            r.k[0] = 0.0;
            r.vc[0] = f64::INFINITY;
            for gi in 1..=g {
                let cb = r.combined[gi] as f64;
                r.k[gi] = cb * base * Q_UP;
                r.vc[gi] = if cb > 0.0 {
                    ((car.redline as f64) * 2.0 * (car.r as f64) * (car.pi_f32 as f64)
                        / (60.0 * cb))
                        * VC_UP
                } else {
                    f64::INFINITY
                };
            }
            r.drag_lb = (r.k_drag as f64) * Q_DN;
            r.drag_up = (r.k_drag as f64) * Q_UP;
            r.k_dn[0] = 0.0;
            r.vc_dn[0] = f64::INFINITY;
            r.cg_dn[0] = 0.0;
            r.cg_up[0] = 0.0;
            r.kef[0] = 0.0;
            r.kef_dn[0] = 0.0;
            for gi in 1..=g {
                let cb = r.combined[gi] as f64;
                r.k_dn[gi] = cb * base * Q_DN;
                r.vc_dn[gi] = if cb > 0.0 {
                    ((car.redline as f64) * 2.0 * (car.r as f64) * (car.pi_f32 as f64)
                        / (60.0 * cb))
                        * (1.0 - 2e-6)
                } else {
                    f64::INFINITY
                };
                r.cg_dn[gi] =
                    cb * 60.0 / (2.0 * (car.r as f64) * (car.pi_f32 as f64)) * (1.0 - 1e-5);
                r.cg_up[gi] =
                    cb * 60.0 / (2.0 * (car.r as f64) * (car.pi_f32 as f64)) * (1.0 + 1e-5);
                r.kef[gi] =
                    cb * (car.ft as f64) / (car.r as f64) * (car.misfire as f64) * (1.0 + 1e-5);
                r.kef_dn[gi] =
                    cb * (car.ft as f64) / (car.r as f64) * (car.misfire as f64) * (1.0 - 1e-5);
            }
            r.inv_m_norm = (1.0 / (r.eff_mass as f64)) * Q_UP;
            r.inv_m_norm_dn = (1.0 / (r.eff_mass as f64)) * Q_DN;
            fd.push(r);
        }
        let mut tp = Vec::with_capacity(tp_rows.len());
        for v in tp_rows {
            if v.len() != 3 {
                return Err("tp row: need 3 values".into());
            }
            let grip_n = v[0] as f32;
            let grip_nos = v[1] as f32;
            let gfmin = if grip_n < grip_nos {
                grip_n as f64
            } else {
                grip_nos as f64
            };
            tp.push(TpRow {
                grip_n,
                grip_nos,
                roll_mult: v[2] as f32,
                cap_n: (grip_n as f64) * gmax * Q_UP,
                cap_nos: (grip_nos as f64) * gmax * Q_UP,
                cap_lo: if gmin > 0.0 && gfmin > 0.0 {
                    gfmin * gmin * Q_DN
                } else {
                    0.0
                },
            });
        }
        if nr_rows.len() > 256 {
            return Err("<=256 NR values supported".into());
        }
        let mut nr = Vec::with_capacity(nr_rows.len());
        for v in nr_rows {
            if v.len() != 4 {
                return Err("nr row: need 4 values".into());
            }
            let mut tmax_nos = v[3] * Q_UP;
            if tmax_nos < tmax_plain {
                tmax_nos = tmax_plain;
            }
            nr.push(NrRow {
                nos_start: v[0] as f32,
                nos_hp: v[1] as f32,
                nitfac: v[2] as f32,
                tmax_nos,
            });
        }
        let (metric, target) = if (dist as f32) == car.quarter {
            (0, car.quarter as f64)
        } else if (dist as f32) == car.half {
            (1, car.half as f64)
        } else {
            return Err("LineCtx supports quarter- and half-mile goals".into());
        };
        let tsamp = car.torque.samples().to_vec();
        let n = tsamp.len();
        let mut tq_curve_max = f64::NEG_INFINITY;
        for &x in &tsamp {
            if (x as f64) > tq_curve_max {
                tq_curve_max = x as f64;
            }
        }
        let tq_d: Vec<f64> = tsamp.iter().map(|&x| x as f64).collect();
        let (tq_smx, tq_smn) = sparse_max_min(&tq_d, true);
        let tq_smn = tq_smn.unwrap();
        let (gr_n, gr_smx) = match &car.grip {
            Some(gr) => {
                let gd: Vec<f64> = gr.samples().iter().map(|&x| x as f64).collect();
                (gd.len(), sparse_max_min(&gd, false).0)
            }
            None => (0, Vec::new()),
        };
        let g0 = match &car.grip {
            Some(gr) => kernel::curve_affine(gr, 0.0f32, car.grip_lo, car.grip_span) as f64,
            None => 1.0,
        };
        let overrev_acc = 0.5
            * (car.peak_hp as f64)
            * (car.misfire as f64)
            * (car.tplm as f64)
            * (car.limp as f64)
            * (car.dampening as f64)
            * Q_UP;
        let rpm_bound =
            car.idle > 1.0f32 && car.peak_hp >= 0.0f32 && car.force_span > 0.0f32 && n >= 2;
        // Monotonicity precondition of the fantasy map (see the C header).
        let mut roll_mult_max = 0.0f64;
        let mut inv_nos_max = 0.0f64;
        for r in &tp {
            if (r.roll_mult as f64) > roll_mult_max {
                roll_mult_max = r.roll_mult as f64;
            }
        }
        for r in &nr {
            if (r.nitfac as f64) > inv_nos_max {
                inv_nos_max = r.nitfac as f64;
            }
        }
        let _ = inv_nos_max;
        for f in &fd {
            let rolling_max = roll_mult_max * (f.rollbase as f64);
            let rprime = 2.0 * f.drag_lb * 250.0
                + rolling_max / (2.0 - 0.1)
                + (car.inv150 as f64) * (car.efric_max as f64);
            let mut mmin = f.eff_mass as f64;
            for r in &nr {
                let m = (f.tuned_mass * r.nitfac) as f64;
                if m < mmin {
                    mmin = m;
                }
            }
            if !(mmin > 0.0) || (car.dt as f64) * rprime * (1.0 / mmin) * Q_UP >= 0.5 {
                return Err("fantasy monotonicity precondition failed".into());
            }
        }
        // ---- control schedule (replays the kernel's control automaton) ----
        if !(maxt / car.dt_d < 1.0e9) {
            return Err("max_time too large".into());
        }
        let jn = (maxt / car.dt_d) as i32 + 4;
        let ju = jn as usize;
        let mut sg = vec![0u8; ju];
        let mut stc = vec![0.0f64; ju];
        let mut sk = vec![0.0f64; ju];
        let mut stimer = vec![0.0f32; ju + 1];
        let mut st_t = vec![0.0f64; ju + 1];
        let mut gear: i32 = 0;
        let mut launched = pre.launched;
        let mut sidx = 0usize;
        let mut clutch = 0.0f32;
        let mut clutch_delay = car.cd_first;
        let mut timer = 0.0f32;
        let mut t = 0.0f64;
        let mut arm_frame: i32 = -1;
        for fr in 0..jn {
            let fu = fr as usize;
            stimer[fu] = timer;
            st_t[fu] = t;
            let in_range = fr < ctl.frame_count;
            let mut throttle = if !in_range {
                0.0f32
            } else if gear <= 1 || clutch >= 1.0f32 {
                1.0f32
            } else {
                0.0f32
            };
            while sidx < ctl.nshifts && ctl.shifts[sidx] < fr {
                sidx += 1;
            }
            let up = (in_range && sidx < ctl.nshifts && ctl.shifts[sidx] == fr)
                || (in_range && gear < 1 && fr >= pre.launch_frame + (pre.launch_frame > 0) as i32);
            if in_range && ctl.nos_frame >= 0 && fr == ctl.nos_frame && timer >= car.nos_gate {
                arm_frame = fr;
            }
            if up && gear < car.ngears && (gear == 0 || clutch >= 1.0f32) {
                let old = gear;
                gear += 1;
                clutch = 0.0;
                clutch_delay = if old == 0 { car.cd_first } else { car.cd_other };
            }
            if gear != 0 && !launched {
                launched = true;
                throttle = 1.0;
            }
            {
                let mut k = clutch;
                if k <= 0.0f32 {
                    k = 0.0;
                } else if k > 1.0f32 {
                    k = 1.0;
                }
                sk[fu] = k as f64;
            }
            if gear != 0 && clutch < 1.0f32 {
                let step = car.dt / clutch_delay;
                let mut cl = clutch + step;
                cl = kernel::pymin(1.0f32, cl);
                cl = kernel::pymax(0.0f32, cl);
                if (cl + car.eps_clutch) >= 1.0f32 {
                    cl = 1.0;
                }
                clutch = cl;
            }
            sg[fu] = gear as u8;
            stc[fu] = (throttle as f64) * (clutch as f64);
            timer += car.dt;
            t += car.dt_d;
        }
        stimer[ju] = timer;
        st_t[ju] = t;
        // Only frames whose start time is below max_time can ever be simulated (see the C code).
        let mut fsim = 0usize;
        while fsim < ju && st_t[fsim] < maxt {
            fsim += 1;
        }
        let mut w = if (fsim as i64) < ctl.frame_count as i64 {
            fsim as i64
        } else {
            ctl.frame_count as i64
        };
        if w < 1 {
            w = 1;
        }
        let g_last = sg[(w - 1) as usize] as usize;
        let mut a_ctrl = 0i32;
        for fr in 0..(w as usize) {
            if sg[fr] as usize != g_last || stc[fr] != 1.0 {
                a_ctrl = fr as i32 + 1;
            }
        }
        // segments: maximal runs with equal gear and equal (tc > 0)
        let mut seg_a = Vec::new();
        let mut seg_b = Vec::new();
        let mut seg_g = Vec::new();
        let mut seg_tc: Vec<f64> = Vec::new();
        for fr in 0..ju {
            let drive = stc[fr] > 0.0;
            let ns = seg_a.len();
            if ns > 0 && seg_g[ns - 1] == sg[fr] && ((seg_tc[ns - 1] > 0.0) == drive) {
                seg_b[ns - 1] = fr as i32 + 1;
                if stc[fr] > seg_tc[ns - 1] {
                    seg_tc[ns - 1] = stc[fr];
                }
            } else {
                seg_a.push(fr as i32);
                seg_b.push(fr as i32 + 1);
                seg_g.push(sg[fr]);
                seg_tc.push(stc[fr]);
            }
        }
        let nseg = seg_a.len();
        let grip_lo_d = car.grip_lo as f64;
        let grip_span_d = car.grip_span as f64;
        let mph_d = car.mph as f64;
        let idle_d = car.idle as f64;
        let redline_d = car.redline as f64;
        let fspan_d = car.force_span as f64;
        let hp2tq_d = car.hp2tq as f64;
        Ok(LineCtx {
            nfd: fd.len(),
            ntp: tp.len(),
            nnr: nr.len(),
            fd,
            tp,
            nr,
            tmax_plain,
            gmax,
            pre,
            ctl,
            distance: dist,
            max_time: maxt,
            roll_ramp_hi: 2.0,
            jn,
            arm_frame,
            a_ctrl,
            g_last,
            sg,
            stc,
            stimer,
            st_t,
            orb: Orbit {
                fi: -1,
                ti: -1,
                n: 0,
                v: vec![0.0; ORB_MAX],
                p: vec![0.0; ORB_MAX],
            },
            use_tail: true,
            stats: LineStats::default(),
            fant_adapt: [(0, 0); 4],
            pre_ready: None,
            fant_abort: false,
            env_off: false,
            nseg,
            seg_a,
            seg_b,
            seg_g,
            seg_tc,
            nospin_enabled: true,
            tq_curve_max,
            rpm_bound,
            tq_n: n,
            sk,
            idle_d,
            redline_d,
            tq_scale: ((n as f64) - 1.0) / fspan_d,
            overrev_acc,
            gmin,
            hp2tq_d,
            tq_smx,
            tq_smn,
            gr_n,
            gr_smx,
            grip_lo_d,
            grip_span_d,
            g0_up: g0 * Q_UP,
            g0_dn: g0 * Q_DN,
            mph_d,
            rpm_hi_on: true,
            metric,
            target,
            car,
        })
    }

    pub fn dims(&self) -> (usize, usize, usize) {
        (self.nfd, self.nnr, self.ntp)
    }

    pub fn set_nospin(&mut self, on: bool) {
        // accepted for API compatibility; the Rust kernel always computes the exact engine force
        self.nospin_enabled = on;
    }

    pub fn set_rpm_bound(&mut self, on: bool) {
        let c = &self.car;
        self.rpm_bound = on
            && (c.idle > 1.0f32 && c.peak_hp >= 0.0f32 && c.force_span > 0.0f32 && self.tq_n >= 2);
    }

    pub fn set_tail(&mut self, on: bool) {
        self.use_tail = on;
    }

    pub fn set_rpm_hi(&mut self, on: bool) {
        self.rpm_hi_on = on;
    }

    pub fn take_stats(&mut self) -> (LineStats, i32, i32, usize) {
        let s = self.stats;
        self.stats = LineStats::default();
        (s, self.a_ctrl, self.arm_frame, self.nseg)
    }

    /// Exact tune of lattice point (fi, ni, ti).
    pub fn compose_tune(&self, fi: usize, ni: usize, ti: usize) -> Tune {
        let f = &self.fd[fi];
        let t = &self.tp[ti];
        let n = &self.nr[ni];
        Tune {
            combined: f.combined,
            first_gear_max_mph: f.first_gear_mph,
            mass_normal: f.eff_mass,
            k_drag: f.k_drag,
            rolling: t.roll_mult * f.rollbase,
            grip_n: t.grip_n,
            grip_nos: t.grip_nos,
            nos_start: n.nos_start,
            nos_hp: n.nos_hp,
            mass_nos: f.tuned_mass * n.nitfac,
        }
    }

    fn nos_interval(&self, fi: usize, nis: &[u8], a: usize, b: usize) -> NosIv {
        let mut tq = self.tmax_plain;
        let mut mmin = f64::INFINITY;
        let mut mmax = 0.0f64;
        let mut pmax = 0.0f32;
        let mut hpmin = f64::INFINITY;
        for &k in &nis[a..=b] {
            let n = &self.nr[k as usize];
            if n.tmax_nos > tq {
                tq = n.tmax_nos;
            }
            let m = self.fd[fi].tuned_mass * n.nitfac;
            if (m as f64) < mmin {
                mmin = m as f64;
            }
            if (m as f64) > mmax {
                mmax = m as f64;
            }
            if n.nos_start > pmax {
                pmax = n.nos_start;
            }
            if (n.nos_hp as f64) < hpmin {
                hpmin = n.nos_hp as f64;
            }
        }
        let mut hpmax = 0.0f64;
        for &k in &nis[a..=b] {
            let hp = self.nr[k as usize].nos_hp as f64;
            if hp > hpmax {
                hpmax = hp;
            }
        }
        NosIv {
            nos_c_up: hpmax * self.hp2tq_d * Q_UP,
            nos_c_dn: hpmin * self.hp2tq_d * (if hpmin >= 0.0 { Q_DN } else { Q_UP }),
            tmax_nos: tq,
            inv_m_nos: (1.0 / mmin) * Q_UP,
            inv_m_nos_dn: (1.0 / mmax) * Q_DN,
            pool_start: pmax,
        }
    }

    #[inline(always)]
    fn ms_rec(&self, s: &State) -> bool {
        if self.metric != 0 { s.hm_rec } else { s.qm_rec }
    }

    #[inline(always)]
    fn ms_time(&self, s: &State) -> f64 {
        (if self.metric != 0 {
            s.hm_time
        } else {
            s.qm_time
        }) as f64
    }

    #[inline(always)]
    fn resist_lb(&self, drag_k: f64, rolling_lb: f64, v: f64) -> f64 {
        let drag = drag_k * v * v;
        let mut rr = (v - 0.1) / (self.roll_ramp_hi - 0.1);
        if rr < 0.0 {
            rr = 0.0;
        } else if rr > 1.0 {
            rr = 1.0;
        }
        let mut ex = v * (self.car.inv150 as f64);
        if ex < 0.0 {
            ex = 0.0;
        }
        if ex > 1.0 {
            ex = 1.0;
        }
        drag + rolling_lb * rr + ex * (self.car.efric_max as f64) * Q_DN
    }

    /// One dominating fantasy frame.  Returns v_{j+1} upper.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn fstep(
        &self,
        f: &FdRow,
        rolling_lb: f64,
        cap: f64,
        inv_d: f64,
        inv_r: f64,
        mut d: f64,
        gear: usize,
        v: f64,
    ) -> f64 {
        let vc = f.vc[gear];
        let dt = self.car.dt as f64;
        let mut vn;
        if d > cap {
            d = cap;
        }
        if v <= vc {
            vn = v + dt * (d * inv_d - self.resist_lb(f.drag_lb, rolling_lb, v) * inv_r);
        } else {
            let a = vc + dt * (d * inv_d - self.resist_lb(f.drag_lb, rolling_lb, vc) * inv_r);
            let b = v - dt * self.resist_lb(f.drag_lb, rolling_lb, v) * inv_r;
            vn = if a > b { a } else { b };
        }
        if vn < 0.0 {
            vn = 0.0;
        }
        vn * V_RND
    }

    #[inline(always)]
    fn fast_coef(&self, f: &FdRow, inv_d: f64, inv_r: f64) -> FastCoef {
        let dt = self.car.dt as f64;
        let e = (self.car.efric_max as f64) * Q_DN;
        FastCoef {
            g: V_RND * dt * inv_r * f.drag_lb,
            c1lin: V_RND * (1.0 - dt * inv_r * (self.car.inv150 as f64) * e),
            c1sat: V_RND,
            a_mul_d: V_RND * dt * inv_d,
            a_mul_r: V_RND * dt * inv_r,
            a_sat: V_RND * dt * inv_r * e,
        }
    }

    #[inline(always)]
    fn orbit_extend<F: Fma>(&mut self, upto: usize) {
        let fi = self.orb.fi as usize;
        let ti = self.orb.ti as usize;
        let f = self.fd[fi].clone();
        let t = self.tp[ti];
        let rolling_lb = ((t.roll_mult * f.rollbase) as f64) * Q_DN;
        let mut d = self.tmax_plain * f.k[self.g_last];
        if d > t.cap_n {
            d = t.cap_n;
        }
        let dt_f = self.car.dt as f64;
        let vc = f.vc[self.g_last];
        let v150 = 1.0 / (self.car.inv150 as f64);
        let k = self.fast_coef(&f, f.inv_m_norm, f.inv_m_norm_dn);
        let a0 = k.a_mul_d * d - k.a_mul_r * rolling_lb;
        let upto = upto.min(ORB_MAX);
        let mut i = self.orb.n - 1;
        while i + 1 < upto {
            let v = self.orb.v[i];
            let mut vn;
            if v >= self.roll_ramp_hi && v <= vc {
                vn = if v <= v150 {
                    F::fma(v, F::fma(-k.g, v, k.c1lin), a0)
                } else {
                    F::fma(v, F::fma(-k.g, v, k.c1sat), a0 - k.a_sat)
                };
                if vn < 0.0 {
                    vn = 0.0;
                }
            } else {
                vn = self.fstep(
                    &f,
                    rolling_lb,
                    t.cap_n,
                    f.inv_m_norm,
                    f.inv_m_norm_dn,
                    d,
                    self.g_last,
                    v,
                );
            }
            self.orb.v[i + 1] = vn;
            self.orb.p[i + 1] = self.orb.p[i] + vn * dt_f * V_RND;
            i += 1;
        }
        self.stats.orbit_steps += ((i + 1) - self.orb.n) as i64;
        self.orb.n = i + 1;
    }

    #[inline(always)]
    fn orbit_build<F: Fma>(&mut self, fi: i32, ti: i32, v0: f64) {
        self.stats.orbit_builds += 1;
        self.orb.fi = fi;
        self.orb.ti = ti;
        self.orb.v[0] = v0;
        self.orb.p[0] = 0.0;
        self.orb.n = 1;
        self.orbit_extend::<F>(256);
    }

    #[inline(always)]
    fn tail_lb<F: Fma>(&mut self, fi: i32, ti: i32, j: i32, v: f64, d: f64) -> f64 {
        if self.orb.fi != fi || self.orb.ti != ti || self.orb.n == 0 || v < self.orb.v[0] {
            let mut v0 = v * 0.97 - 1.0;
            if v0 < 0.0 {
                v0 = 0.0;
            }
            self.orbit_build::<F>(fi, ti, v0);
        }
        while !(self.orb.v[self.orb.n - 1] >= v) && self.orb.n < ORB_MAX {
            let upto = self.orb.n * 2;
            self.orbit_extend::<F>(upto);
        }
        let mut lo = 0usize;
        let mut hi = self.orb.n - 1;
        if !(self.orb.v[hi] >= v) {
            return f64::NAN;
        }
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if self.orb.v[mid] >= v {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let k = lo;
        let half = self.target;
        let dist_after = |o: &Orbit, m: usize| -> f64 {
            (d + (o.p[k + m] - o.p[k]) + (m as f64) * 1e-9) * (1.0 + 2.0 * (m as f64) * D_RND)
        };
        while self.orb.n < ORB_MAX
            && (self.orb.n - 1 - k < 1 || !(dist_after(&self.orb, self.orb.n - 1 - k) > half))
        {
            let upto = self.orb.n * 2;
            self.orbit_extend::<F>(upto);
        }
        let mmax = self.orb.n - 1 - k;
        if mmax < 1 || !(dist_after(&self.orb, mmax) > half) {
            // orbit too short; if the race time limit is reached first the bound is +inf
            if (j as i64) + (mmax as i64) >= self.jn as i64 {
                return f64::INFINITY;
            }
            return f64::NAN;
        }
        let mut a = 1usize;
        let mut b = mmax;
        while a < b {
            let mid = (a + b) >> 1;
            if dist_after(&self.orb, mid) > half {
                b = mid;
            } else {
                a = mid + 1;
            }
        }
        let m = a;
        if (j as i64) + (m as i64) > self.jn as i64 {
            return f64::INFINITY;
        }
        let dprev = if m == 1 {
            d
        } else {
            dist_after(&self.orb, m - 1)
        };
        (self.stimer[(j as usize) + m - 1] as f64) + (half - dprev) / self.orb.v[k + m] - TIME_SLACK
    }

    #[inline(always)]
    fn tq_idx(&self, rpm: f64) -> i32 {
        // 2026-10-01aw: one multiply by (n - 1) / span instead of a division on the rollout's
        // loop-carried rpm chain.  The index can differ from the division form only when the
        // position lies within a few f64 ulps of a sample boundary.  Every caller brackets it with
        // one sample of margin (i0 = idx - 1, i1 = idx + 2) for the kernel's own f32 index, whose
        // rounding error (~1e-7 relative) is itself far below one sample; near a boundary k both
        // indices lie in {k - 1, k}, which the margin covers either way.
        let mut x = (rpm - self.idle_d) * self.tq_scale;
        let top = (self.tq_n - 1) as f64;
        if x < 0.0 {
            x = 0.0;
        } else if x > top {
            x = top;
        }
        x as i32
    }

    /// max / min of torque samples over [lo, hi] (indices clamped), O(1) sparse table
    #[inline(always)]
    fn tq_range(&self, mut lo: i32, mut hi: i32) -> (f64, f64) {
        let n = self.tq_n as i32;
        if lo < 0 {
            lo = 0;
        }
        if hi > n - 1 {
            hi = n - 1;
        }
        if hi < lo {
            hi = lo;
        }
        let (lo, hi, nu) = (lo as usize, hi as usize, n as usize);
        let k = ilog2i(hi - lo + 1);
        let a = self.tq_smx[k * nu + lo];
        let b = self.tq_smx[k * nu + hi + 1 - (1usize << k)];
        let mx = if a > b { a } else { b };
        let a = self.tq_smn[k * nu + lo];
        let b = self.tq_smn[k * nu + hi + 1 - (1usize << k)];
        let mn = if a < b { a } else { b };
        (mx, mn)
    }

    /// Upper grip-curve value over a proven wheelspin interval.
    #[inline(always)]
    fn grip_range_max(&self, ws_lo: f64, ws_hi: f64) -> f64 {
        if self.car.grip.is_none() {
            return 1.0 * Q_UP;
        }
        if self.gr_n < 2 || self.grip_span_d == 0.0 {
            let x = if !self.gr_smx.is_empty() {
                self.gr_smx[0]
            } else {
                1.0
            };
            return (if x >= 0.0 { x * Q_UP } else { x * Q_DN }) + 1e-7;
        }
        let mut u0 = (ws_lo - self.grip_lo_d) / self.grip_span_d;
        let mut u1 = (ws_hi - self.grip_lo_d) / self.grip_span_d;
        if u1 < u0 {
            std::mem::swap(&mut u0, &mut u1);
        }
        if u0 < 0.0 {
            u0 = 0.0;
        }
        if u0 > 1.0 {
            u0 = 1.0;
        }
        if u1 < 0.0 {
            u1 = 0.0;
        }
        if u1 > 1.0 {
            u1 = 1.0;
        }
        let gn1 = (self.gr_n - 1) as f64;
        let mut lo = (u0 * gn1) as i32 - 2;
        let mut hi = (u1 * gn1) as i32 + 3;
        if lo < 0 {
            lo = 0;
        }
        if hi > self.gr_n as i32 - 1 {
            hi = self.gr_n as i32 - 1;
        }
        if hi < lo {
            hi = lo;
        }
        let (lo, hi) = (lo as usize, hi as usize);
        let k = ilog2i(hi - lo + 1);
        let n = self.gr_n;
        let a = self.gr_smx[k * n + lo];
        let b = self.gr_smx[k * n + hi + 1 - (1usize << k)];
        let x = if a > b { a } else { b };
        (if x >= 0.0 { x * Q_UP } else { x * Q_DN }) + 1e-7
    }

    /// Whether the rollout bound prunes (bound > `inc`) at B&B `level`, evaluating it only where it
    /// has been paying off (2026-09-30ap).  A rollout costs about as much as a race; at a level
    /// whose bounds rarely prune (it depends on the car: e.g. ~4 % at the root for the Exige, ~45 %
    /// for the Mini) it is skipped and the children / leaves are bounded instead.  Each level is
    /// always evaluated for its first calls and then on every 8th call to keep its prune rate
    /// current.  Soundness is unchanged: only valid lower bounds prune, and only above `inc`, so
    /// every row that can beat the incumbent is still simulated exactly; the schedule changes the
    /// work only.  The reference schedule (tests) evaluates every bound.
    /// Whether the adaptive schedule evaluates a rollout at `level` now; a skipped call advances
    /// the level's resampling clock (the gate of `fantasy_try`, 2026-10-01aw split out for the
    /// breadth-first certificate).
    #[inline(always)]
    fn fant_gate(&mut self, level: usize) -> bool {
        let (n, p) = self.fant_adapt[level];
        let reference = CERT_REFERENCE_SCHEDULE.load(Ordering::Relaxed);
        if !reference
            && n >= FANT_WARMUP
            && n % FANT_RESAMPLE != 0
            && (p as u64) * 100 < (n as u64) * FANT_MIN_PRUNE_PCT
        {
            self.fant_adapt[level].0 = n + 1;
            return false;
        }
        true
    }

    /// Record an evaluated rollout's outcome at `level`.
    #[inline(always)]
    fn fant_record(&mut self, level: usize, pruned: bool) {
        let (n, p) = self.fant_adapt[level];
        self.fant_adapt[level] = (n + 1, p + u32::from(pruned));
    }

    #[inline(always)]
    fn fantasy_try<F: Fma>(
        &mut self,
        level: usize,
        fi: usize,
        ti: usize,
        s0: &State,
        iv: &NosIv,
        inc: f64,
    ) -> bool {
        let (n, p) = self.fant_adapt[level];
        let reference = CERT_REFERENCE_SCHEDULE.load(Ordering::Relaxed);
        if !reference
            && n >= FANT_WARMUP
            && n % FANT_RESAMPLE != 0
            && (p as u64) * 100 < (n as u64) * FANT_MIN_PRUNE_PCT
        {
            self.fant_adapt[level].0 = n + 1; // skipped calls advance the resampling clock
            return false;
        }
        self.fant_abort = !reference && fant_abort_margin().is_finite();
        let pruned = self.fantasy_lb::<F>(fi, ti, s0, iv, inc) > inc;
        self.fant_abort = false;
        self.fant_adapt[level] = (n + 1, p + u32::from(pruned));
        pruned
    }

    /// Strong per-frame fantasy lower bound from exact state `s0` (see the C header).
    /// 2026-09-30ap: always inlined, so the FMA / SSE4.1 entry points compile its fused
    /// multiply-adds and roundings to instructions instead of library calls (same results).
    #[inline(always)]
    fn fantasy_lb<F: Fma>(
        &mut self,
        fi: usize,
        ti: usize,
        s0: &State,
        iv: &NosIv,
        stop_above: f64,
    ) -> f64 {
        let mut r = match self.roll_init(fi, ti, s0, iv, stop_above, self.use_tail) {
            Ok(r) => r,
            Err(v) => return v,
        };
        loop {
            if let Some(v) = self.roll_step::<F>(&mut r) {
                return v;
            }
        }
    }

    /// Rollout state at exact state `s0` (2026-10-01aw), or the bound itself when `s0` has
    /// already recorded the goal.
    #[inline(always)]
    #[allow(clippy::too_many_arguments, unused_mut)]
    fn roll_init(
        &self,
        fi: usize,
        ti: usize,
        s0: &State,
        iv: &NosIv,
        stop_above: f64,
        use_tail: bool,
    ) -> Result<Roll, f64> {
        let f = &self.fd[fi];
        let t = self.tp[ti];
        if self.ms_rec(s0) {
            return Err(self.ms_time(s0) - TIME_SLACK);
        }
        if !bound_applies(s0) {
            return Err(f64::NEG_INFINITY);
        }
        let mut v = s0.v as f64;
        let mut d = s0.dist as f64;
        let mut j = s0.frame_index;
        let mut armed = s0.nitrous_armed;
        let will_arm = !armed && self.arm_frame >= j;
        let mut left: f32 = if armed {
            s0.nitrous_left
        } else if will_arm {
            iv.pool_start
        } else {
            0.0
        };
        let half = self.target;
        let rolling_lb = ((t.roll_mult * f.rollbase) as f64) * Q_DN;
        let dt_f = self.car.dt as f64;
        let cap_use = if t.cap_nos > t.cap_n {
            t.cap_nos
        } else {
            t.cap_n
        };
        let inv_use = if iv.inv_m_nos > f.inv_m_norm {
            iv.inv_m_nos
        } else {
            f.inv_m_norm
        };
        let fdt = self.car.dt;
        let v150 = 1.0 / (self.car.inv150 as f64);
        let dstep = dt_f * V_RND;
        let dgrow = 1.0 + D_RND;
        // using frames: the real car may carry any NOS mass of the interval or the normal mass
        let inv_use_r = if iv.inv_m_nos_dn < f.inv_m_norm_dn {
            iv.inv_m_nos_dn
        } else {
            f.inv_m_norm_dn
        };
        let kn = self.fast_coef(f, f.inv_m_norm, f.inv_m_norm_dn);
        let ku = self.fast_coef(f, inv_use, inv_use_r);
        let rb = self.rpm_bound && s0.has_launched && s0.gear >= 1;
        let mut v_lo = (s0.v as f64) * (1.0 - 1e-7) - 1e-7;
        if v_lo < 0.0 {
            v_lo = 0.0;
        }
        let mut rpm_lo = (s0.rpm as f64) * (1.0 - 1e-6);
        let rolling_up = ((t.roll_mult * f.rollbase) as f64) * Q_UP;
        let inv_heavy = if f.inv_m_norm_dn < iv.inv_m_nos_dn {
            f.inv_m_norm_dn
        } else {
            iv.inv_m_nos_dn
        };
        let inv_light = inv_use;
        let efric_up = (self.car.efric_max as f64) * Q_UP;
        let inv150 = self.car.inv150 as f64;
        let tqn1 = self.tq_n as i32 - 1;
        let mut rpm_hi = (s0.rpm as f64) * (1.0 + 1e-6) + 1e-3;
        let mut ws_prev_zero = s0.wheelspin == 0.0f32;
        let mut ws_hi_prev = (s0.wheelspin as f64) * (1.0 + 2e-6) + 1e-5;
        if ws_hi_prev < 0.0 {
            ws_hi_prev = 0.0;
        }
        if ws_hi_prev > self.car.spin_max as f64 {
            ws_hi_prev = self.car.spin_max as f64;
        }
        let mut gear_prev = s0.gear;
        let mut using_prev = s0.nitrous_using;
        let mut ntq_prev = s0.nitrous_using && s0.nitrous_left > 0.0f32;
        let fake_flag = s0.fake_graph_on && self.car.has_spin();
        // The fake-graph addition depends only on the fixed launch rpm; bound it once.
        let mut fake_spin_up = 0.0f64;
        let mut fake_spin_dn = 0.0f64;
        if fake_flag {
            if self.car.spin_span != 0.0f32 {
                let fu = (s0.engine_launch_rpm - self.car.spin_min) / self.car.spin_span;
                let fs = curve_u(self.car.spin.as_ref().unwrap(), fu);
                if fs > 0.0f32 {
                    fake_spin_up = (fs as f64) * (1.0 + 2e-6) + 1e-5;
                } else if fs < 0.0f32 {
                    fake_spin_dn = (fs as f64) * (1.0 + 2e-6) - 1e-5;
                }
            } else {
                fake_spin_up = self.car.spin_max as f64;
            }
        }
        let gn = t.grip_n as f64;
        let gx = t.grip_nos as f64;
        let gf_min = if gn < gx { gn } else { gx };
        let gf_max = if gn > gx { gn } else { gx };
        let hi_on = self.rpm_hi_on;
        let spin_max = self.car.spin_max as f64;
        let mut carry_rng: Option<(u64, u64, f64, f64)> = None;
        let mut carry_nos: Option<(u64, f64)> = None;
        let env_period = if self.fant_abort && !self.env_off {
            fant_env_period()
        } else {
            0
        };
        let s0 = *s0;
        let iv = *iv;
        Ok(Roll {
            fi,
            ti,
            t,
            iv,
            stop_above,
            half,
            rolling_lb,
            dt_f,
            cap_use,
            inv_use,
            fdt,
            v150,
            dstep,
            dgrow,
            inv_use_r,
            kn,
            ku,
            rb,
            rolling_up,
            inv_heavy,
            inv_light,
            efric_up,
            inv150,
            tqn1,
            fake_flag,
            fake_spin_up,
            fake_spin_dn,
            gn,
            gx,
            gf_min,
            gf_max,
            hi_on,
            spin_max,
            env_period,
            use_tail,
            s0,
            v,
            d,
            j,
            armed,
            left,
            v_lo,
            rpm_lo,
            rpm_hi,
            ws_prev_zero,
            ws_hi_prev,
            gear_prev,
            using_prev,
            ntq_prev,
            carry_rng,
            carry_nos,
        })
    }

    /// One rollout frame (2026-10-01aw): the loop body of the original `fantasy_lb`; `Some` ends
    /// the rollout with its bound.
    #[inline(always)]
    fn roll_step<F: Fma>(&mut self, r: &mut Roll) -> Option<f64> {
        let fi = r.fi;
        let ti = r.ti;
        let t = r.t;
        let iv = r.iv;
        let stop_above = r.stop_above;
        let half = r.half;
        let rolling_lb = r.rolling_lb;
        let dt_f = r.dt_f;
        let cap_use = r.cap_use;
        let inv_use = r.inv_use;
        let fdt = r.fdt;
        let v150 = r.v150;
        let dstep = r.dstep;
        let dgrow = r.dgrow;
        let inv_use_r = r.inv_use_r;
        let kn = r.kn;
        let ku = r.ku;
        let rb = r.rb;
        let rolling_up = r.rolling_up;
        let inv_heavy = r.inv_heavy;
        let inv_light = r.inv_light;
        let efric_up = r.efric_up;
        let inv150 = r.inv150;
        let tqn1 = r.tqn1;
        let fake_flag = r.fake_flag;
        let fake_spin_up = r.fake_spin_up;
        let fake_spin_dn = r.fake_spin_dn;
        let gn = r.gn;
        let gx = r.gx;
        let gf_min = r.gf_min;
        let gf_max = r.gf_max;
        let hi_on = r.hi_on;
        let spin_max = r.spin_max;
        let env_period = r.env_period;
        let use_tail = r.use_tail;
        let mut v = r.v;
        let mut d = r.d;
        let mut j = r.j;
        let mut armed = r.armed;
        let mut left = r.left;
        let mut v_lo = r.v_lo;
        let mut rpm_lo = r.rpm_lo;
        let mut rpm_hi = r.rpm_hi;
        let mut ws_prev_zero = r.ws_prev_zero;
        let mut ws_hi_prev = r.ws_hi_prev;
        let mut gear_prev = r.gear_prev;
        let mut using_prev = r.using_prev;
        let mut ntq_prev = r.ntq_prev;
        let mut carry_rng = r.carry_rng;
        let mut carry_nos = r.carry_nos;
        if !(j < self.jn && self.st_t[j as usize] < self.max_time) {
            return Some(f64::INFINITY);
        }
        {
            if use_tail && j >= self.a_ctrl && !(left > 0.0f32) {
                let lb = self.tail_lb::<F>(fi as i32, ti as i32, j, v, d);
                if !lb.is_nan() {
                    self.stats.tail_hits += 1;
                    return Some(lb);
                }
                self.stats.tail_nan += 1;
            }
            let f = &self.fd[fi];
            let ju = j as usize;
            let mut using = false;
            if left > 0.0f32 {
                if armed {
                    left -= fdt;
                    using = true;
                } else if j == self.arm_frame {
                    armed = true;
                    left -= fdt;
                    using = true;
                }
            }
            let ntq = using && left > 0.0f32;
            let gear = self.sg[ju] as usize;
            let tc = self.stc[ju];
            let mut tq = if ntq { iv.tmax_nos } else { self.tmax_plain };
            let mut cap = if using { cap_use } else { t.cap_n };
            if rb && gear >= 1 {
                let k = self.sk[ju];
                let shift_now = gear as i32 != gear_prev;
                let rlo_old = rpm_lo;
                let rhi_old = rpm_hi;
                let vlo_start = v_lo;
                // 2026-09-30aq: the previous frame computed this exact range from the same rpm
                // bounds (bit-equal inputs, same index formula; tq_range clamps like i0's clamp),
                // so it is carried instead of recomputed.
                let (omx, omn) = match carry_rng {
                    Some((a, b, mx, mn)) if a == rlo_old.to_bits() && b == rhi_old.to_bits() => {
                        (mx, mn)
                    }
                    _ => {
                        let ilo_old = self.tq_idx(rlo_old) - 1;
                        let ihi_old = if rhi_old.is_finite() {
                            self.tq_idx(rhi_old) + 2
                        } else {
                            tqn1
                        };
                        self.tq_range(ilo_old, ihi_old)
                    }
                };
                // iv.nos_c_up / rlo_old, carried from the previous frame when it divided by the same rpm
                let nos_old = |carry: Option<(u64, f64)>| match carry {
                    Some((b, q)) if b == rlo_old.to_bits() => q,
                    _ => iv.nos_c_up / rlo_old,
                };
                // wheelspin seen by this frame's rpm update
                let ws_rpm_zero;
                let ws_rpm_hi;
                if shift_now {
                    let efs = (omx * Q_UP + (if ntq_prev { nos_old(carry_nos) } else { 0.0 }))
                        * f.kef[gear];
                    let gfl = if using_prev { gf_min } else { gn };
                    ws_rpm_zero = gfl > 0.0 && efs * (1.0 + 1e-5) <= gfl * (1.0 - 1e-5);
                    if ws_rpm_zero {
                        ws_rpm_hi = 0.0;
                    } else {
                        let mut gp = f64::INFINITY;
                        if gn > 0.0 {
                            gp = gn;
                        }
                        if using_prev && gx > 0.0 && gx < gp {
                            gp = gx;
                        }
                        let mut wh = 0.0f64;
                        if gp.is_finite() && efs > 0.0 {
                            wh = (efs / (gp * Q_DN)) * Q_UP - 1.0;
                            if wh < 0.0 {
                                wh = 0.0;
                            }
                            wh = wh * (1.0 + 2e-6) + 1e-5;
                        }
                        ws_rpm_hi = if wh < spin_max { wh } else { spin_max };
                    }
                } else {
                    ws_rpm_zero = ws_prev_zero;
                    ws_rpm_hi = ws_hi_prev;
                }
                let mut r = rpm_lo + k * (v_lo * f.cg_dn[gear] - rpm_lo) * 0.5;
                if r > self.redline_d {
                    r = self.redline_d;
                }
                if r < self.idle_d {
                    r = self.idle_d;
                }
                rpm_lo = r * (1.0 - 1e-6);
                if hi_on {
                    let mut rh = rhi_old + k * (v * f.cg_up[gear] - rhi_old) * 0.5;
                    if rh > self.redline_d {
                        rh = self.redline_d;
                    }
                    if rh < self.idle_d {
                        rh = self.idle_d;
                    }
                    rh = rh * (1.0 + 1e-6) + 1e-3;
                    if !ws_rpm_zero {
                        let rs = (rhi_old + ws_rpm_hi + 1.0) * (1.0 + 2e-6) + 1e-3;
                        if rs > rh {
                            rh = rs;
                        }
                    }
                    rpm_hi = rh;
                } else {
                    rpm_hi = f64::INFINITY;
                }
                let mut i0 = self.tq_idx(rpm_lo) - 1;
                if i0 < 0 {
                    i0 = 0;
                }
                let i1 = if rpm_hi.is_finite() {
                    self.tq_idx(rpm_hi) + 2
                } else {
                    tqn1
                };
                let (pmx, pmn) = self.tq_range(i0, i1);
                carry_rng = Some((rpm_lo.to_bits(), rpm_hi.to_bits(), pmx, pmn));
                let mut thi = pmx * Q_UP;
                let ef_nos = if ntq { nos_old(carry_nos) } else { 0.0 };
                if ntq {
                    let q = iv.nos_c_up / rpm_lo;
                    carry_nos = Some((rpm_lo.to_bits(), q));
                    thi += q;
                }
                if thi < tq {
                    tq = thi;
                }
                // this frame's final wheelspin (engine force uses the OLD rpm and this frame's NOS)
                let thr_hi = if !shift_now && gear >= 2 && k < 1.0 {
                    0.0
                } else {
                    1.0
                };
                let ef_hi = (omx * Q_UP + ef_nos) * f.kef[gear] * thr_hi;
                let gf_lo = if using { gf_min } else { gn };
                let fake = fake_flag
                    && (gear == 1
                        || vlo_start * self.mph_d * (1.0 - 1e-6) < f.first_gear_mph as f64);
                let ws_final_zero =
                    hi_on && !fake && gf_lo > 0.0 && ef_hi * (1.0 + 1e-5) <= gf_lo * (1.0 - 1e-5);
                let mut ws_final_hi = 0.0f64;
                let mut ws_final_lo = 0.0f64;
                if !ws_final_zero {
                    let mut gp = f64::INFINITY;
                    if gn > 0.0 {
                        gp = gn;
                    }
                    if using && gx > 0.0 && gx < gp {
                        gp = gx;
                    }
                    if gp.is_finite() && ef_hi > 0.0 {
                        ws_final_hi = (ef_hi / (gp * Q_DN)) * Q_UP - 1.0;
                        if ws_final_hi < 0.0 {
                            ws_final_hi = 0.0;
                        }
                    }
                    if fake {
                        ws_final_hi += fake_spin_up;
                    }
                    if ws_final_hi < 0.0 {
                        ws_final_hi = 0.0;
                    }
                    ws_final_hi = ws_final_hi * (1.0 + 2e-6) + 1e-5;
                    if ws_final_hi > spin_max {
                        ws_final_hi = spin_max;
                    }
                    if gear == 1 && v <= f.vc_dn[gear] && thr_hi > 0.0 {
                        let all_grip_pos = (gn > 0.0) && (!using || gx > 0.0);
                        let gf_hi_ws = if using { gf_max } else { gn };
                        let tlo_ws = omn * Q_DN;
                        if all_grip_pos && gf_hi_ws > 0.0 && tlo_ws > 0.0 {
                            let ef_lo = tlo_ws * f.kef_dn[gear] * thr_hi;
                            ws_final_lo = (ef_lo / (gf_hi_ws * Q_UP)) * Q_DN - 1.0;
                            if fake {
                                ws_final_lo += fake_spin_dn; // fake may be absent: only keep negative part
                            }
                            if ws_final_lo < 0.0 {
                                ws_final_lo = 0.0;
                            }
                            ws_final_lo = ws_final_lo * (1.0 - 3e-6) - 1e-5;
                            if ws_final_lo < 0.0 {
                                ws_final_lo = 0.0;
                            }
                            if ws_final_lo > spin_max {
                                ws_final_lo = spin_max;
                            }
                        }
                    }
                }
                let mut cap_lo_f = t.cap_lo;
                if ws_final_zero {
                    let c_hi = (if using { gf_max } else { gn }) * self.g0_up * Q_UP;
                    if c_hi < cap {
                        cap = c_hi;
                    }
                    cap_lo_f = gf_lo * self.g0_dn * Q_DN;
                } else if hi_on && ws_final_lo > 0.0 && ws_final_hi >= ws_final_lo {
                    let gu = self.grip_range_max(ws_final_lo, ws_final_hi);
                    let c_hi = (if using { gf_max } else { gn }) * Q_UP * gu;
                    if c_hi < cap {
                        cap = c_hi;
                    }
                }
                ws_prev_zero = ws_final_zero;
                ws_hi_prev = ws_final_hi;
                // pessimistic speed step (uses the frame-start upper speed v)
                let mut ex = v * inv150;
                if ex < 0.0 {
                    ex = 0.0;
                } else if ex > 1.0 {
                    ex = 1.0;
                }
                let rup = f.drag_up * v * v + rolling_up + ex * efric_up;
                let a_lo;
                let nos_low = |iv: &NosIv, rpm_lo: f64, rpm_hi: f64| -> f64 {
                    if iv.nos_c_dn >= 0.0 {
                        if rpm_hi.is_finite() && rpm_hi > 1.0 {
                            (iv.nos_c_dn / rpm_hi) * Q_DN
                        } else {
                            0.0
                        }
                    } else if rpm_lo > 1.0 {
                        (iv.nos_c_dn / rpm_lo) * Q_UP
                    } else {
                        iv.nos_c_dn
                    }
                };
                if v <= f.vc_dn[gear] {
                    let mut tlo = pmn;
                    if ntq {
                        tlo += nos_low(&iv, rpm_lo, rpm_hi);
                    }
                    let mut dlo = if tlo >= 0.0 {
                        tlo * Q_DN * f.k_dn[gear] * tc
                    } else {
                        tlo * Q_UP * f.k[gear] * tc
                    };
                    if dlo > cap_lo_f {
                        dlo = cap_lo_f;
                    }
                    let net = dlo - rup;
                    a_lo = net * (if net >= 0.0 { inv_heavy } else { inv_light });
                } else {
                    // over-rev is possible: braking bounded by frac_max
                    let over_max = v * f.cg_up[gear] - self.redline_d;
                    let mut fm = (over_max - 50.0) / 500.0;
                    fm = if fm < 0.0 {
                        0.0
                    } else if fm > 1.0 {
                        1.0
                    } else {
                        fm
                    };
                    fm = if fm > 0.0 { fm * Q_UP + 1e-7 } else { 0.0 };
                    let mut tlo = pmn;
                    if ntq {
                        tlo += nos_low(&iv, rpm_lo, rpm_hi);
                    }
                    let mut dlo = if tlo >= 0.0 {
                        tlo * Q_DN * f.k_dn[gear] * tc
                    } else {
                        tlo * Q_UP * f.k[gear] * tc
                    };
                    if dlo > cap_lo_f {
                        dlo = cap_lo_f;
                    }
                    if dlo >= 0.0 && fm == 0.0 {
                        // worst case: zero drive (over-rev, frac 0)
                        a_lo = -rup * inv_light;
                    } else {
                        let a_norm = (dlo - rup)
                            * (if (dlo - rup) >= 0.0 {
                                inv_heavy
                            } else {
                                inv_light
                            });
                        let a_over = -fm * self.overrev_acc - rup * inv_light;
                        a_lo = if a_norm < a_over { a_norm } else { a_over };
                    }
                }
                v_lo += dt_f * a_lo;
                if v_lo < 0.0 {
                    v_lo = 0.0;
                }
                v_lo = v_lo * (1.0 - 3e-7) - 1e-7;
                if v_lo < 0.0 {
                    v_lo = 0.0;
                }
            }
            gear_prev = gear as i32;
            using_prev = using;
            ntq_prev = ntq;
            let mut dd = tq * f.k[gear] * tc;
            if dd > cap {
                dd = cap;
            }
            let vc = f.vc[gear];
            let mut vn;
            if v >= self.roll_ramp_hi && v <= vc {
                let k = if using { &ku } else { &kn };
                let a0 = k.a_mul_d * dd - k.a_mul_r * rolling_lb;
                vn = if v <= v150 {
                    F::fma(v, F::fma(-k.g, v, k.c1lin), a0)
                } else {
                    F::fma(v, F::fma(-k.g, v, k.c1sat), a0 - k.a_sat)
                };
                if vn < 0.0 {
                    vn = 0.0;
                }
            } else {
                vn = self.fstep(
                    f,
                    rolling_lb,
                    cap,
                    if using { inv_use } else { f.inv_m_norm },
                    if using { inv_use_r } else { f.inv_m_norm_dn },
                    dd,
                    gear,
                    v,
                );
            }
            let dn = F::fma(vn, dstep, d * dgrow) + 1e-9;
            let timer_prev = self.stimer[ju] as f64;
            self.stats.rollout_frames += 1;
            j += 1;
            if dn > half && vn > 0.0 {
                return Some(timer_prev + (half - d) / vn - TIME_SLACK);
            }
            if timer_prev - TIME_SLACK > stop_above {
                return Some(timer_prev - TIME_SLACK);
            }
            // 2026-09-30av: a rollout asked only whether it prunes (`fant_abort`) stops once
            // finishing at the current envelope speed would still beat the incumbent by a margin:
            // it reports -inf (always a valid lower bound, never a prune).  If the envelope later
            // slowed this only loses a prune; it never prunes anything.
            if self.fant_abort
                && (j & 7) == 0
                && vn > 0.0
                && timer_prev + (half - dn) / vn < stop_above - fant_abort_margin()
            {
                return Some(f64::NEG_INFINITY);
            }
            // 2026-10-01aw: a prune-only rollout also asks, every `env_period` frames, whether the
            // cheap schedule bound started from its current envelope (upper speed vn, upper
            // distance dn, the envelope's NOS pool) already exceeds the incumbent.  That bound is
            // valid from any state the envelope dominates: the cheap bound restarts every schedule
            // segment from its own envelope values and only uses that the real speed and distance
            // are at most them, the real NOS pool at most the envelope's (a longer boost window only
            // weakens it) and the frame clock is shared.  Its value is then a valid lower bound.
            if env_period > 0 && j % env_period == 0 && vn > 0.0 {
                let lb =
                    self.envelope_cheap_lb(fi, ti, &r.s0, vn, dn, j, armed, left, &iv, stop_above);
                if lb > stop_above {
                    self.stats.env_prunes += 1;
                    return Some(lb);
                }
            }
            v = vn;
            d = dn;
        }
        r.v = v;
        r.d = d;
        r.j = j;
        r.armed = armed;
        r.left = left;
        r.v_lo = v_lo;
        r.rpm_lo = rpm_lo;
        r.rpm_hi = rpm_hi;
        r.ws_prev_zero = ws_prev_zero;
        r.ws_hi_prev = ws_hi_prev;
        r.gear_prev = gear_prev;
        r.using_prev = using_prev;
        r.ntq_prev = ntq_prev;
        r.carry_rng = carry_rng;
        r.carry_nos = carry_nos;
        None
    }

    /// Cheap bound from a rollout envelope at frame `j` (2026-10-01aw): speed and distance rounded
    /// up to the state's f32 fields (a larger start only weakens the bound), the envelope's NOS
    /// arm status and pool.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn envelope_cheap_lb(
        &mut self,
        fi: usize,
        ti: usize,
        s0: &State,
        v: f64,
        d: f64,
        j: i32,
        armed: bool,
        left: f32,
        iv: &NosIv,
        stop_above: f64,
    ) -> f64 {
        fn up32(x: f64) -> f32 {
            let y = x as f32;
            if (y as f64) < x {
                f32::from_bits(y.to_bits() + 1)
            } else {
                y
            }
        }
        let mut sx = *s0;
        sx.v = up32(v);
        sx.dist = up32(d);
        sx.frame_index = j;
        sx.nitrous_armed = armed;
        sx.nitrous_left = left;
        self.stats.env_calls += 1;
        self.cheap_lb_core(
            fi,
            ti,
            &sx,
            iv,
            stop_above,
            self.jn,
            self.arm_frame,
            self.g_last,
            &self.seg_b,
            &self.seg_g,
            &self.seg_tc,
        )
    }

    /// Cheap schedule-segment bound (see the C code for the derivation).
    #[inline(always)]
    fn cheap_lb(&mut self, fi: usize, ti: usize, s0: &State, iv: &NosIv, stop_above: f64) -> f64 {
        self.stats.cheap_calls += 1;
        self.cheap_lb_core(
            fi,
            ti,
            s0,
            iv,
            stop_above,
            self.jn,
            self.arm_frame,
            self.g_last,
            &self.seg_b,
            &self.seg_g,
            &self.seg_tc,
        )
    }

    /// `cheap_lb` against an explicit control schedule (2026-09-29an, ported 2026-09-30au); the
    /// certificate passes its own schedule (bit-identical), the race bound (`RaceBound`) a
    /// per-candidate one.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn cheap_lb_core(
        &self,
        fi: usize,
        ti: usize,
        s0: &State,
        iv: &NosIv,
        stop_above: f64,
        jn: i32,
        arm_frame: i32,
        g_last: usize,
        seg_b: &[i32],
        seg_g: &[u8],
        seg_tc: &[f64],
    ) -> f64 {
        let nseg = seg_b.len();
        if self.ms_rec(s0) {
            return self.ms_time(s0) - TIME_SLACK;
        }
        if !bound_applies(s0) {
            // manual launch: no bound before the clutch launch or while its nitrous boost runs
            return f64::NEG_INFINITY;
        }
        let f = &self.fd[fi];
        let t = &self.tp[ti];
        let dt = self.car.dt as f64;
        let half = self.target;
        let rolling_lb = ((t.roll_mult * f.rollbase) as f64) * Q_DN;
        let cap_use = if t.cap_nos > t.cap_n {
            t.cap_nos
        } else {
            t.cap_n
        };
        let inv_use = if iv.inv_m_nos > f.inv_m_norm {
            iv.inv_m_nos
        } else {
            f.inv_m_norm
        };
        let inv_loss_nos = if iv.inv_m_nos_dn < f.inv_m_norm_dn {
            iv.inv_m_nos_dn
        } else {
            f.inv_m_norm_dn
        };
        let mut fr = s0.frame_index;
        // over-granted NOS-active frame window [nb0, nb1)
        let mut nb0 = fr;
        let mut nb1 = fr;
        if s0.nitrous_armed {
            if s0.nitrous_left > 0.0f32 {
                nb1 = fr + ((s0.nitrous_left as f64) / dt).ceil() as i32 + 3;
            }
        } else if arm_frame >= fr {
            nb0 = arm_frame;
            nb1 = arm_frame + ((iv.pool_start as f64) / dt).ceil() as i32 + 3;
        }
        let mut vv = s0.v as f64;
        let mut dd = s0.dist as f64;
        let mut si = 0usize;
        while si < nseg && seg_b[si] <= fr {
            si += 1;
        }
        while fr < jn {
            if (self.stimer[fr as usize] as f64) - TIME_SLACK > stop_above {
                return (self.stimer[fr as usize] as f64) - TIME_SLACK;
            }
            let mut e = if si < nseg { seg_b[si] } else { jn };
            let boost = fr >= nb0 && fr < nb1;
            if fr < nb0 && e > nb0 {
                e = nb0;
            }
            if boost && e > nb1 {
                e = nb1;
            }
            let n = e - fr;
            if n <= 0 {
                si += 1;
                continue;
            }
            let g = if si < nseg {
                seg_g[si] as usize
            } else {
                g_last
            };
            let tc = if si < nseg { seg_tc[si] } else { 1.0 };
            let mut c = 0.0f64;
            let vc = f.vc[g];
            if tc > 0.0 {
                let mut a = if boost {
                    iv.tmax_nos * f.k[g] * tc
                } else {
                    self.tmax_plain * f.k[g] * tc
                };
                let cap = if boost { cap_use } else { t.cap_n };
                if a > cap {
                    a = cap;
                }
                a *= if boost { inv_use } else { f.inv_m_norm };
                let la = if vv <= vc {
                    self.resist_lb(f.drag_lb, rolling_lb, vv)
                        * (if boost { inv_loss_nos } else { f.inv_m_norm_dn })
                } else {
                    0.0
                };
                let mut ap = a - la;
                if ap < 0.0 {
                    ap = 0.0;
                }
                c = dt * ap;
            }
            let nf = n as f64;
            let fac = 1.0 + nf * 3.2e-7;
            let d0 = dd * (1.0 + nf * D_RND) + nf * 1e-9;
            // phase split: linear frames 1..q, then constant speed vc2
            let q: i32;
            let vc2: f64;
            if c <= 0.0 {
                q = n;
                vc2 = vv;
            } else if vv >= vc {
                q = 0;
                vc2 = if vc + c > vv { vc + c } else { vv };
            } else {
                let qq = ((vc - vv) / c).ceil();
                let mut qi = if qq > nf { n } else { qq as i32 };
                if qi < 1 {
                    qi = 1;
                }
                q = qi;
                vc2 = vc + c;
            }
            let dlin = |k: f64| -> f64 { d0 + dt * fac * (k * vv + c * k * (k + 1.0) * 0.5) };
            let vlin = |k: f64| -> f64 { (vv + c * k) * fac };
            let dq = dlin(q as f64);
            if dq > half {
                // crossing inside the linear phase: smallest k in [1, q] with DLIN(k) > half
                let r = half - d0;
                let k = if c > 0.0 {
                    let a2 = dt * fac * c * 0.5;
                    let b2 = dt * fac * (vv + c * 0.5);
                    ((-b2 + (b2 * b2 + 4.0 * a2 * r).sqrt()) / (2.0 * a2)).floor() + 1.0
                } else {
                    (r / (dt * fac * vv)).floor() + 1.0
                };
                let mut ki = if k < 1.0 {
                    1
                } else if k > q as f64 {
                    q
                } else {
                    k as i32
                };
                while ki > 1 && dlin((ki - 1) as f64) > half {
                    ki -= 1;
                }
                while ki < q && !(dlin(ki as f64) > half) {
                    ki += 1;
                }
                if fr + ki > jn {
                    return f64::INFINITY;
                }
                let dprev = if ki == 1 { d0 } else { dlin((ki - 1) as f64) };
                return (self.stimer[(fr + ki - 1) as usize] as f64)
                    + (half - dprev) / vlin(ki as f64)
                    - TIME_SLACK;
            }
            let vq = if q > 0 { vlin(q as f64) } else { vv };
            let rem = n - q;
            if rem > 0 {
                let vk = vc2 * fac;
                let dn = dq + (rem as f64) * dt * vk;
                if dn > half && vk > 0.0 {
                    let k = ((half - dq) / (dt * vk)).floor() + 1.0;
                    let mut ki = if k < 1.0 {
                        1
                    } else if k > rem as f64 {
                        rem
                    } else {
                        k as i32
                    };
                    while ki > 1 && dq + ((ki - 1) as f64) * dt * vk > half {
                        ki -= 1;
                    }
                    while ki < rem && !(dq + (ki as f64) * dt * vk > half) {
                        ki += 1;
                    }
                    let frx = fr + q + ki - 1;
                    if frx >= jn {
                        return f64::INFINITY;
                    }
                    return (self.stimer[frx as usize] as f64)
                        + (half - (dq + ((ki - 1) as f64) * dt * vk)) / vk
                        - TIME_SLACK;
                }
                vv = vk;
                dd = dn;
            } else {
                vv = vq;
                dd = dq;
            }
            fr = e;
            if si < nseg && fr >= seg_b[si] {
                si += 1;
            }
        }
        f64::INFINITY
    }

    fn run_to(&self, s: &mut State, tn: &Tune, stop: i32) -> i64 {
        kernel::run(
            s,
            &self.car,
            tn,
            &self.ctl,
            self.distance,
            self.max_time,
            stop,
        )
    }

    /// Certify many FD x TP lines, in parallel when `threads > 1` (2026-09-29al).
    ///
    /// Equivalent to calling `certify` on each line in order.  The only state a line leaves in the
    /// context is the memoized orbit of its own (FD, TP) pair (plus summed statistics); lines of
    /// one call are distinct pairs, so after the first line the serial loop always rebuilds the
    /// orbit on first use.  Chunk 0 therefore starts from this context's orbit, later chunks from
    /// an empty one (forcing the same rebuild), and afterwards the orbit the serial loop would have
    /// left behind (the most recently built one) and the summed statistics are written back.
    #[allow(clippy::too_many_arguments)]
    pub fn certify_lines(
        &mut self,
        lines: &[(usize, usize, Vec<u8>)],
        inc: f64,
        stride: i32,
        prebound: bool,
        strong_stride: i32,
        threads: usize,
    ) -> Result<Vec<CertifyOut>, String> {
        if self.pre.launch_frame > 0 && lines.iter().any(|(_, _, nis)| nis.len() > 1) {
            // 2026-10-08: manual launch.  The clutch-launch boost burns the NR row's own nitrous
            // (power and mass) before the NOS frame, so the pre-NOS prefix depends on NR and no
            // two NR rows share it: every row gets its own line, prefix and bounds, and the rows
            // are merged back into their (FD, TP) line.
            let mut split = Vec::new();
            let mut owner = Vec::new();
            for (i, (fi, ti, nis)) in lines.iter().enumerate() {
                for &ni in nis {
                    split.push((*fi, *ti, vec![ni]));
                    owner.push(i);
                }
            }
            let parts =
                self.certify_lines(&split, inc, stride, prebound, strong_stride, threads)?;
            let mut out: Vec<CertifyOut> =
                (0..lines.len()).map(|_| CertifyOut::default()).collect();
            for (p, i) in parts.into_iter().zip(owner) {
                let o = &mut out[i];
                o.rows.extend(p.rows);
                o.frames += p.frames;
                o.leaf_sims += p.leaf_sims;
                o.lb_calls += p.lb_calls;
                o.pruned_pre += p.pruned_pre;
                o.pruned_bb += p.pruned_bb;
                o.pruned_leaf += p.pruned_leaf;
                o.finished += p.finished;
            }
            return Ok(out);
        }
        let mut seen = std::collections::HashSet::with_capacity(lines.len());
        // (manual launch: one line per NR row, so (FD, TP) pairs repeat; only the memoized orbit
        // left behind can differ from the serial loop's, never a row)
        let distinct =
            self.pre.launch_frame > 0 || lines.iter().all(|(fi, ti, _)| seen.insert((*fi, *ti)));
        let nchunks = (threads.max(1) * 8).min(lines.len());
        if threads <= 1 || nchunks < 2 || !distinct {
            return self.certify_chunk(lines, inc, stride, prebound, strong_stride);
        }
        let per = lines.len().div_ceil(nchunks);
        let ranges: Vec<&[(usize, usize, Vec<u8>)]> = lines.chunks(per).collect();
        let mut ctxs: Vec<LineCtx> = (0..ranges.len())
            .map(|j| {
                let mut c = self.clone();
                c.stats = LineStats::default();
                if j > 0 {
                    c.orb.n = 0;
                }
                c
            })
            .collect();
        let parts: Vec<Result<Vec<CertifyOut>, String>> = crate::pool::run(threads, || {
            ctxs.par_iter_mut()
                .zip(ranges.par_iter())
                .with_max_len(1)
                .map(|(c, r)| c.certify_chunk(r, inc, stride, prebound, strong_stride))
                .collect()
        });
        let mut out = Vec::with_capacity(lines.len());
        for p in parts {
            out.extend(p?);
        }
        for c in &ctxs {
            self.stats.add(&c.stats);
        }
        let last_built = ctxs
            .iter()
            .enumerate()
            .rev()
            .find(|(j, c)| *j == 0 || c.orb.n != 0)
            .map(|(j, _)| j)
            .unwrap_or(0);
        self.orb = ctxs.swap_remove(last_built).orb;
        Ok(out)
    }

    /// `certify` on each line in order (2026-09-30aq): the lines' pre-NOS prefixes (one race per
    /// line, each with its own tune) are first raced together in SIMD lanes with per-lane tunes
    /// (bit-identical to the scalar kernel per lane; `tests/golden.rs::per_lane_tunes_match_scalar`),
    /// then every line runs exactly as before from its precomputed prefix.  Prefixes of lines the
    /// root bound prunes are wasted, but a lane frame costs a small fraction of a scalar frame.
    pub fn certify_chunk(
        &mut self,
        lines: &[(usize, usize, Vec<u8>)],
        inc: f64,
        stride: i32,
        prebound: bool,
        strong_stride: i32,
    ) -> Result<Vec<CertifyOut>, String> {
        let valid = lines.iter().all(|(fi, ti, nis)| {
            *fi < self.nfd && *ti < self.ntp && nis.iter().all(|&k| (k as usize) < self.nnr)
        });
        // 2026-10-01aw: breadth-first across lines (see certify_chunk_bfs); the reference schedule
        // and the debug / strong-bound modes keep the line-by-line loop.
        let sorted = lines
            .iter()
            .all(|(_, _, nis)| nis.windows(2).all(|w| w[0] < w[1]));
        if valid
            && sorted
            && prebound
            && strong_stride <= 0
            && cert_bfs()
            && !CERT_REFERENCE_SCHEDULE.load(Ordering::Relaxed)
            && !FORCE_SCALAR_LEAVES.load(Ordering::Relaxed)
            && State::frames_fit(&self.car, 0, self.max_time)
        {
            #[cfg(target_arch = "x86_64")]
            {
                if !FORCE_SOFT_FMA.load(Ordering::Relaxed)
                    && std::is_x86_feature_detected!("fma")
                    && std::is_x86_feature_detected!("sse4.1")
                {
                    // SAFETY: the CPU supports FMA (checked above).
                    return Ok(unsafe { self.certify_chunk_bfs_hw(lines, inc, stride) });
                }
                return Ok(self.certify_chunk_bfs::<SoftFma>(lines, inc, stride));
            }
            #[cfg(target_arch = "aarch64")]
            {
                if FORCE_SOFT_FMA.load(Ordering::Relaxed) {
                    return Ok(self.certify_chunk_bfs::<SoftFma>(lines, inc, stride));
                }
                return Ok(self.certify_chunk_bfs::<HwFma>(lines, inc, stride));
            }
            #[allow(unreachable_code)]
            return Ok(self.certify_chunk_bfs::<SoftFma>(lines, inc, stride));
        }
        let batch = valid
            && lines.len() >= 2
            && State::frames_fit(&self.car, 0, self.max_time)
            && !FORCE_SCALAR_LEAVES.load(Ordering::Relaxed);
        let mut pres: Vec<Option<State>> = vec![None; lines.len()];
        let ((full, w), half) = crate::sweep::active_nr_variant();
        let stop = if self.ctl.nos_frame >= 0 {
            self.ctl.nos_frame
        } else {
            -1
        };
        let mut out = Vec::with_capacity(lines.len());
        let mut next = 0usize; // first line without a decided prefix
        for i in 0..lines.len() {
            if batch && i >= next {
                let group: Vec<usize> = (i..lines.len())
                    .filter(|&k| !lines[k].2.is_empty())
                    .take(w)
                    .collect();
                if group.len() >= 2 {
                    let tns: Vec<Tune> = group
                        .iter()
                        .map(|&k| self.compose_tune(lines[k].0, lines[k].2[0] as usize, lines[k].1))
                        .collect();
                    let mut states: Vec<State> = tns
                        .iter()
                        .map(|tn| State::init(&self.car, tn, &self.pre))
                        .collect();
                    let ctls = vec![self.ctl; group.len()];
                    let f = match half {
                        Some((hf, hw)) if group.len() <= hw => hf,
                        _ => full,
                    };
                    f(
                        &self.car,
                        &tns[0],
                        &tns,
                        &mut states,
                        &ctls,
                        self.distance,
                        self.max_time,
                        stop,
                    );
                    for (&k, st) in group.iter().zip(states) {
                        pres[k] = Some(st);
                    }
                    next = group.last().map_or(i + 1, |&k| k + 1);
                } else {
                    next = lines.len();
                }
            }
            let (fi, ti, nis) = &lines[i];
            self.pre_ready = pres[i].take();
            out.push(self.certify(*fi, *ti, nis, inc, stride, prebound, strong_stride)?);
        }
        self.pre_ready = None;
        Ok(out)
    }

    /// `certify_chunk` breadth-first across lines (2026-10-01aw): the same bounds and races as the
    /// line-by-line loop, but the rollout bounds of all lines' prebounds, then of all lines'
    /// branch-and-bound nodes level by level, are evaluated together by the interleaved driver
    /// (`fantasy_x`, lane-parallel).  Only the order of work changes (and with it the adaptive rollout
    /// schedule's decisions, and no tail bound in the rollouts): every node is pruned only by a
    /// valid lower bound above `inc`, and every surviving leaf is raced exactly as before, so every
    /// row that can beat the incumbent is found.  Rows per line are in leaf order.
    #[allow(clippy::too_many_arguments)]
    fn certify_chunk_bfs<F: Fma>(
        &mut self,
        lines: &[(usize, usize, Vec<u8>)],
        inc: f64,
        stride: i32,
    ) -> Vec<CertifyOut> {
        let nl = lines.len();
        let mut outs: Vec<CertifyOut> = (0..nl).map(|_| CertifyOut::default()).collect();
        let mut pres: Vec<State> = Vec::with_capacity(nl);
        let mut alive = vec![false; nl];
        // prebound: cheap bound, then the level-0 rollouts together
        let mut jobs: Vec<(usize, usize, State, NosIv, f64)> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        for (i, (fi, ti, nis)) in lines.iter().enumerate() {
            let n = nis.len();
            let tn0 = self.compose_tune(*fi, nis.first().map_or(0, |&k| k as usize), *ti);
            let pre = State::init(&self.car, &tn0, &self.pre);
            pres.push(pre);
            if n == 0 {
                continue;
            }
            let iv = self.nos_interval(*fi, nis, 0, n - 1);
            outs[i].lb_calls += 1;
            if self.cheap_lb(*fi, *ti, &pre, &iv, inc) > inc {
                outs[i].pruned_pre = n as i64;
                continue;
            }
            alive[i] = true;
            if self.fant_gate(0) {
                jobs.push((*fi, *ti, pre, iv, inc));
                owner.push(i);
            }
        }
        let mut vals = vec![0.0f64; jobs.len()];
        self.fantasy_x(&jobs, &mut vals);
        for (k, &i) in owner.iter().enumerate() {
            let pruned = vals[k] > inc;
            self.fant_record(0, pruned);
            if pruned {
                outs[i].pruned_pre = lines[i].2.len() as i64;
                alive[i] = false;
            }
        }
        // pre-NOS prefixes of the surviving lines, raced together in lanes
        let ((full, w), half) = crate::sweep::active_nr_variant();
        let stop = if self.ctl.nos_frame >= 0 {
            self.ctl.nos_frame
        } else {
            -1
        };
        let live: Vec<usize> = (0..nl).filter(|&i| alive[i]).collect();
        for group in live.chunks(w) {
            let tns: Vec<Tune> = group
                .iter()
                .map(|&k| self.compose_tune(lines[k].0, lines[k].2[0] as usize, lines[k].1))
                .collect();
            let mut states: Vec<State> = group.iter().map(|&k| pres[k]).collect();
            if group.len() >= 2 {
                let ctls = vec![self.ctl; group.len()];
                let f = match half {
                    Some((hf, hw)) if group.len() <= hw => hf,
                    _ => full,
                };
                f(
                    &self.car,
                    &tns[0],
                    &tns,
                    &mut states,
                    &ctls,
                    self.distance,
                    self.max_time,
                    stop,
                );
            } else {
                self.run_to(&mut states[0], &tns[0], stop);
            }
            for (&k, st) in group.iter().zip(states) {
                outs[k].frames += (st.frame_index - pres[k].frame_index) as i64;
                pres[k] = st;
            }
        }
        // branch and bound, level by level across lines
        let mut leaves: Vec<Vec<usize>> = vec![Vec::new(); nl];
        let mut frontier: Vec<(usize, usize, usize)> =
            live.iter().map(|&i| (i, 0, lines[i].2.len() - 1)).collect();
        let mut after: Vec<(usize, usize, usize)> = Vec::new();
        while !frontier.is_empty() {
            jobs.clear();
            owner.clear();
            let mut next: Vec<(usize, usize, usize)> = Vec::new();
            after.clear();
            for &(i, a, b) in &frontier {
                let (fi, ti, nis) = &lines[i];
                let pre = pres[i];
                if pre.finished {
                    for k in a..=b {
                        if let Some(row) = self.leaf_scalar::<F>(
                            *fi,
                            *ti,
                            nis,
                            k,
                            &pre,
                            inc,
                            stride,
                            0,
                            &mut outs[i],
                        ) {
                            outs[i].rows.push(row);
                        }
                    }
                    continue;
                }
                let iv = self.nos_interval(*fi, nis, a, b);
                outs[i].lb_calls += 1;
                if self.cheap_lb(*fi, *ti, &pre, &iv, inc) > inc {
                    outs[i].pruned_bb += (b - a + 1) as i64;
                    continue;
                }
                if b - a + 1 >= FANTASY_MIN_NR && self.fant_gate(fantasy_level(b - a + 1)) {
                    jobs.push((*fi, *ti, pre, iv, inc));
                    owner.push(after.len());
                }
                after.push((i, a, b));
            }
            vals.clear();
            vals.resize(jobs.len(), 0.0);
            self.fantasy_x(&jobs, &mut vals);
            let mut pruned_node = vec![false; after.len()];
            for (k, &j) in owner.iter().enumerate() {
                let (_, a, b) = after[j];
                let pruned = vals[k] > inc;
                self.fant_record(fantasy_level(b - a + 1), pruned);
                pruned_node[j] = pruned;
            }
            for (j, &(i, a, b)) in after.iter().enumerate() {
                if pruned_node[j] {
                    outs[i].pruned_bb += (b - a + 1) as i64;
                } else if a != b {
                    let mid = (a + b) / 2;
                    next.push((i, a, mid));
                    next.push((i, mid + 1, b));
                } else {
                    leaves[i].push(a);
                }
            }
            frontier = next;
        }
        for i in 0..nl {
            if !leaves[i].is_empty() {
                leaves[i].sort_unstable();
                let (fi, ti, nis) = &lines[i];
                let pre = pres[i];
                let mut out = std::mem::take(&mut outs[i]);
                self.leaves_lanes::<F>(*fi, *ti, nis, &leaves[i], &pre, inc, stride, &mut out);
                outs[i] = out;
            }
        }
        outs
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "fma,sse4.1")]
    fn certify_chunk_bfs_hw(
        &mut self,
        lines: &[(usize, usize, Vec<u8>)],
        inc: f64,
        stride: i32,
    ) -> Vec<CertifyOut> {
        self.certify_chunk_bfs::<HwFma>(lines, inc, stride)
    }

    /// Certify one FD x TP line with sorted NR survivor indices `nis` against `inc`.
    #[allow(clippy::too_many_arguments)]
    pub fn certify(
        &mut self,
        fi: usize,
        ti: usize,
        nis: &[u8],
        inc: f64,
        stride: i32,
        prebound: bool,
        strong_stride: i32,
    ) -> Result<CertifyOut, String> {
        if fi >= self.nfd || ti >= self.ntp {
            return Err("line out of range".into());
        }
        if self.pre.launch_frame > 0 && nis.len() > 1 {
            return Err("manual launch: one NR row per line (see certify_lines)".into());
        }
        for i in 0..nis.len() {
            if nis[i] as usize >= self.nnr {
                return Err("NR survivor index out of range".into());
            }
            if i > 0 && nis[i] <= nis[i - 1] {
                return Err("NR survivor indices must be strictly increasing".into());
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            if !FORCE_SOFT_FMA.load(Ordering::Relaxed)
                && std::is_x86_feature_detected!("fma")
                && std::is_x86_feature_detected!("sse4.1")
            {
                // SAFETY: the CPU supports FMA (checked above).
                return Ok(unsafe {
                    self.certify_hw(fi, ti, nis, inc, stride, prebound, strong_stride)
                });
            }
            return Ok(self.certify_impl::<SoftFma>(
                fi,
                ti,
                nis,
                inc,
                stride,
                prebound,
                strong_stride,
            ));
        }
        #[cfg(target_arch = "aarch64")]
        {
            if FORCE_SOFT_FMA.load(Ordering::Relaxed) {
                return Ok(self.certify_impl::<SoftFma>(
                    fi,
                    ti,
                    nis,
                    inc,
                    stride,
                    prebound,
                    strong_stride,
                ));
            }
            return Ok(self.certify_impl::<HwFma>(
                fi,
                ti,
                nis,
                inc,
                stride,
                prebound,
                strong_stride,
            ));
        }
        #[allow(unreachable_code)]
        Ok(self.certify_impl::<SoftFma>(fi, ti, nis, inc, stride, prebound, strong_stride))
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "fma,sse4.1")]
    #[allow(clippy::too_many_arguments)]
    fn certify_hw(
        &mut self,
        fi: usize,
        ti: usize,
        nis: &[u8],
        inc: f64,
        stride: i32,
        prebound: bool,
        strong_stride: i32,
    ) -> CertifyOut {
        self.certify_impl::<HwFma>(fi, ti, nis, inc, stride, prebound, strong_stride)
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn certify_impl<F: Fma>(
        &mut self,
        fi: usize,
        ti: usize,
        nis: &[u8],
        inc: f64,
        stride: i32,
        prebound: bool,
        strong_stride: i32,
    ) -> CertifyOut {
        let stride = stride.max(1);
        let mut out = CertifyOut::default();
        let ready = self.pre_ready.take();
        let n = nis.len();
        if n == 0 {
            return out;
        }
        let tn0 = self.compose_tune(fi, nis[0] as usize, ti);
        let mut pre = State::init(&self.car, &tn0, &self.pre);
        if prebound {
            let iv = self.nos_interval(fi, nis, 0, n - 1);
            out.lb_calls += 1;
            if self.cheap_lb(fi, ti, &pre, &iv, inc) > inc
                || self.fantasy_try::<F>(0, fi, ti, &pre, &iv, inc)
            {
                out.pruned_pre = n as i64;
                return out;
            }
        }
        let stop = if self.ctl.nos_frame >= 0 {
            self.ctl.nos_frame
        } else {
            -1
        };
        match ready {
            Some(p) => {
                out.frames += (p.frame_index - pre.frame_index) as i64;
                pre = p;
            }
            None => out.frames += self.run_to(&mut pre, &tn0, stop),
        }
        // 2026-09-29am: the node branch-and-bound never depends on leaf outcomes (the incumbent is
        // constant), so a line's surviving leaves are collected first and then raced together in
        // SIMD lanes (`leaves_lanes`) with the same per-leaf cheap-bound checks every `stride` frames.
        let lanes = State::frames_fit(&self.car, 0, self.max_time)
            && !FORCE_SCALAR_LEAVES.load(Ordering::Relaxed);
        let mut leaves: Vec<usize> = Vec::new();
        let fantasy_min = if CERT_REFERENCE_SCHEDULE.load(Ordering::Relaxed) {
            1
        } else {
            FANTASY_MIN_NR
        };
        let mut stack: Vec<(usize, usize)> = vec![(0, n - 1)];
        while let Some((a, b)) = stack.pop() {
            if !pre.finished {
                let iv = self.nos_interval(fi, nis, a, b);
                out.lb_calls += 1;
                // 2026-09-29am: the rollout ("fantasy") bound costs about as much as a race; below
                // FANTASY_MIN_NR survivors it rarely prunes enough to pay for itself, so small NR
                // intervals rely on the cheap bound and the leaf races' own cheap-bound checks.
                // Soundness is unchanged (only valid lower bounds prune, and only when > inc), so
                // every row that can beat the incumbent is still simulated exactly.
                if self.cheap_lb(fi, ti, &pre, &iv, inc) > inc
                    || (b - a + 1 >= fantasy_min
                        && self.fantasy_try::<F>(fantasy_level(b - a + 1), fi, ti, &pre, &iv, inc))
                {
                    out.pruned_bb += (b - a + 1) as i64;
                    continue;
                }
                if a != b {
                    let mid = (a + b) / 2;
                    stack.push((mid + 1, b));
                    stack.push((a, mid));
                    continue;
                }
            }
            for k in a..=b {
                if pre.finished || strong_stride > 0 || !lanes {
                    if let Some(row) = self.leaf_scalar::<F>(
                        fi,
                        ti,
                        nis,
                        k,
                        &pre,
                        inc,
                        stride,
                        strong_stride,
                        &mut out,
                    ) {
                        out.rows.push(row);
                    }
                } else {
                    leaves.push(k);
                }
            }
        }
        if !leaves.is_empty() {
            self.leaves_lanes::<F>(fi, ti, nis, &leaves, &pre, inc, stride, &mut out);
        }
        out
    }

    /// One leaf (NR survivor `k` of the line) raced from the pre-NOS state with scalar steps; the
    /// original per-leaf loop.  Returns the exact row, or None when a bound pruned it.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn leaf_scalar<F: Fma>(
        &mut self,
        fi: usize,
        ti: usize,
        nis: &[u8],
        k: usize,
        pre: &State,
        inc: f64,
        stride: i32,
        strong_stride: i32,
        out: &mut CertifyOut,
    ) -> Option<(i32, f64)> {
        let ni = nis[k] as usize;
        let tn = self.compose_tune(fi, ni, ti);
        let mut st = *pre;
        if !st.finished && !st.launch_boost_active {
            st.nitrous_left = tn.nos_start; // exact retarget of the dormant pool
        }
        out.leaf_sims += 1;
        let iv = self.nos_interval(fi, nis, k, k);
        let mut since_strong = 0i32;
        while !st.finished {
            let stop = st.frame_index + stride;
            out.frames += self.run_to(&mut st, &tn, stop);
            if st.finished {
                break;
            }
            out.lb_calls += 1;
            if self.cheap_lb(fi, ti, &st, &iv, inc) > inc {
                out.pruned_leaf += 1;
                return None;
            }
            since_strong += stride;
            if strong_stride > 0 && since_strong >= strong_stride {
                since_strong = 0;
                if self.fantasy_lb::<F>(fi, ti, &st, &iv, inc) > inc {
                    out.pruned_leaf += 1;
                    return None;
                }
            }
        }
        out.finished += 1;
        // every finished leaf is an exact result row
        let val = if self.ms_rec(&st) {
            self.ms_time(&st)
        } else {
            f64::INFINITY
        };
        Some((ni as i32, val))
    }

    /// The leaves of one line raced together in lane batches (2026-09-29am).  Every leaf starts
    /// from the same pre-NOS state (same frame clock) and differs only in its NR tune; all live
    /// lanes advance `stride` frames per round, then each unfinished lane gets the same cheap-bound
    /// check as `leaf_scalar` and pruned lanes are dropped.  Lane results are bit-identical to the
    /// scalar kernel (golden-tested variants), so rows and prune decisions are those of the scalar
    /// loop.  With CSR2_LEAF_CHECK set every leaf is also raced scalar and compared (debug).
    #[allow(clippy::too_many_arguments)]
    fn leaves_lanes<F: Fma>(
        &mut self,
        fi: usize,
        ti: usize,
        nis: &[u8],
        leaves: &[usize],
        pre: &State,
        inc: f64,
        stride: i32,
        out: &mut CertifyOut,
    ) {
        // 2026-10-01aw: each chunk runs on the resumable bounded runner (lanes built once, not per
        // check round) with 32 -> 16 lane compaction; checks and prune decisions are those of the
        // former per-round loop (every due lane checked, same tiered schedule).
        let (full_t, half, quarter) = crate::sweep::active_bounded_variant();
        let w = full_t.1;
        let mut rows: Vec<(usize, Option<f64>)> = Vec::with_capacity(leaves.len());
        let reference = CERT_REFERENCE_SCHEDULE.load(Ordering::Relaxed);
        let mut cheap_calls = 0i64;
        for chunk in leaves.chunks(w) {
            let n = chunk.len();
            let tns: Vec<Tune> = chunk
                .iter()
                .map(|&k| self.compose_tune(fi, nis[k] as usize, ti))
                .collect();
            let mut states: Vec<State> = tns
                .iter()
                .map(|tn| {
                    let mut st = *pre;
                    if !st.launch_boost_active {
                        st.nitrous_left = tn.nos_start; // exact retarget of the dormant pool
                    }
                    st
                })
                .collect();
            let ivs: Vec<NosIv> = chunk
                .iter()
                .map(|&k| self.nos_interval(fi, nis, k, k))
                .collect();
            let ctls = vec![self.ctl; n];
            out.leaf_sims += n as i64;
            let f0 = pre.frame_index;
            let mut check = LeafCheck {
                ctx: &*self,
                fi,
                ti,
                ivs: &ivs,
                due: vec![f0 + stride; n],
                drop_frame: vec![f0; n],
                inc,
                stride,
                reference,
                calls: 0,
            };
            // runners narrowest-last (32 -> 16 -> 8); survivors move down once they fit
            let mut tiers: Vec<(crate::sweep::BoundedFn, usize)> = Vec::with_capacity(3);
            for t in [Some(full_t), half, quarter].into_iter().flatten() {
                if tiers.last().is_none_or(|l| t.1 < l.1) {
                    tiers.push(t);
                }
            }
            let mut lvl = 0;
            while lvl + 1 < tiers.len() && n <= tiers[lvl + 1].1 {
                lvl += 1;
            }
            let mut ends = vec![crate::sweep::LaneEnd::Racing; n];
            let mut rest: Vec<usize> = (0..n).collect();
            loop {
                let (f, _) = tiers[lvl];
                let exit_at = if lvl + 1 < tiers.len() {
                    tiers[lvl + 1].1
                } else {
                    0
                };
                let t2: Vec<Tune> = rest.iter().map(|&i| tns[i]).collect();
                let mut s2: Vec<State> = rest.iter().map(|&i| states[i]).collect();
                let mut e2 = vec![crate::sweep::LaneEnd::Racing; rest.len()];
                f(
                    &self.car,
                    &t2[0],
                    Some(&t2),
                    &mut s2,
                    &ctls[..rest.len()],
                    &rest,
                    self.distance,
                    self.max_time,
                    &mut check,
                    exit_at,
                    usize::MAX,
                    &mut e2,
                );
                let mut next = Vec::new();
                for (k, &i) in rest.iter().enumerate() {
                    ends[i] = e2[k];
                    if matches!(e2[k], crate::sweep::LaneEnd::Racing) {
                        states[i] = s2[k];
                        next.push(i);
                    }
                }
                if next.is_empty() {
                    break;
                }
                rest = next;
                lvl += 1;
            }
            cheap_calls += check.calls;
            out.lb_calls += check.calls;
            let drop_frame = check.drop_frame;
            for (j, e) in ends.iter().enumerate() {
                match *e {
                    crate::sweep::LaneEnd::Finished(st) => {
                        out.frames += (st.frame_index - f0) as i64;
                        out.finished += 1;
                        let val = if self.ms_rec(&st) {
                            self.ms_time(&st)
                        } else {
                            f64::INFINITY
                        };
                        rows.push((chunk[j], Some(val)));
                    }
                    crate::sweep::LaneEnd::Dropped(_) => {
                        out.frames += (drop_frame[j] - f0) as i64;
                        out.pruned_leaf += 1;
                        rows.push((chunk[j], None));
                    }
                    crate::sweep::LaneEnd::Racing => {
                        unreachable!("bounded runner returned a racing leaf")
                    }
                }
            }
        }
        self.stats.cheap_calls += cheap_calls;
        // rows are in leaf (DFS) order, like the scalar loop (chunks in order, lanes in order)
        if std::env::var_os("CSR2_LEAF_CHECK").is_some() {
            for &(k, v) in &rows {
                let mut scratch = CertifyOut::default();
                let s = self
                    .leaf_scalar::<F>(fi, ti, nis, k, pre, inc, stride, 0, &mut scratch)
                    .map(|r| r.1);
                assert_eq!(
                    s.map(f64::to_bits),
                    v.map(f64::to_bits),
                    "lane leaf != scalar leaf (fi {fi} ti {ti} k {k})"
                );
            }
        }
        for (k, v) in rows {
            if let Some(val) = v {
                out.rows.push((nis[k] as i32, val));
            }
        }
    }

    /// Debug / gate helper: bound at the exact state of (fi, ni, ti) after `frame` frames with
    /// the NR interval [na, nb]; mode 0 = no tail, 1 = tail, 2 = cheap bound.
    /// Returns (bound, exact value or None, frame index of the state).
    #[allow(clippy::too_many_arguments)]
    pub fn lb_at(
        &mut self,
        fi: usize,
        ni: usize,
        ti: usize,
        frame: i32,
        na: usize,
        nb: usize,
        tail: i32,
    ) -> Result<(f64, Option<f64>, i32), String> {
        if fi >= self.nfd
            || ti >= self.ntp
            || ni >= self.nnr
            || nb >= self.nnr
            || na > nb
            || ni < na
            || ni > nb
        {
            return Err("index out of range".into());
        }
        self.use_tail = tail != 0;
        let tn = self.compose_tune(fi, ni, ti);
        let mut st = State::init(&self.car, &tn, &self.pre);
        self.run_to(&mut st, &tn, frame);
        let all: Vec<u8> = (na..=nb).map(|k| k as u8).collect();
        let mut iv = self.nos_interval(fi, &all, 0, all.len() - 1);
        if st.nitrous_armed {
            let one = [ni as u8];
            iv = self.nos_interval(fi, &one, 0, 0);
        }
        let lb = if tail == 2 {
            self.cheap_lb(fi, ti, &st, &iv, f64::INFINITY)
        } else {
            self.fantasy_dispatch(fi, ti, &st, &iv, f64::INFINITY)
        };
        self.use_tail = true;
        let mut ex = st;
        self.run_to(&mut ex, &tn, -1);
        let val = if self.ms_rec(&ex) {
            Some(self.ms_time(&ex))
        } else {
            None
        };
        Ok((lb, val, st.frame_index))
    }

    fn fantasy_dispatch(
        &mut self,
        fi: usize,
        ti: usize,
        s0: &State,
        iv: &NosIv,
        stop_above: f64,
    ) -> f64 {
        #[cfg(target_arch = "x86_64")]
        {
            if !FORCE_SOFT_FMA.load(Ordering::Relaxed)
                && std::is_x86_feature_detected!("fma")
                && std::is_x86_feature_detected!("sse4.1")
            {
                // SAFETY: the CPU supports FMA (checked above).
                return unsafe { self.fantasy_hw(fi, ti, s0, iv, stop_above) };
            }
            return self.fantasy_lb::<SoftFma>(fi, ti, s0, iv, stop_above);
        }
        #[cfg(target_arch = "aarch64")]
        {
            if FORCE_SOFT_FMA.load(Ordering::Relaxed) {
                return self.fantasy_lb::<SoftFma>(fi, ti, s0, iv, stop_above);
            }
            return self.fantasy_lb::<HwFma>(fi, ti, s0, iv, stop_above);
        }
        #[allow(unreachable_code)]
        self.fantasy_lb::<SoftFma>(fi, ti, s0, iv, stop_above)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "fma,sse4.1")]
    fn fantasy_hw(&mut self, fi: usize, ti: usize, s0: &State, iv: &NosIv, stop_above: f64) -> f64 {
        self.fantasy_lb::<HwFma>(fi, ti, s0, iv, stop_above)
    }

    /// Composed exact tune constants of (fi, ni, ti): combined ratios then the 9 tune scalars.
    pub fn tune_values(&self, fi: usize, ni: usize, ti: usize) -> Result<Vec<f64>, String> {
        if fi >= self.nfd || ti >= self.ntp || ni >= self.nnr {
            return Err("index".into());
        }
        let tn = self.compose_tune(fi, ni, ti);
        let mut o: Vec<f64> = (1..=self.car.ngears as usize)
            .map(|g| tn.combined[g] as f64)
            .collect();
        for x in [
            tn.first_gear_max_mph,
            tn.mass_normal,
            tn.k_drag,
            tn.rolling,
            tn.grip_n,
            tn.grip_nos,
            tn.nos_start,
            tn.nos_hp,
            tn.mass_nos,
        ] {
            o.push(x as f64);
        }
        Ok(o)
    }

    pub fn gmax(&self) -> f64 {
        self.gmax
    }
}

// ------------------------------------------------------------------------------------------
// 2026-10-01aw: lane-parallel rollouts.
//
// `fantasy_x` evaluates many independent prune-only rollouts, `L` at a time, with every lane
// running exactly the scalar frame of `roll_step` (same f64 operations in the same order; the
// branches become per-lane selects, and the per-frame carried torque range / NOS quotient are
// the values the scalar carry holds).  Lanes that end are refilled with the next job, so lanes
// sit at different frames.  The tail bound is off (its orbit memo is per (FD, TP) line), which
// only weakens a bound.  `tests/tuneproof_golden.rs::lane_rollouts_match_scalar` checks every
// job's value bit for bit against `fantasy_lb` without the tail.
// ------------------------------------------------------------------------------------------

const G1: usize = MAX_GEARS + 1;

/// CSR2_ROLLX_ISA=avx2: the AVX2 frame even where AVX-512 is available (tests / benchmarks).
#[cfg(target_arch = "x86_64")]
fn rollx_force_avx2() -> bool {
    static M: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("CSR2_ROLLX_ISA").is_ok_and(|v| v == "avx2"));
    *M
}

/// CSR2_ROLLX_SIMD=0: lane rollouts without the AVX-512 frame (per-lane loops; same values).
#[cfg(target_arch = "x86_64")]
fn rollx_simd() -> bool {
    static M: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("CSR2_ROLLX_SIMD").map_or(true, |v| v != "0"));
    *M
}

/// Structure-of-arrays state of `L` rollout lanes.  The `c_*` columns are read by the x86 SIMD
/// frames only (other targets take the per-lane loops).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
struct RollX<const L: usize> {
    live: [bool; L],
    job: [usize; L],
    fi: [usize; L],
    ti: [usize; L],
    // per-lane constants
    tmax_nos: [f64; L],
    nos_c_up: [f64; L],
    nos_c_dn: [f64; L],
    stop_above: [f64; L],
    rolling_lb: [f64; L],
    cap_use: [f64; L],
    cap_n: [f64; L],
    cap_lo: [f64; L],
    inv_use: [f64; L],
    inv_use_r: [f64; L],
    kn: [[f64; 6]; L],
    ku: [[f64; 6]; L],
    rb: [bool; L],
    rolling_up: [f64; L],
    inv_heavy: [f64; L],
    inv_light: [f64; L],
    fake_flag: [bool; L],
    fake_spin_up: [f64; L],
    fake_spin_dn: [f64; L],
    gn: [f64; L],
    gx: [f64; L],
    gf_min: [f64; L],
    gf_max: [f64; L],
    first_gear_mph: [f64; L],
    drag_up: [f64; L],
    drag_lb: [f64; L],
    inv_m_norm: [f64; L],
    inv_m_norm_dn: [f64; L],
    // per-lane gear tables (lane l, gear g at l * G1 + g)
    k: Vec<f64>,
    k_dn: Vec<f64>,
    kef: Vec<f64>,
    kef_dn: Vec<f64>,
    cg_dn: Vec<f64>,
    cg_up: Vec<f64>,
    vc: Vec<f64>,
    vc_dn: Vec<f64>,
    // loop state
    v: [f64; L],
    d: [f64; L],
    j: [i32; L],
    armed: [bool; L],
    left: [f32; L],
    v_lo: [f64; L],
    rpm_lo: [f64; L],
    rpm_hi: [f64; L],
    ws_prev_zero: [bool; L],
    ws_hi_prev: [f64; L],
    gear_prev: [i32; L],
    using_prev: [bool; L],
    ntq_prev: [bool; L],
    /// torque (max, min) over the range of the current rpm bounds (the scalar carry)
    omx: [f64; L],
    omn: [f64; L],
    // bit masks (lane l = bit l) of the boolean fields, for the AVX-512 frame (L = 8)
    m_live: u8,
    m_armed: u8,
    m_wpz: u8,
    m_up: u8,
    m_ntqp: u8,
    m_rb: u8,
    m_fake: u8,
    /// gear of the cached per-lane table values below (-1: none), for the SIMD frames
    cgear: [i32; L],
    c_k: [f64; L],
    c_kdn: [f64; L],
    c_kef: [f64; L],
    c_kefdn: [f64; L],
    c_cgdn: [f64; L],
    c_cgup: [f64; L],
    c_vc: [f64; L],
    c_vcdn: [f64; L],
}

impl<const L: usize> RollX<L> {
    fn new() -> Self {
        RollX {
            live: [false; L],
            job: [0; L],
            fi: [0; L],
            ti: [0; L],
            tmax_nos: [0.0; L],
            nos_c_up: [0.0; L],
            nos_c_dn: [0.0; L],
            stop_above: [0.0; L],
            rolling_lb: [0.0; L],
            cap_use: [0.0; L],
            cap_n: [0.0; L],
            cap_lo: [0.0; L],
            inv_use: [0.0; L],
            inv_use_r: [0.0; L],
            kn: [[0.0; 6]; L],
            ku: [[0.0; 6]; L],
            rb: [false; L],
            rolling_up: [0.0; L],
            inv_heavy: [0.0; L],
            inv_light: [0.0; L],
            fake_flag: [false; L],
            fake_spin_up: [0.0; L],
            fake_spin_dn: [0.0; L],
            gn: [0.0; L],
            gx: [0.0; L],
            gf_min: [0.0; L],
            gf_max: [0.0; L],
            first_gear_mph: [0.0; L],
            drag_up: [0.0; L],
            drag_lb: [0.0; L],
            inv_m_norm: [0.0; L],
            inv_m_norm_dn: [0.0; L],
            k: vec![0.0; L * G1],
            k_dn: vec![0.0; L * G1],
            kef: vec![0.0; L * G1],
            kef_dn: vec![0.0; L * G1],
            cg_dn: vec![0.0; L * G1],
            cg_up: vec![0.0; L * G1],
            vc: vec![0.0; L * G1],
            vc_dn: vec![0.0; L * G1],
            v: [0.0; L],
            d: [0.0; L],
            j: [0; L],
            armed: [false; L],
            left: [0.0; L],
            v_lo: [0.0; L],
            rpm_lo: [0.0; L],
            rpm_hi: [0.0; L],
            ws_prev_zero: [false; L],
            ws_hi_prev: [0.0; L],
            gear_prev: [0; L],
            using_prev: [false; L],
            ntq_prev: [false; L],
            omx: [0.0; L],
            omn: [0.0; L],
            m_live: 0,
            m_armed: 0,
            m_wpz: 0,
            m_up: 0,
            m_ntqp: 0,
            m_rb: 0,
            m_fake: 0,
            cgear: [-1; L],
            c_k: [0.0; L],
            c_kdn: [0.0; L],
            c_kef: [0.0; L],
            c_kefdn: [0.0; L],
            c_cgdn: [0.0; L],
            c_cgup: [0.0; L],
            c_vc: [0.0; L],
            c_vcdn: [0.0; L],
        }
    }
}

#[inline(always)]
fn fc6(c: &FastCoef) -> [f64; 6] {
    [c.g, c.c1lin, c.c1sat, c.a_mul_d, c.a_mul_r, c.a_sat]
}

impl LineCtx {
    /// Load lane `l` with a rollout initialized by `roll_init`.
    fn rollx_load<const L: usize>(&self, x: &mut RollX<L>, l: usize, job: usize, r: &Roll) {
        let f = &self.fd[r.fi];
        x.live[l] = true;
        x.job[l] = job;
        x.fi[l] = r.fi;
        x.ti[l] = r.ti;
        x.tmax_nos[l] = r.iv.tmax_nos;
        x.nos_c_up[l] = r.iv.nos_c_up;
        x.nos_c_dn[l] = r.iv.nos_c_dn;
        x.stop_above[l] = r.stop_above;
        x.rolling_lb[l] = r.rolling_lb;
        x.cap_use[l] = r.cap_use;
        x.cap_n[l] = r.t.cap_n;
        x.cap_lo[l] = r.t.cap_lo;
        x.inv_use[l] = r.inv_use;
        x.inv_use_r[l] = r.inv_use_r;
        x.kn[l] = fc6(&r.kn);
        x.ku[l] = fc6(&r.ku);
        x.rb[l] = r.rb;
        x.rolling_up[l] = r.rolling_up;
        x.inv_heavy[l] = r.inv_heavy;
        x.inv_light[l] = r.inv_light;
        x.fake_flag[l] = r.fake_flag;
        x.fake_spin_up[l] = r.fake_spin_up;
        x.fake_spin_dn[l] = r.fake_spin_dn;
        x.gn[l] = r.gn;
        x.gx[l] = r.gx;
        x.gf_min[l] = r.gf_min;
        x.gf_max[l] = r.gf_max;
        x.first_gear_mph[l] = f.first_gear_mph as f64;
        x.drag_up[l] = f.drag_up;
        x.drag_lb[l] = f.drag_lb;
        x.inv_m_norm[l] = f.inv_m_norm;
        x.inv_m_norm_dn[l] = f.inv_m_norm_dn;
        let o = l * G1;
        x.k[o..o + G1].copy_from_slice(&f.k);
        x.k_dn[o..o + G1].copy_from_slice(&f.k_dn);
        x.kef[o..o + G1].copy_from_slice(&f.kef);
        x.kef_dn[o..o + G1].copy_from_slice(&f.kef_dn);
        x.cg_dn[o..o + G1].copy_from_slice(&f.cg_dn);
        x.cg_up[o..o + G1].copy_from_slice(&f.cg_up);
        x.vc[o..o + G1].copy_from_slice(&f.vc);
        x.vc_dn[o..o + G1].copy_from_slice(&f.vc_dn);
        x.v[l] = r.v;
        x.d[l] = r.d;
        x.j[l] = r.j;
        x.armed[l] = r.armed;
        x.left[l] = r.left;
        x.v_lo[l] = r.v_lo;
        x.rpm_lo[l] = r.rpm_lo;
        x.rpm_hi[l] = r.rpm_hi;
        x.ws_prev_zero[l] = r.ws_prev_zero;
        x.ws_hi_prev[l] = r.ws_hi_prev;
        x.gear_prev[l] = r.gear_prev;
        x.using_prev[l] = r.using_prev;
        x.ntq_prev[l] = r.ntq_prev;
        // the range the scalar frame computes for these bounds when it has no carry
        let ilo = self.tq_idx(r.rpm_lo) - 1;
        let ihi = if r.rpm_hi.is_finite() {
            self.tq_idx(r.rpm_hi) + 2
        } else {
            self.tq_n as i32 - 1
        };
        let (mx, mn) = self.tq_range(ilo, ihi);
        x.omx[l] = mx;
        x.omn[l] = mn;
        x.cgear[l] = -1;
        if l < 8 {
            let b = 1u8 << l;
            let put = |m: &mut u8, on: bool| if on { *m |= b } else { *m &= !b };
            put(&mut x.m_live, true);
            put(&mut x.m_armed, r.armed);
            put(&mut x.m_wpz, r.ws_prev_zero);
            put(&mut x.m_up, r.using_prev);
            put(&mut x.m_ntqp, r.ntq_prev);
            put(&mut x.m_rb, r.rb);
            put(&mut x.m_fake, r.fake_flag);
        }
    }

    /// Torque-table index of each lane's rpm (`tq_idx`, clamped; `tq_range`'s own clamp applied
    /// by the caller).
    #[inline(always)]
    fn tq_idx_x<const L: usize>(&self, rpm: &[f64; L]) -> [i32; L] {
        let top = (self.tq_n - 1) as f64;
        std::array::from_fn(|l| {
            let mut x = (rpm[l] - self.idle_d) * self.tq_scale;
            if x < 0.0 {
                x = 0.0;
            } else if x > top {
                x = top;
            }
            x as i32
        })
    }

    /// `tq_range` per lane.
    #[inline(always)]
    fn tq_range_x<const L: usize>(&self, lo: &[i32; L], hi: &[i32; L]) -> ([f64; L], [f64; L]) {
        let n = self.tq_n as i32;
        let nu = self.tq_n;
        let mut mx = [0.0f64; L];
        let mut mn = [0.0f64; L];
        for l in 0..L {
            let mut a = lo[l];
            let mut b = hi[l];
            if a < 0 {
                a = 0;
            }
            if b > n - 1 {
                b = n - 1;
            }
            if b < a {
                b = a;
            }
            let (a, b) = (a as usize, b as usize);
            let k = ilog2i(b - a + 1);
            // SAFETY: 0 <= a <= b <= n - 1 and k = floor(log2(b - a + 1)), so both sparse-table
            // entries lie in row k (the same indices `tq_range` reads with bounds checks).
            unsafe {
                let x0 = *self.tq_smx.get_unchecked(k * nu + a);
                let x1 = *self.tq_smx.get_unchecked(k * nu + b + 1 - (1usize << k));
                mx[l] = if x0 > x1 { x0 } else { x1 };
                let y0 = *self.tq_smn.get_unchecked(k * nu + a);
                let y1 = *self.tq_smn.get_unchecked(k * nu + b + 1 - (1usize << k));
                mn[l] = if y0 < y1 { y0 } else { y1 };
            }
        }
        (mx, mn)
    }

    /// Prune-only rollouts of `jobs` (fi, ti, exact state, NOS interval, incumbent), `L` lanes at a
    /// time; `out[i]` = job i's bound (see the section comment).
    #[inline(always)]
    fn fantasy_x_impl<F: Fma, const L: usize>(
        &mut self,
        jobs: &[(usize, usize, State, NosIv, f64)],
        out: &mut [f64],
    ) {
        let saved = self.fant_abort;
        self.fant_abort = fant_abort_margin().is_finite();
        let abort_margin = fant_abort_margin();
        let abort_on = self.fant_abort;
        let mut x = RollX::<L>::new();
        let mut next = 0usize;
        let dt_f = self.car.dt as f64;
        let fdt = self.car.dt;
        let v150 = 1.0 / (self.car.inv150 as f64);
        let dstep = dt_f * V_RND;
        let dgrow = 1.0 + D_RND;
        let efric_up = (self.car.efric_max as f64) * Q_UP;
        let efric_dn = (self.car.efric_max as f64) * Q_DN;
        let inv150 = self.car.inv150 as f64;
        let tqn1 = self.tq_n as i32 - 1;
        let hi_on = self.rpm_hi_on;
        let spin_max = self.car.spin_max as f64;
        let half = self.target;
        let env_period = if self.fant_abort {
            fant_env_period()
        } else {
            0
        };
        let (redline, idle) = (self.redline_d, self.idle_d);
        let ramp = self.roll_ramp_hi;
        let mut frames = 0i64;
        loop {
            // refill free lanes; end lanes whose frame loop condition fails
            for l in 0..L {
                loop {
                    if !x.live[l] {
                        if next >= jobs.len() {
                            break;
                        }
                        let (fi, ti, s0, iv, stop) = &jobs[next];
                        match self.roll_init(*fi, *ti, s0, iv, *stop, false) {
                            Ok(r) => self.rollx_load(&mut x, l, next, &r),
                            Err(v) => out[next] = v,
                        }
                        next += 1;
                        continue;
                    }
                    let j = x.j[l];
                    if !(j < self.jn && self.st_t[j as usize] < self.max_time) {
                        out[x.job[l]] = f64::INFINITY;
                        x.live[l] = false;
                        x.j[l] = 0;
                        continue;
                    }
                    break;
                }
            }
            let live = x.live;
            if !live.iter().any(|&b| b) {
                break;
            }
            let ju: [usize; L] = std::array::from_fn(|l| x.j[l] as usize);
            let mut vn = [0.0f64; L];
            let mut dn = [0.0f64; L];
            {
                // one frame on every lane (dead lanes compute on stale, in-range values; ignored)
                // SAFETY (all get_unchecked below): live lanes have j < jn (checked above), dead lanes
                // j = 0 or an older in-range frame; schedule vectors have jn entries; gear < G1.
                let gear: [usize; L] =
                    std::array::from_fn(|l| unsafe { *self.sg.get_unchecked(ju[l]) } as usize);
                let tc: [f64; L] =
                    std::array::from_fn(|l| unsafe { *self.stc.get_unchecked(ju[l]) });
                let kk: [f64; L] =
                    std::array::from_fn(|l| unsafe { *self.sk.get_unchecked(ju[l]) });
                let gi: [usize; L] = std::array::from_fn(|l| l * G1 + gear[l]);
                macro_rules! gt {
                    ($t:ident) => {
                        std::array::from_fn::<f64, L, _>(|l| unsafe { *x.$t.get_unchecked(gi[l]) })
                    };
                }
                let (k_g, kdn_g, kef_g, kefdn_g, cgdn_g, cgup_g, vc_g, vcdn_g) = (
                    gt!(k),
                    gt!(k_dn),
                    gt!(kef),
                    gt!(kef_dn),
                    gt!(cg_dn),
                    gt!(cg_up),
                    gt!(vc),
                    gt!(vc_dn),
                );
                // NOS pool
                let mut using = [false; L];
                let mut armed = x.armed;
                let mut left = x.left;
                for l in 0..L {
                    if left[l] > 0.0f32 {
                        if armed[l] {
                            left[l] -= fdt;
                            using[l] = true;
                        } else if x.j[l] == self.arm_frame {
                            armed[l] = true;
                            left[l] -= fdt;
                            using[l] = true;
                        }
                    }
                }
                let ntq: [bool; L] = std::array::from_fn(|l| using[l] && left[l] > 0.0f32);
                let mut tq: [f64; L] = std::array::from_fn(|l| {
                    if ntq[l] {
                        x.tmax_nos[l]
                    } else {
                        self.tmax_plain
                    }
                });
                let mut cap: [f64; L] =
                    std::array::from_fn(|l| if using[l] { x.cap_use[l] } else { x.cap_n[l] });
                let mrb: [bool; L] = std::array::from_fn(|l| x.rb[l] && gear[l] >= 1);
                let v = x.v;
                if mrb.iter().any(|&b| b) {
                    let shift_now: [bool; L] =
                        std::array::from_fn(|l| gear[l] as i32 != x.gear_prev[l]);
                    let rlo_old = x.rpm_lo;
                    let rhi_old = x.rpm_hi;
                    let vlo_start = x.v_lo;
                    let (omx, omn) = (x.omx, x.omn);
                    // iv.nos_c_up / rlo_old (the scalar carry holds this same quotient)
                    let nos_old: [f64; L] = std::array::from_fn(|l| x.nos_c_up[l] / rlo_old[l]);
                    let mut ws_rpm_zero = [false; L];
                    let mut ws_rpm_hi = [0.0f64; L];
                    for l in 0..L {
                        if shift_now[l] {
                            let efs = (omx[l] * Q_UP
                                + (if x.ntq_prev[l] { nos_old[l] } else { 0.0 }))
                                * kef_g[l];
                            let gfl = if x.using_prev[l] {
                                x.gf_min[l]
                            } else {
                                x.gn[l]
                            };
                            let z = gfl > 0.0 && efs * (1.0 + 1e-5) <= gfl * (1.0 - 1e-5);
                            ws_rpm_zero[l] = z;
                            let mut gp = f64::INFINITY;
                            if x.gn[l] > 0.0 {
                                gp = x.gn[l];
                            }
                            if x.using_prev[l] && x.gx[l] > 0.0 && x.gx[l] < gp {
                                gp = x.gx[l];
                            }
                            let mut wh = 0.0f64;
                            if gp.is_finite() && efs > 0.0 {
                                wh = (efs / (gp * Q_DN)) * Q_UP - 1.0;
                                if wh < 0.0 {
                                    wh = 0.0;
                                }
                                wh = wh * (1.0 + 2e-6) + 1e-5;
                            }
                            ws_rpm_hi[l] = if z {
                                0.0
                            } else if wh < spin_max {
                                wh
                            } else {
                                spin_max
                            };
                        } else {
                            ws_rpm_zero[l] = x.ws_prev_zero[l];
                            ws_rpm_hi[l] = x.ws_hi_prev[l];
                        }
                    }
                    let rpm_lo: [f64; L] = std::array::from_fn(|l| {
                        let mut r =
                            x.rpm_lo[l] + kk[l] * (x.v_lo[l] * cgdn_g[l] - x.rpm_lo[l]) * 0.5;
                        if r > redline {
                            r = redline;
                        }
                        if r < idle {
                            r = idle;
                        }
                        r * (1.0 - 1e-6)
                    });
                    let rpm_hi: [f64; L] = std::array::from_fn(|l| {
                        if hi_on {
                            let mut rh = rhi_old[l] + kk[l] * (v[l] * cgup_g[l] - rhi_old[l]) * 0.5;
                            if rh > redline {
                                rh = redline;
                            }
                            if rh < idle {
                                rh = idle;
                            }
                            rh = rh * (1.0 + 1e-6) + 1e-3;
                            if !ws_rpm_zero[l] {
                                let rs = (rhi_old[l] + ws_rpm_hi[l] + 1.0) * (1.0 + 2e-6) + 1e-3;
                                if rs > rh {
                                    rh = rs;
                                }
                            }
                            rh
                        } else {
                            f64::INFINITY
                        }
                    });
                    let ilo = self.tq_idx_x(&rpm_lo);
                    let ihi = self.tq_idx_x(&rpm_hi);
                    let i0: [i32; L] = std::array::from_fn(|l| {
                        let a = ilo[l] - 1;
                        if a < 0 { 0 } else { a }
                    });
                    let i1: [i32; L] = std::array::from_fn(|l| {
                        if rpm_hi[l].is_finite() {
                            ihi[l] + 2
                        } else {
                            tqn1
                        }
                    });
                    let (pmx, pmn) = self.tq_range_x(&i0, &i1);
                    let mut tq2 = tq;
                    for l in 0..L {
                        let mut thi = pmx[l] * Q_UP;
                        if ntq[l] {
                            thi += x.nos_c_up[l] / rpm_lo[l];
                        }
                        if thi < tq2[l] {
                            tq2[l] = thi;
                        }
                    }
                    let mut cap2 = cap;
                    let mut cap_lo_f = x.cap_lo;
                    let mut wfz = [false; L];
                    let mut wfh = [0.0f64; L];
                    let mut v_lo2 = x.v_lo;
                    for l in 0..L {
                        if !mrb[l] {
                            continue;
                        }
                        let (gn, gx) = (x.gn[l], x.gx[l]);
                        let thr_hi = if !shift_now[l] && gear[l] >= 2 && kk[l] < 1.0 {
                            0.0
                        } else {
                            1.0
                        };
                        let ef_nos = if ntq[l] { nos_old[l] } else { 0.0 };
                        let ef_hi = (omx[l] * Q_UP + ef_nos) * kef_g[l] * thr_hi;
                        let gf_lo = if using[l] { x.gf_min[l] } else { gn };
                        let fake = x.fake_flag[l]
                            && (gear[l] == 1
                                || vlo_start[l] * self.mph_d * (1.0 - 1e-6) < x.first_gear_mph[l]);
                        let ws_final_zero = hi_on
                            && !fake
                            && gf_lo > 0.0
                            && ef_hi * (1.0 + 1e-5) <= gf_lo * (1.0 - 1e-5);
                        let mut ws_final_hi = 0.0f64;
                        let mut ws_final_lo = 0.0f64;
                        if !ws_final_zero {
                            let mut gp = f64::INFINITY;
                            if gn > 0.0 {
                                gp = gn;
                            }
                            if using[l] && gx > 0.0 && gx < gp {
                                gp = gx;
                            }
                            if gp.is_finite() && ef_hi > 0.0 {
                                ws_final_hi = (ef_hi / (gp * Q_DN)) * Q_UP - 1.0;
                                if ws_final_hi < 0.0 {
                                    ws_final_hi = 0.0;
                                }
                            }
                            if fake {
                                ws_final_hi += x.fake_spin_up[l];
                            }
                            if ws_final_hi < 0.0 {
                                ws_final_hi = 0.0;
                            }
                            ws_final_hi = ws_final_hi * (1.0 + 2e-6) + 1e-5;
                            if ws_final_hi > spin_max {
                                ws_final_hi = spin_max;
                            }
                            if gear[l] == 1 && v[l] <= vcdn_g[l] && thr_hi > 0.0 {
                                let all_grip_pos = (gn > 0.0) && (!using[l] || gx > 0.0);
                                let gf_hi_ws = if using[l] { x.gf_max[l] } else { gn };
                                let tlo_ws = omn[l] * Q_DN;
                                if all_grip_pos && gf_hi_ws > 0.0 && tlo_ws > 0.0 {
                                    let ef_lo = tlo_ws * kefdn_g[l] * thr_hi;
                                    ws_final_lo = (ef_lo / (gf_hi_ws * Q_UP)) * Q_DN - 1.0;
                                    if fake {
                                        ws_final_lo += x.fake_spin_dn[l];
                                    }
                                    if ws_final_lo < 0.0 {
                                        ws_final_lo = 0.0;
                                    }
                                    ws_final_lo = ws_final_lo * (1.0 - 3e-6) - 1e-5;
                                    if ws_final_lo < 0.0 {
                                        ws_final_lo = 0.0;
                                    }
                                    if ws_final_lo > spin_max {
                                        ws_final_lo = spin_max;
                                    }
                                }
                            }
                        }
                        if ws_final_zero {
                            let c_hi =
                                (if using[l] { x.gf_max[l] } else { gn }) * self.g0_up * Q_UP;
                            if c_hi < cap2[l] {
                                cap2[l] = c_hi;
                            }
                            cap_lo_f[l] = gf_lo * self.g0_dn * Q_DN;
                        } else if hi_on && ws_final_lo > 0.0 && ws_final_hi >= ws_final_lo {
                            let gu = self.grip_range_max(ws_final_lo, ws_final_hi);
                            let c_hi = (if using[l] { x.gf_max[l] } else { gn }) * Q_UP * gu;
                            if c_hi < cap2[l] {
                                cap2[l] = c_hi;
                            }
                        }
                        wfz[l] = ws_final_zero;
                        wfh[l] = ws_final_hi;
                    }
                    // lower speed bound (pessimistic step from the frame-start upper speed v)
                    for l in 0..L {
                        let mut ex = v[l] * inv150;
                        if ex < 0.0 {
                            ex = 0.0;
                        } else if ex > 1.0 {
                            ex = 1.0;
                        }
                        let rup = x.drag_up[l] * v[l] * v[l] + x.rolling_up[l] + ex * efric_up;
                        let nos_low = if x.nos_c_dn[l] >= 0.0 {
                            if rpm_hi[l].is_finite() && rpm_hi[l] > 1.0 {
                                (x.nos_c_dn[l] / rpm_hi[l]) * Q_DN
                            } else {
                                0.0
                            }
                        } else if rpm_lo[l] > 1.0 {
                            (x.nos_c_dn[l] / rpm_lo[l]) * Q_UP
                        } else {
                            x.nos_c_dn[l]
                        };
                        let mut tlo = pmn[l];
                        if ntq[l] {
                            tlo += nos_low;
                        }
                        let mut dlo = if tlo >= 0.0 {
                            tlo * Q_DN * kdn_g[l] * tc[l]
                        } else {
                            tlo * Q_UP * k_g[l] * tc[l]
                        };
                        if dlo > cap_lo_f[l] {
                            dlo = cap_lo_f[l];
                        }
                        let a_lo;
                        if v[l] <= vcdn_g[l] {
                            let net = dlo - rup;
                            a_lo = net
                                * (if net >= 0.0 {
                                    x.inv_heavy[l]
                                } else {
                                    x.inv_light[l]
                                });
                        } else {
                            let over_max = v[l] * cgup_g[l] - redline;
                            let mut fm = (over_max - 50.0) / 500.0;
                            fm = if fm < 0.0 {
                                0.0
                            } else if fm > 1.0 {
                                1.0
                            } else {
                                fm
                            };
                            fm = if fm > 0.0 { fm * Q_UP + 1e-7 } else { 0.0 };
                            if dlo >= 0.0 && fm == 0.0 {
                                a_lo = -rup * x.inv_light[l];
                            } else {
                                let a_norm = (dlo - rup)
                                    * (if (dlo - rup) >= 0.0 {
                                        x.inv_heavy[l]
                                    } else {
                                        x.inv_light[l]
                                    });
                                let a_over = -fm * self.overrev_acc - rup * x.inv_light[l];
                                a_lo = if a_norm < a_over { a_norm } else { a_over };
                            }
                        }
                        let mut vl = x.v_lo[l] + dt_f * a_lo;
                        if vl < 0.0 {
                            vl = 0.0;
                        }
                        vl = vl * (1.0 - 3e-7) - 1e-7;
                        if vl < 0.0 {
                            vl = 0.0;
                        }
                        v_lo2[l] = vl;
                    }
                    for l in 0..L {
                        if mrb[l] {
                            x.rpm_lo[l] = rpm_lo[l];
                            x.rpm_hi[l] = rpm_hi[l];
                            x.omx[l] = pmx[l];
                            x.omn[l] = pmn[l];
                            tq[l] = tq2[l];
                            cap[l] = cap2[l];
                            x.ws_prev_zero[l] = wfz[l];
                            x.ws_hi_prev[l] = wfh[l];
                            x.v_lo[l] = v_lo2[l];
                        }
                    }
                }
                // upper speed step
                for l in 0..L {
                    let mut dd = tq[l] * k_g[l] * tc[l];
                    if dd > cap[l] {
                        dd = cap[l];
                    }
                    let vc = vc_g[l];
                    let vl = v[l];
                    let mut w;
                    if vl >= ramp && vl <= vc {
                        let c = if using[l] { &x.ku[l] } else { &x.kn[l] };
                        let a0 = c[3] * dd - c[4] * x.rolling_lb[l];
                        w = if vl <= v150 {
                            F::fma(vl, F::fma(-c[0], vl, c[1]), a0)
                        } else {
                            F::fma(vl, F::fma(-c[0], vl, c[2]), a0 - c[5])
                        };
                        if w < 0.0 {
                            w = 0.0;
                        }
                    } else {
                        // fstep
                        let (inv_d, inv_r) = if using[l] {
                            (x.inv_use[l], x.inv_use_r[l])
                        } else {
                            (x.inv_m_norm[l], x.inv_m_norm_dn[l])
                        };
                        let mut d2 = dd;
                        if d2 > cap[l] {
                            d2 = cap[l];
                        }
                        let resist = |u: f64| -> f64 {
                            let drag = x.drag_lb[l] * u * u;
                            let mut rr = (u - 0.1) / (ramp - 0.1);
                            if rr < 0.0 {
                                rr = 0.0;
                            } else if rr > 1.0 {
                                rr = 1.0;
                            }
                            let mut ex = u * inv150;
                            if ex < 0.0 {
                                ex = 0.0;
                            }
                            if ex > 1.0 {
                                ex = 1.0;
                            }
                            drag + x.rolling_lb[l] * rr + ex * (self.car.efric_max as f64) * Q_DN
                        };
                        if vl <= vc {
                            w = vl + dt_f * (d2 * inv_d - resist(vl) * inv_r);
                        } else {
                            let a = vc + dt_f * (d2 * inv_d - resist(vc) * inv_r);
                            let b = vl - dt_f * resist(vl) * inv_r;
                            w = if a > b { a } else { b };
                        }
                        if w < 0.0 {
                            w = 0.0;
                        }
                        w *= V_RND;
                    }
                    vn[l] = w;
                    dn[l] = F::fma(w, dstep, x.d[l] * dgrow) + 1e-9;
                }
                let _ = efric_dn;
                for l in 0..L {
                    x.gear_prev[l] = gear[l] as i32;
                    x.using_prev[l] = using[l];
                    x.ntq_prev[l] = ntq[l];
                    x.armed[l] = armed[l];
                    x.left[l] = left[l];
                }
            }
            // frame end: exits, then advance
            for l in 0..L {
                if !live[l] {
                    continue;
                }
                frames += 1;
                let timer_prev = unsafe { *self.stimer.get_unchecked(ju[l]) } as f64;
                let jn = x.j[l] + 1;
                let (w, dnl, stop) = (vn[l], dn[l], x.stop_above[l]);
                let mut res: Option<f64> = None;
                if dnl > half && w > 0.0 {
                    res = Some(timer_prev + (half - x.d[l]) / w - TIME_SLACK);
                } else if timer_prev - TIME_SLACK > stop {
                    res = Some(timer_prev - TIME_SLACK);
                } else if abort_on
                    && (jn & 7) == 0
                    && w > 0.0
                    && timer_prev + (half - dnl) / w < stop - abort_margin
                {
                    res = Some(f64::NEG_INFINITY);
                } else if env_period > 0 && jn % env_period == 0 && w > 0.0 {
                    let s0 = jobs[x.job[l]].2;
                    let iv = jobs[x.job[l]].3;
                    let lb = self.envelope_cheap_lb(
                        x.fi[l], x.ti[l], &s0, w, dnl, jn, x.armed[l], x.left[l], &iv, stop,
                    );
                    if lb > stop {
                        self.stats.env_prunes += 1;
                        res = Some(lb);
                    }
                }
                match res {
                    Some(val) => {
                        out[x.job[l]] = val;
                        x.live[l] = false;
                        x.j[l] = 0;
                    }
                    None => {
                        x.v[l] = w;
                        x.d[l] = dnl;
                        x.j[l] = jn;
                    }
                }
            }
        }
        self.stats.rollout_frames += frames;
        self.fant_abort = saved;
    }

    /// `fantasy_x_impl` for this CPU (8 lanes; AVX-512F / AVX2 entry points let the lane loops
    /// use wide registers).  Same values on every path.
    /// Whether `fantasy_x` takes a SIMD frame (AVX-512 or AVX2) on this CPU.
    fn rollx_x512(&self) -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            // either SIMD frame (AVX-512 or AVX2); both run without the envelope check
            return !FORCE_SOFT_FMA.load(Ordering::Relaxed)
                && std::is_x86_feature_detected!("fma")
                && std::is_x86_feature_detected!("avx2")
                && rollx_simd();
        }
        #[allow(unreachable_code)]
        false
    }

    fn fantasy_x(&mut self, jobs: &[(usize, usize, State, NosIv, f64)], out: &mut [f64]) {
        #[cfg(target_arch = "x86_64")]
        {
            if !FORCE_SOFT_FMA.load(Ordering::Relaxed) && std::is_x86_feature_detected!("fma") {
                if std::is_x86_feature_detected!("avx512f")
                    && std::is_x86_feature_detected!("avx512vl")
                    && std::is_x86_feature_detected!("avx2")
                    && rollx_simd()
                    && !rollx_force_avx2()
                {
                    // SAFETY: the CPU supports AVX-512F/VL, AVX2 and FMA (checked above).
                    return unsafe { self.fantasy_x_avx512(jobs, out) };
                }
                if std::is_x86_feature_detected!("avx2") && rollx_simd() {
                    // SAFETY: the CPU supports AVX2 and FMA (checked above).
                    return unsafe { self.fantasy_x_avx2(jobs, out) };
                }
                if std::is_x86_feature_detected!("sse4.1") {
                    // SAFETY: the CPU supports FMA and SSE4.1 (checked above).
                    return unsafe { self.fantasy_x_fma(jobs, out) };
                }
            }
            return self.fantasy_x_impl::<SoftFma, 8>(jobs, out);
        }
        #[cfg(target_arch = "aarch64")]
        {
            if FORCE_SOFT_FMA.load(Ordering::Relaxed) {
                return self.fantasy_x_impl::<SoftFma, 8>(jobs, out);
            }
            return self.fantasy_x_impl::<HwFma, 8>(jobs, out);
        }
        #[allow(unreachable_code)]
        self.fantasy_x_impl::<SoftFma, 8>(jobs, out)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,avx512vl,avx2,fma,sse4.1")]
    fn fantasy_x_avx512(&mut self, jobs: &[(usize, usize, State, NosIv, f64)], out: &mut [f64]) {
        // SAFETY: this entry is only called after the AVX-512F/VL, AVX2 and FMA check.
        unsafe { self.fantasy_x512_run(jobs, out) }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma,sse4.1")]
    fn fantasy_x_avx2(&mut self, jobs: &[(usize, usize, State, NosIv, f64)], out: &mut [f64]) {
        // SAFETY: this entry is only called after the AVX2 and FMA check.
        unsafe { self.fantasy_x256_run(jobs, out) }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "fma,sse4.1")]
    fn fantasy_x_fma(&mut self, jobs: &[(usize, usize, State, NosIv, f64)], out: &mut [f64]) {
        self.fantasy_x_impl::<HwFma, 8>(jobs, out)
    }

    /// Test hook: every job's lane-parallel rollout value next to the scalar `fantasy_lb` value
    /// (tail off, prune-only exits on) for random interval jobs of this context.
    #[doc(hidden)]
    pub fn check_lane_rollouts(&mut self, seed: u64, count: usize, inc: f64) -> (usize, usize) {
        let mut rng = seed | 1;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let stop = if self.ctl.nos_frame >= 0 {
            self.ctl.nos_frame
        } else {
            -1
        };
        let mut jobs = Vec::new();
        while jobs.len() < count {
            let fi = (next() as usize) % self.nfd;
            let ti = (next() as usize) % self.ntp;
            let a = (next() as usize) % self.nnr;
            let b = a + (next() as usize) % (self.nnr - a);
            let nis: Vec<u8> = (a..=b).map(|k| k as u8).collect();
            let tn = self.compose_tune(fi, a, ti);
            let mut st = State::init(&self.car, &tn, &self.pre);
            if next() % 2 == 0 {
                self.run_to(&mut st, &tn, stop);
            }
            let iv = self.nos_interval(fi, &nis, 0, nis.len() - 1);
            let stop_above = inc + ((next() % 200) as f64 - 100.0) * 1e-3;
            jobs.push((fi, ti, st, iv, stop_above));
        }
        let mut lane = vec![0.0f64; jobs.len()];
        self.fantasy_x(&jobs, &mut lane);
        let saved = (self.use_tail, self.fant_abort, self.env_off);
        self.use_tail = false;
        self.fant_abort = fant_abort_margin().is_finite();
        self.env_off = self.rollx_x512();
        let mut same = 0;
        for (i, (fi, ti, st, iv, stop_above)) in jobs.iter().enumerate() {
            let s = self.fantasy_dispatch(*fi, *ti, st, iv, *stop_above);
            if s.to_bits() == lane[i].to_bits() {
                same += 1;
            } else {
                eprintln!("lane rollout mismatch job {i}: scalar {s} lane {}", lane[i]);
            }
        }
        (self.use_tail, self.fant_abort, self.env_off) = saved;
        (same, jobs.len())
    }
}

/// AVX-512F frame of the lane-parallel rollouts (2026-10-01aw): the per-lane loops of
/// `fantasy_x_impl` written with 8 x f64 vector operations.  Every lane performs the same IEEE
/// operations in the same order as the scalar frame (compares + blends for the branches and
/// the `if a > b` clamps, fused multiply-add only where the scalar code calls `F::fma`), so
/// values are bit-identical (golden test `lane_rollouts_match_scalar`).
/// The lane-rollout driver and frame, instantiated per instruction set with that module's
/// 8-lane helpers in scope (2026-10-01aw).  x86-64 only.
#[cfg(target_arch = "x86_64")]
macro_rules! rollx_impl {
    ($run:ident, $frame:ident, $idx:ident, $range:ident, $feat:literal) => {
        impl LineCtx {
            /// `tq_idx` per lane; NaN -> 0 like `as i32`.
            #[inline(always)]
            unsafe fn $idx(&self, rpm: V) -> I {
                unsafe {
                    let top = sp((self.tq_n - 1) as f64);
                    let mut x = mul(sub(rpm, sp(self.idle_d)), sp(self.tq_scale));
                    x = sel(lt(x, sp(0.0)), sp(0.0), sel(gt(x, top), top, x));
                    // NaN -> 0 (Rust's saturating `as i32`); every other value is in [0, top]
                    x = sel(unord(x), sp(0.0), x);
                    cvtt(x)
                }
            }

            /// `tq_range` per lane.
            #[inline(always)]
            unsafe fn $range(&self, lo: I, hi: I) -> (V, V) {
                unsafe {
                    let n1 = isp(self.tq_n as i32 - 1);
                    let a = imax(lo, isp(0));
                    let mut b = imin(hi, n1);
                    b = imax(b, a);
                    // k = floor(log2(b - a + 1)) (exact: from the exponent of the converted float)
                    let cnt = iadd(isub(b, a), isp(1));
                    let k = ilog2(cnt);
                    let row = imullo(k, isp(self.tq_n as i32));
                    let i0 = iadd(row, a);
                    let pw = isllv(isp(1), k);
                    let i1 = isub(iadd(iadd(row, b), isp(1)), pw);
                    let x0 = gi(self.tq_smx.as_ptr(), i0);
                    let x1 = gi(self.tq_smx.as_ptr(), i1);
                    let y0 = gi(self.tq_smn.as_ptr(), i0);
                    let y1 = gi(self.tq_smn.as_ptr(), i1);
                    (sel(gt(x0, x1), x0, x1), sel(lt(y0, y1), y0, y1))
                }
            }

            /// One frame of every lane (see `fantasy_x_impl`); exits are handled by the caller from
            /// the returned (vn, dn) and the updated state.
            /// Lane-parallel rollouts (see `fantasy_x_impl`) with the AVX-512 frame: refill dead
            /// lanes, then one frame of every live lane including its loop condition and exits.
            /// No envelope check here: with this frame a rollout frame costs a fraction of one, and
            /// the check no longer pays (certificate bench 10.2 s without, 11.2 s every 32 frames).
            #[target_feature(enable = $feat)]
            pub(super) unsafe fn $run(
                &mut self,
                jobs: &[(usize, usize, State, NosIv, f64)],
                out: &mut [f64],
            ) {
                unsafe {
                    let saved = self.fant_abort;
                    self.fant_abort = fant_abort_margin().is_finite();
                    let sg32: Vec<i32> = self.sg.iter().map(|&g| g as i32).collect();
                    let mut x = RollX::<8>::new();
                    let mut next = 0usize;
                    let mut frames = 0i64;
                    loop {
                        let mut dead = !x.m_live;
                        while dead != 0 && next < jobs.len() {
                            let l = dead.trailing_zeros() as usize;
                            let (fi, ti, s0, iv, stop) = &jobs[next];
                            match self.roll_init(*fi, *ti, s0, iv, *stop, false) {
                                Ok(r) => {
                                    self.rollx_load(&mut x, l, next, &r);
                                    dead &= !(1u8 << l);
                                }
                                Err(v) => out[next] = v,
                            }
                            next += 1;
                        }
                        if x.m_live == 0 {
                            break;
                        }
                        frames += x.m_live.count_ones() as i64;
                        self.$frame(&mut x, &sg32, out);
                    }
                    // frames counted include lanes that ended on their loop condition (not stepped)
                    self.stats.rollout_frames += frames;
                    self.fant_abort = saved;
                }
            }

            #[target_feature(enable = $feat)]
            unsafe fn $frame(&mut self, x: &mut RollX<8>, sg32: &[i32], out: &mut [f64]) {
                unsafe {
                    // frame loop condition (scalar `roll_step` head): j < jn && st_t[j] < max_time
                    let live_in: M = mfrom(x.m_live);
                    let ju0 = ild(&x.j);
                    let in_rng: M = live_in & icgt(isp(self.jn), ju0);
                    let stt = gim(sp(f64::INFINITY), in_rng, self.st_t.as_ptr(), ju0);
                    let live: M = in_rng & lt(stt, sp(self.max_time));
                    let mut ended = mbits(live_in & !live);
                    while ended != 0 {
                        let l = ended.trailing_zeros() as usize;
                        ended &= ended - 1;
                        out[x.job[l]] = f64::INFINITY;
                        x.j[l] = 0;
                    }
                    x.m_live = mbits(live);
                    if !any(live) {
                        return;
                    }
                    let dt = sp(self.car.dt as f64);
                    let q_up = sp(Q_UP);
                    let q_dn = sp(Q_DN);
                    let zero = sp(0.0);
                    let one = sp(1.0);
                    let inf = sp(f64::INFINITY);
                    let spin_max = sp(self.car.spin_max as f64);
                    let redline = sp(self.redline_d);
                    let idle = sp(self.idle_d);
                    let inv150 = sp(self.car.inv150 as f64);
                    let hi_on = self.rpm_hi_on;
                    let ju = izero_unless(live, ju0);
                    let gear = gi32(sg32.as_ptr(), ju);
                    let tc = gi(self.stc.as_ptr(), ju);
                    let kk = gi(self.sk.as_ptr(), ju);
                    // per-lane gear-table values, cached per lane and refreshed only when its gear
                    // changes (the same table entries a gather would read)
                    let mut chg = mbits(live & !iceq(gear, ild(&x.cgear)));
                    if chg != 0 {
                        let mut ga = [0i32; 8];
                        ist(&mut ga, gear);
                        while chg != 0 {
                            let l = chg.trailing_zeros() as usize;
                            chg &= chg - 1;
                            let o = l * G1 + ga[l] as usize;
                            x.cgear[l] = ga[l];
                            x.c_k[l] = x.k[o];
                            x.c_kdn[l] = x.k_dn[o];
                            x.c_kef[l] = x.kef[o];
                            x.c_kefdn[l] = x.kef_dn[o];
                            x.c_cgdn[l] = x.cg_dn[o];
                            x.c_cgup[l] = x.cg_up[o];
                            x.c_vc[l] = x.vc[o];
                            x.c_vcdn[l] = x.vc_dn[o];
                        }
                    }
                    let k_g = ld(&x.c_k);
                    let kdn_g = ld(&x.c_kdn);
                    let kef_g = ld(&x.c_kef);
                    let kefdn_g = ld(&x.c_kefdn);
                    let cgdn_g = ld(&x.c_cgdn);
                    let cgup_g = ld(&x.c_cgup);
                    let vc_g = ld(&x.c_vc);
                    let vcdn_g = ld(&x.c_vcdn);
                    // gear masks
                    let g_ge1: M = icgt(gear, isp(0));
                    let g_ge2: M = icgt(gear, isp(1));
                    let g_eq1: M = iceq(gear, isp(1));
                    let gp_prev = ild(&x.gear_prev);
                    let shift_now: M = !iceq(gear, gp_prev);
                    // NOS pool (f32 like the scalar frame)
                    let left0 = fld(&x.left);
                    let armed0 = mfrom(x.m_armed);
                    let pos: M = fgt0(left0);
                    let arm_now: M = !armed0 & iceq(ju, isp(self.arm_frame));
                    let using: M = pos & (armed0 | arm_now);
                    let armed1: M = armed0 | (pos & arm_now);
                    let left1 = fsel(using, fsub(left0, fsp(self.car.dt)), left0);
                    let ntq: M = using & fgt0(left1);
                    fst(&mut x.left, left1);
                    x.m_armed = mbits((armed1 & live) | (armed0 & !live));
                    let mut tq = sel(ntq, ld(&x.tmax_nos), sp(self.tmax_plain));
                    let mut cap = sel(using, ld(&x.cap_use), ld(&x.cap_n));
                    let mrb: M = mfrom(x.m_rb) & g_ge1 & live;
                    let v = ld(&x.v);
                    let gn = ld(&x.gn);
                    let gx = ld(&x.gx);
                    let gf_min = ld(&x.gf_min);
                    let gf_max = ld(&x.gf_max);
                    let using_prev = mfrom(x.m_up);
                    if any(mrb) {
                        let rlo_old = ld(&x.rpm_lo);
                        let rhi_old = ld(&x.rpm_hi);
                        let vlo_start = ld(&x.v_lo);
                        let omx = ld(&x.omx);
                        let omn = ld(&x.omn);
                        let nos_c_up = ld(&x.nos_c_up);
                        let ntq_prev = mfrom(x.m_ntqp);
                        // (divisions only where some lane needs them: an unused quotient never
                        // reaches a committed value)
                        let nos_old = if any(ntq | ntq_prev) {
                            div(nos_c_up, rlo_old)
                        } else {
                            zero
                        };
                        // wheelspin seen by the rpm update
                        let (z, whx): (M, V) = if any(shift_now & mrb) {
                            let efs = mul(add(mul(omx, q_up), sel(ntq_prev, nos_old, zero)), kef_g);
                            let gfl = sel(using_prev, gf_min, gn);
                            let z: M = gt(gfl, zero)
                                & le(mul(efs, sp(1.0 + 1e-5)), mul(gfl, sp(1.0 - 1e-5)));
                            let mut gp = sel(gt(gn, zero), gn, inf);
                            gp = sel(using_prev & gt(gx, zero) & lt(gx, gp), gx, gp);
                            let mut wh = sub(mul(div(efs, mul(gp, q_dn)), q_up), one);
                            wh = floor_at(wh, zero);
                            wh = add(mul(wh, sp(1.0 + 2e-6)), sp(1e-5));
                            wh = sel(finite(gp) & gt(efs, zero), wh, zero);
                            (z, sel(lt(wh, spin_max), wh, spin_max))
                        } else {
                            (mnone(), zero)
                        };
                        let wpz0 = mfrom(x.m_wpz);
                        let ws_rpm_zero: M = (shift_now & z) | (!shift_now & wpz0);
                        let ws_rpm_hi = sel(shift_now, sel(z, zero, whx), ld(&x.ws_hi_prev));
                        // rpm bounds
                        let v_lo0 = ld(&x.v_lo);
                        let mut r = add(
                            rlo_old,
                            mul(mul(kk, sub(mul(v_lo0, cgdn_g), rlo_old)), sp(0.5)),
                        );
                        r = cap_at(r, redline);
                        r = floor_at(r, idle);
                        let rpm_lo = mul(r, sp(1.0 - 1e-6));
                        let rpm_hi = if hi_on {
                            let mut rh =
                                add(rhi_old, mul(mul(kk, sub(mul(v, cgup_g), rhi_old)), sp(0.5)));
                            rh = cap_at(rh, redline);
                            rh = floor_at(rh, idle);
                            rh = add(mul(rh, sp(1.0 + 1e-6)), sp(1e-3));
                            let rs = add(
                                mul(add(add(rhi_old, ws_rpm_hi), one), sp(1.0 + 2e-6)),
                                sp(1e-3),
                            );
                            sel(!ws_rpm_zero & gt(rs, rh), rs, rh)
                        } else {
                            inf
                        };
                        let ilo = self.$idx(rpm_lo);
                        let ihi = self.$idx(rpm_hi);
                        let i0 = imax(isub(ilo, isp(1)), isp(0));
                        let hi_fin = finite(rpm_hi);
                        let i1 = isel(hi_fin, iadd(ihi, isp(2)), isp(self.tq_n as i32 - 1));
                        let (pmx, pmn) = self.$range(i0, i1);
                        let mut thi = mul(pmx, q_up);
                        if any(ntq) {
                            thi = sel(ntq, add(thi, div(nos_c_up, rpm_lo)), thi);
                        }
                        let tq2 = sel(lt(thi, tq), thi, tq);
                        // this frame's final wheelspin
                        let thr0: M = !shift_now & g_ge2 & lt(kk, one);
                        let thr_hi = sel(thr0, zero, one);
                        let ef_nos = sel(ntq, nos_old, zero);
                        let ef_hi = mul(mul(add(mul(omx, q_up), ef_nos), kef_g), thr_hi);
                        let gf_lo = sel(using, gf_min, gn);
                        let fake: M = mfrom(x.m_fake)
                            & (g_eq1
                                | lt(
                                    mul(mul(vlo_start, sp(self.mph_d)), sp(1.0 - 1e-6)),
                                    ld(&x.first_gear_mph),
                                ));
                        let wfz: M = if hi_on {
                            !fake
                                & gt(gf_lo, zero)
                                & le(mul(ef_hi, sp(1.0 + 1e-5)), mul(gf_lo, sp(1.0 - 1e-5)))
                        } else {
                            mnone()
                        };
                        let h = if any(mrb & !wfz) {
                            let mut gp2 = sel(gt(gn, zero), gn, inf);
                            gp2 = sel(using & gt(gx, zero) & lt(gx, gp2), gx, gp2);
                            let mut h = sub(mul(div(ef_hi, mul(gp2, q_dn)), q_up), one);
                            h = floor_at(h, zero);
                            h = sel(finite(gp2) & gt(ef_hi, zero), h, zero);
                            h = sel(fake, add(h, ld(&x.fake_spin_up)), h);
                            h = floor_at(h, zero);
                            h = add(mul(h, sp(1.0 + 2e-6)), sp(1e-5));
                            cap_at(h, spin_max)
                        } else {
                            zero
                        };
                        let clo: M = g_eq1 & le(v, vcdn_g) & gt(thr_hi, zero);
                        let lo = if any(clo & mrb & !wfz) {
                            let agp: M = gt(gn, zero) & (!using | gt(gx, zero));
                            let gfhw = sel(using, gf_max, gn);
                            let tlo_ws = mul(omn, q_dn);
                            let c2: M = agp & gt(gfhw, zero) & gt(tlo_ws, zero);
                            let ef_lo = mul(mul(tlo_ws, kefdn_g), thr_hi);
                            let mut lo = sub(mul(div(ef_lo, mul(gfhw, q_up)), q_dn), one);
                            lo = sel(fake, add(lo, ld(&x.fake_spin_dn)), lo);
                            lo = floor_at(lo, zero);
                            lo = sub(mul(lo, sp(1.0 - 3e-6)), sp(1e-5));
                            lo = floor_at(lo, zero);
                            lo = cap_at(lo, spin_max);
                            sel(clo & c2, lo, zero)
                        } else {
                            zero
                        };
                        let wfh = sel(wfz, zero, h);
                        let wfl = sel(wfz, zero, lo);
                        let chi_z = mul(mul(sel(using, gf_max, gn), sp(self.g0_up)), q_up);
                        let mut cap2 = sel(wfz & lt(chi_z, cap), chi_z, cap);
                        let cap_lo_f =
                            sel(wfz, mul(mul(gf_lo, sp(self.g0_dn)), q_dn), ld(&x.cap_lo));
                        let grip_m: M = if hi_on {
                            mrb & !wfz & gt(wfl, zero) & ge(wfh, wfl)
                        } else {
                            mnone()
                        };
                        if any(grip_m) {
                            let mut c2a = [0.0f64; 8];
                            st(&mut c2a, cap2);
                            let mut wla = [0.0f64; 8];
                            let mut wha = [0.0f64; 8];
                            st(&mut wla, wfl);
                            st(&mut wha, wfh);
                            let mut gm = mbits(grip_m);
                            while gm != 0 {
                                let l = gm.trailing_zeros() as usize;
                                gm &= gm - 1;
                                let gu = self.grip_range_max(wla[l], wha[l]);
                                let c_hi = (if (mbits(using) >> l) & 1 != 0 {
                                    x.gf_max[l]
                                } else {
                                    x.gn[l]
                                }) * Q_UP
                                    * gu;
                                if c_hi < c2a[l] {
                                    c2a[l] = c_hi;
                                }
                            }
                            cap2 = ld(&c2a);
                        }
                        // lower speed bound
                        let mut ex = mul(v, inv150);
                        ex = sel(lt(ex, zero), zero, sel(gt(ex, one), one, ex));
                        let rup = add(
                            add(mul(mul(ld(&x.drag_up), v), v), ld(&x.rolling_up)),
                            mul(ex, sp((self.car.efric_max as f64) * Q_UP)),
                        );
                        let tlo = if any(ntq) {
                            let nos_c_dn = ld(&x.nos_c_dn);
                            let nl_pos = sel(
                                hi_fin & gt(rpm_hi, one),
                                mul(div(nos_c_dn, rpm_hi), q_dn),
                                zero,
                            );
                            let nl_neg =
                                sel(gt(rpm_lo, one), mul(div(nos_c_dn, rpm_lo), q_up), nos_c_dn);
                            let nos_low = sel(ge(nos_c_dn, zero), nl_pos, nl_neg);
                            sel(ntq, add(pmn, nos_low), pmn)
                        } else {
                            pmn
                        };
                        let mut dlo = sel(
                            ge(tlo, zero),
                            mul(mul(mul(tlo, q_dn), kdn_g), tc),
                            mul(mul(mul(tlo, q_up), k_g), tc),
                        );
                        dlo = cap_at(dlo, cap_lo_f);
                        let inv_heavy = ld(&x.inv_heavy);
                        let inv_light = ld(&x.inv_light);
                        let net = sub(dlo, rup);
                        let a_a = mul(net, sel(ge(net, zero), inv_heavy, inv_light));
                        let branch_a: M = le(v, vcdn_g);
                        let a_lo = if any(mrb & !branch_a) {
                            let over = sub(mul(v, cgup_g), redline);
                            let mut fm = div(sub(over, sp(50.0)), sp(500.0));
                            fm = sel(lt(fm, zero), zero, sel(gt(fm, one), one, fm));
                            fm = sel(gt(fm, zero), add(mul(fm, q_up), sp(1e-7)), zero);
                            let zb: M = ge(dlo, zero) & eqv(fm, zero);
                            let a_b1 = mul(neg(rup), inv_light);
                            let a_norm = mul(net, sel(ge(net, zero), inv_heavy, inv_light));
                            let a_over =
                                sub(mul(neg(fm), sp(self.overrev_acc)), mul(rup, inv_light));
                            let a_b2 = sel(lt(a_norm, a_over), a_norm, a_over);
                            let a_b = sel(zb, a_b1, a_b2);
                            sel(branch_a, a_a, a_b)
                        } else {
                            a_a
                        };
                        let mut vl = add(v_lo0, mul(dt, a_lo));
                        vl = floor_at(vl, zero);
                        vl = sub(mul(vl, sp(1.0 - 3e-7)), sp(1e-7));
                        vl = floor_at(vl, zero);
                        // commit the rb lanes
                        let mut t8 = [0.0f64; 8];
                        st(&mut t8, sel(mrb, rpm_lo, rlo_old));
                        x.rpm_lo = t8;
                        st(&mut t8, sel(mrb, rpm_hi, rhi_old));
                        x.rpm_hi = t8;
                        st(&mut t8, sel(mrb, pmx, omx));
                        x.omx = t8;
                        st(&mut t8, sel(mrb, pmn, omn));
                        x.omn = t8;
                        st(&mut t8, sel(mrb, wfh, ld(&x.ws_hi_prev)));
                        x.ws_hi_prev = t8;
                        st(&mut t8, sel(mrb, vl, v_lo0));
                        x.v_lo = t8;
                        let wpz1 = (mrb & wfz) | (!mrb & wpz0);
                        x.m_wpz = mbits(wpz1);
                        tq = sel(mrb, tq2, tq);
                        cap = sel(mrb, cap2, cap);
                    }
                    // upper speed step
                    let mut dd = mul(mul(tq, k_g), tc);
                    dd = cap_at(dd, cap);
                    let ramp = sp(self.roll_ramp_hi);
                    let fast: M = ge(v, ramp) & le(v, vc_g);
                    let ub = mbits(using);
                    let mut cf = [[0.0f64; 8]; 6];
                    for l in 0..8 {
                        let c = if (ub >> l) & 1 != 0 {
                            &x.ku[l]
                        } else {
                            &x.kn[l]
                        };
                        for q in 0..6 {
                            cf[q][l] = c[q];
                        }
                    }
                    let (c0, c1, c2c, c3, c4, c5) = (
                        ld(&cf[0]),
                        ld(&cf[1]),
                        ld(&cf[2]),
                        ld(&cf[3]),
                        ld(&cf[4]),
                        ld(&cf[5]),
                    );
                    let rolling_lb = ld(&x.rolling_lb);
                    let a0 = sub(mul(c3, dd), mul(c4, rolling_lb));
                    let v150 = sp(1.0 / (self.car.inv150 as f64));
                    let vf1 = fma(v, fma(neg(c0), v, c1), a0);
                    let vf2 = fma(v, fma(neg(c0), v, c2c), sub(a0, c5));
                    let mut vf = sel(le(v, v150), vf1, vf2);
                    vf = floor_at(vf, zero);
                    // fstep
                    let inv_d = sel(using, ld(&x.inv_use), ld(&x.inv_m_norm));
                    let inv_r = sel(using, ld(&x.inv_use_r), ld(&x.inv_m_norm_dn));
                    let d2 = cap_at(dd, cap);
                    let drag_lb = ld(&x.drag_lb);
                    let efr = sp(self.car.efric_max as f64);
                    let resist = |u: V| -> V {
                        let drag = mul(mul(drag_lb, u), u);
                        let mut rr = div(sub(u, sp(0.1)), sp(self.roll_ramp_hi - 0.1));
                        rr = sel(lt(rr, zero), zero, sel(gt(rr, one), one, rr));
                        let mut e = mul(u, inv150);
                        e = floor_at(e, zero);
                        e = cap_at(e, one);
                        add(add(drag, mul(rolling_lb, rr)), mul(mul(e, efr), q_dn))
                    };
                    let vn = if any(!fast & live) {
                        let rv = resist(v);
                        let w1 = add(v, mul(dt, sub(mul(d2, inv_d), mul(rv, inv_r))));
                        let slow_hi: M = !le(v, vc_g);
                        let mut ws = if any(slow_hi & !fast & live) {
                            let wa =
                                add(vc_g, mul(dt, sub(mul(d2, inv_d), mul(resist(vc_g), inv_r))));
                            let wb = sub(v, mul(mul(dt, rv), inv_r));
                            sel(le(v, vc_g), w1, sel(gt(wa, wb), wa, wb))
                        } else {
                            w1
                        };
                        ws = floor_at(ws, zero);
                        ws = mul(ws, sp(V_RND));
                        sel(fast, vf, ws)
                    } else {
                        vf
                    };
                    let d0 = ld(&x.d);
                    let dn = add(
                        fma(vn, sp(self.car.dt as f64 * V_RND), mul(d0, sp(1.0 + D_RND))),
                        sp(1e-9),
                    );
                    ist(&mut x.gear_prev, isel(live, gear, gp_prev));
                    x.m_up = mbits((using & live) | (using_prev & !live));
                    x.m_ntqp = mbits((ntq & live) | (mfrom(x.m_ntqp) & !live));
                    // exits (scalar `roll_step` tail, in its order)
                    let timer_prev = gf32(self.stimer.as_ptr(), ju);
                    let jn1 = iadd(ju, isp(1));
                    let half = sp(self.target);
                    let stop = ld(&x.stop_above);
                    let vpos: M = gt(vn, zero);
                    let e1: M = live & gt(dn, half) & vpos;
                    let val1 = sub(add(timer_prev, div(sub(half, d0), vn)), sp(TIME_SLACK));
                    let tp_s = sub(timer_prev, sp(TIME_SLACK));
                    let e2: M = live & !e1 & gt(tp_s, stop);
                    let margin = fant_abort_margin();
                    let mut e3: M = mnone();
                    if self.fant_abort {
                        let at8: M = iceq(iand(jn1, isp(7)), isp(0));
                        let cand: M = live & !e1 & !e2 & at8 & vpos;
                        if any(cand) {
                            let proj = add(timer_prev, div(sub(half, dn), vn));
                            e3 = cand & lt(proj, sub(stop, sp(margin)));
                        }
                    }
                    let exits: M = e1 | e2 | e3;
                    if any(exits) {
                        let vals = sel(e1, val1, sel(e2, tp_s, sp(f64::NEG_INFINITY)));
                        let mut va = [0.0f64; 8];
                        st(&mut va, vals);
                        let mut m = mbits(exits);
                        while m != 0 {
                            let l = m.trailing_zeros() as usize;
                            m &= m - 1;
                            out[x.job[l]] = va[l];
                        }
                    }
                    let cont: M = live & !exits;
                    let mut t8 = [0.0f64; 8];
                    st(&mut t8, sel(cont, vn, v));
                    x.v = t8;
                    st(&mut t8, sel(cont, dn, d0));
                    x.d = t8;
                    ist(&mut x.j, izero_unless(cont, jn1));
                    x.m_live = mbits(cont);
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
mod x512 {
    use super::*;
    use std::arch::x86_64::*;

    type V = __m512d;
    type M = __mmask8;

    #[inline(always)]
    unsafe fn ld(a: &[f64; 8]) -> V {
        unsafe { _mm512_loadu_pd(a.as_ptr()) }
    }
    #[inline(always)]
    unsafe fn st(a: &mut [f64; 8], v: V) {
        unsafe { _mm512_storeu_pd(a.as_mut_ptr(), v) }
    }
    #[inline(always)]
    unsafe fn sp(x: f64) -> V {
        unsafe { _mm512_set1_pd(x) }
    }
    #[inline(always)]
    unsafe fn add(a: V, b: V) -> V {
        unsafe { _mm512_add_pd(a, b) }
    }
    #[inline(always)]
    unsafe fn sub(a: V, b: V) -> V {
        unsafe { _mm512_sub_pd(a, b) }
    }
    #[inline(always)]
    unsafe fn mul(a: V, b: V) -> V {
        unsafe { _mm512_mul_pd(a, b) }
    }
    #[inline(always)]
    unsafe fn div(a: V, b: V) -> V {
        unsafe { _mm512_div_pd(a, b) }
    }
    #[inline(always)]
    unsafe fn neg(a: V) -> V {
        unsafe {
            _mm512_castsi512_pd(_mm512_xor_si512(
                _mm512_castpd_si512(a),
                _mm512_set1_epi64(i64::MIN),
            ))
        }
    }
    #[inline(always)]
    unsafe fn lt(a: V, b: V) -> M {
        unsafe { _mm512_cmp_pd_mask::<_CMP_LT_OQ>(a, b) }
    }
    #[inline(always)]
    unsafe fn le(a: V, b: V) -> M {
        unsafe { _mm512_cmp_pd_mask::<_CMP_LE_OQ>(a, b) }
    }
    #[inline(always)]
    unsafe fn gt(a: V, b: V) -> M {
        unsafe { _mm512_cmp_pd_mask::<_CMP_GT_OQ>(a, b) }
    }
    #[inline(always)]
    unsafe fn ge(a: V, b: V) -> M {
        unsafe { _mm512_cmp_pd_mask::<_CMP_GE_OQ>(a, b) }
    }
    #[inline(always)]
    unsafe fn eqv(a: V, b: V) -> M {
        unsafe { _mm512_cmp_pd_mask::<_CMP_EQ_OQ>(a, b) }
    }
    /// finite (not inf, not NaN): |x| < inf
    #[inline(always)]
    unsafe fn finite(a: V) -> M {
        unsafe {
            let abs = _mm512_castsi512_pd(_mm512_and_si512(
                _mm512_castpd_si512(a),
                _mm512_set1_epi64(i64::MAX),
            ));
            _mm512_cmp_pd_mask::<_CMP_LT_OQ>(abs, _mm512_set1_pd(f64::INFINITY))
        }
    }
    /// m ? a : b
    #[inline(always)]
    unsafe fn sel(m: M, a: V, b: V) -> V {
        unsafe { _mm512_mask_blend_pd(m, b, a) }
    }
    /// `if x < lo { lo } else { x }` (NaN kept)
    #[inline(always)]
    unsafe fn floor_at(x: V, lo: V) -> V {
        unsafe { sel(lt(x, lo), lo, x) }
    }
    /// `if x > hi { hi } else { x }` (NaN kept)
    #[inline(always)]
    unsafe fn cap_at(x: V, hi: V) -> V {
        unsafe { sel(gt(x, hi), hi, x) }
    }
    #[inline(always)]
    unsafe fn gi(base: *const f64, idx: __m256i) -> V {
        unsafe { _mm512_i32gather_pd::<8>(idx, base as *const u8 as *const f64) }
    }

    type I = __m256i;
    type F = __m256;
    #[inline(always)]
    unsafe fn fma(a: V, b: V, c: V) -> V {
        unsafe { _mm512_fmadd_pd(a, b, c) }
    }
    #[inline(always)]
    unsafe fn unord(a: V) -> M {
        unsafe { _mm512_cmp_pd_mask::<_CMP_UNORD_Q>(a, a) }
    }
    /// truncating f64 -> i32 (callers guarantee the range)
    #[inline(always)]
    unsafe fn cvtt(a: V) -> I {
        unsafe { _mm512_cvttpd_epi32(a) }
    }
    #[inline(always)]
    unsafe fn gim(src: V, m: M, base: *const f64, idx: I) -> V {
        unsafe { _mm512_mask_i32gather_pd::<8>(src, m, idx, base as *const u8 as *const f64) }
    }
    #[inline(always)]
    unsafe fn gf32(base: *const f32, idx: I) -> V {
        unsafe { _mm512_cvtps_pd(_mm256_i32gather_ps::<4>(base, idx)) }
    }
    #[inline(always)]
    unsafe fn icgt(a: I, b: I) -> M {
        unsafe { _mm256_cmpgt_epi32_mask(a, b) }
    }
    #[inline(always)]
    unsafe fn iceq(a: I, b: I) -> M {
        unsafe { _mm256_cmpeq_epi32_mask(a, b) }
    }
    /// m ? a : b
    #[inline(always)]
    unsafe fn isel(m: M, a: I, b: I) -> I {
        unsafe { _mm256_mask_blend_epi32(m, b, a) }
    }
    #[inline(always)]
    unsafe fn izero_unless(m: M, a: I) -> I {
        unsafe { _mm256_maskz_mov_epi32(m, a) }
    }
    #[inline(always)]
    unsafe fn fgt0(a: F) -> M {
        unsafe { _mm256_cmp_ps_mask::<_CMP_GT_OQ>(a, _mm256_setzero_ps()) }
    }
    /// m ? a : b
    #[inline(always)]
    unsafe fn fsel(m: M, a: F, b: F) -> F {
        unsafe { _mm256_mask_blend_ps(m, b, a) }
    }

    #[inline(always)]
    unsafe fn ild(a: &[i32; 8]) -> I {
        unsafe { _mm256_loadu_si256(a.as_ptr() as *const __m256i) }
    }
    #[inline(always)]
    unsafe fn ist(a: &mut [i32; 8], v: I) {
        unsafe { _mm256_storeu_si256(a.as_mut_ptr() as *mut __m256i, v) }
    }
    #[inline(always)]
    unsafe fn isp(x: i32) -> I {
        unsafe { _mm256_set1_epi32(x) }
    }
    #[inline(always)]
    unsafe fn iadd(a: I, b: I) -> I {
        unsafe { _mm256_add_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn isub(a: I, b: I) -> I {
        unsafe { _mm256_sub_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn imax(a: I, b: I) -> I {
        unsafe { _mm256_max_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn imin(a: I, b: I) -> I {
        unsafe { _mm256_min_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn imullo(a: I, b: I) -> I {
        unsafe { _mm256_mullo_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn isllv(a: I, b: I) -> I {
        unsafe { _mm256_sllv_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn iand(a: I, b: I) -> I {
        unsafe { _mm256_and_si256(a, b) }
    }
    /// floor(log2(x)) for 1 <= x < 2^24: the exponent of the exactly converted binary32
    #[inline(always)]
    unsafe fn ilog2(x: I) -> I {
        unsafe {
            _mm256_sub_epi32(
                _mm256_srli_epi32::<23>(_mm256_castps_si256(_mm256_cvtepi32_ps(x))),
                _mm256_set1_epi32(127),
            )
        }
    }
    #[inline(always)]
    unsafe fn gi32(base: *const i32, idx: I) -> I {
        unsafe { _mm256_i32gather_epi32::<4>(base, idx) }
    }
    #[inline(always)]
    unsafe fn fld(a: &[f32; 8]) -> F {
        unsafe { _mm256_loadu_ps(a.as_ptr()) }
    }
    #[inline(always)]
    unsafe fn fst(a: &mut [f32; 8], v: F) {
        unsafe { _mm256_storeu_ps(a.as_mut_ptr(), v) }
    }
    #[inline(always)]
    unsafe fn fsp(x: f32) -> F {
        unsafe { _mm256_set1_ps(x) }
    }
    #[inline(always)]
    unsafe fn fsub(a: F, b: F) -> F {
        unsafe { _mm256_sub_ps(a, b) }
    }

    #[inline(always)]
    fn mfrom(b: u8) -> M {
        b
    }
    #[inline(always)]
    fn mbits(m: M) -> u8 {
        m
    }
    #[inline(always)]
    fn any(m: M) -> bool {
        m != 0
    }
    #[inline(always)]
    fn mnone() -> M {
        0
    }

    rollx_impl!(
        fantasy_x512_run,
        rollx_frame512,
        tq_idx512,
        tq_range512,
        "avx512f,avx512vl,avx2,fma"
    );
}

/// AVX2 + FMA instance of the lane-rollout frame (2026-10-01aw): 8 lanes as two 4 x f64 halves,
/// lane masks as 4 x 64-bit vector masks (bit masks only at the loop boundaries).  Same operations per
/// lane as the scalar frame, so the same values (golden test `lane_rollouts_match_scalar`).
#[cfg(target_arch = "x86_64")]
mod x256 {
    use super::*;
    use std::arch::x86_64::*;

    #[derive(Clone, Copy)]
    struct V([__m256d; 2]);
    /// lane mask: two 4 x 64-bit all-ones / all-zeros vectors
    #[derive(Clone, Copy)]
    struct M([__m256d; 2]);
    type I = __m256i;
    type F = __m256;

    impl std::ops::BitAnd for M {
        type Output = M;
        #[inline(always)]
        fn bitand(self, o: M) -> M {
            unsafe {
                M([
                    _mm256_and_pd(self.0[0], o.0[0]),
                    _mm256_and_pd(self.0[1], o.0[1]),
                ])
            }
        }
    }
    impl std::ops::BitOr for M {
        type Output = M;
        #[inline(always)]
        fn bitor(self, o: M) -> M {
            unsafe {
                M([
                    _mm256_or_pd(self.0[0], o.0[0]),
                    _mm256_or_pd(self.0[1], o.0[1]),
                ])
            }
        }
    }
    impl std::ops::Not for M {
        type Output = M;
        #[inline(always)]
        fn not(self) -> M {
            unsafe {
                let ones = _mm256_castsi256_pd(_mm256_set1_epi64x(-1));
                M([
                    _mm256_xor_pd(self.0[0], ones),
                    _mm256_xor_pd(self.0[1], ones),
                ])
            }
        }
    }
    /// 4-bit mask -> 4 x 64-bit lane mask
    #[inline(always)]
    unsafe fn vm4(m: u8) -> __m256d {
        unsafe {
            let bits = _mm256_set1_epi64x((m & 15) as i64);
            let sel = _mm256_setr_epi64x(1, 2, 4, 8);
            _mm256_castsi256_pd(_mm256_cmpeq_epi64(_mm256_and_si256(bits, sel), sel))
        }
    }
    /// 8-bit mask -> 8 x 32-bit lane mask
    #[inline(always)]
    unsafe fn im8(m: u8) -> __m256i {
        unsafe {
            let bits = _mm256_set1_epi32(m as i32);
            let sel = _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128);
            _mm256_cmpeq_epi32(_mm256_and_si256(bits, sel), sel)
        }
    }
    #[inline(always)]
    fn mfrom(b: u8) -> M {
        unsafe { M([vm4(b), vm4(b >> 4)]) }
    }
    #[inline(always)]
    fn mbits(m: M) -> u8 {
        unsafe { (_mm256_movemask_pd(m.0[0]) as u8) | ((_mm256_movemask_pd(m.0[1]) as u8) << 4) }
    }
    #[inline(always)]
    fn any(m: M) -> bool {
        unsafe { _mm256_testz_pd(_mm256_or_pd(m.0[0], m.0[1]), _mm256_or_pd(m.0[0], m.0[1])) == 0 }
    }
    #[inline(always)]
    fn mnone() -> M {
        unsafe { M([_mm256_setzero_pd(); 2]) }
    }
    /// 8 x 32-bit lane mask -> lane mask
    #[inline(always)]
    unsafe fn m32(v: __m256i) -> M {
        unsafe {
            M([
                _mm256_castsi256_pd(_mm256_cvtepi32_epi64(_mm256_castsi256_si128(v))),
                _mm256_castsi256_pd(_mm256_cvtepi32_epi64(_mm256_extracti128_si256::<1>(v))),
            ])
        }
    }
    macro_rules! bin {
        ($n:ident, $f:ident) => {
            #[inline(always)]
            unsafe fn $n(a: V, b: V) -> V {
                unsafe { V([$f(a.0[0], b.0[0]), $f(a.0[1], b.0[1])]) }
            }
        };
    }
    macro_rules! cmp {
        ($n:ident, $imm:ident) => {
            #[inline(always)]
            unsafe fn $n(a: V, b: V) -> M {
                unsafe {
                    M([
                        _mm256_cmp_pd::<$imm>(a.0[0], b.0[0]),
                        _mm256_cmp_pd::<$imm>(a.0[1], b.0[1]),
                    ])
                }
            }
        };
    }
    #[inline(always)]
    unsafe fn ld(a: &[f64; 8]) -> V {
        unsafe {
            V([
                _mm256_loadu_pd(a.as_ptr()),
                _mm256_loadu_pd(a.as_ptr().add(4)),
            ])
        }
    }
    #[inline(always)]
    unsafe fn st(a: &mut [f64; 8], v: V) {
        unsafe {
            _mm256_storeu_pd(a.as_mut_ptr(), v.0[0]);
            _mm256_storeu_pd(a.as_mut_ptr().add(4), v.0[1]);
        }
    }
    #[inline(always)]
    unsafe fn sp(x: f64) -> V {
        unsafe { V([_mm256_set1_pd(x); 2]) }
    }
    bin!(add, _mm256_add_pd);
    bin!(sub, _mm256_sub_pd);
    bin!(mul, _mm256_mul_pd);
    bin!(div, _mm256_div_pd);
    #[inline(always)]
    unsafe fn fma(a: V, b: V, c: V) -> V {
        unsafe {
            V([
                _mm256_fmadd_pd(a.0[0], b.0[0], c.0[0]),
                _mm256_fmadd_pd(a.0[1], b.0[1], c.0[1]),
            ])
        }
    }
    #[inline(always)]
    unsafe fn neg(a: V) -> V {
        unsafe {
            let s = _mm256_castsi256_pd(_mm256_set1_epi64x(i64::MIN));
            V([_mm256_xor_pd(a.0[0], s), _mm256_xor_pd(a.0[1], s)])
        }
    }
    cmp!(lt, _CMP_LT_OQ);
    cmp!(le, _CMP_LE_OQ);
    cmp!(gt, _CMP_GT_OQ);
    cmp!(ge, _CMP_GE_OQ);
    cmp!(eqv, _CMP_EQ_OQ);
    #[inline(always)]
    unsafe fn unord(a: V) -> M {
        unsafe {
            M([
                _mm256_cmp_pd::<_CMP_UNORD_Q>(a.0[0], a.0[0]),
                _mm256_cmp_pd::<_CMP_UNORD_Q>(a.0[1], a.0[1]),
            ])
        }
    }
    /// finite (not inf, not NaN): |x| < inf
    #[inline(always)]
    unsafe fn finite(a: V) -> M {
        unsafe {
            let m = _mm256_castsi256_pd(_mm256_set1_epi64x(i64::MAX));
            let inf = _mm256_set1_pd(f64::INFINITY);
            M([
                _mm256_cmp_pd::<_CMP_LT_OQ>(_mm256_and_pd(a.0[0], m), inf),
                _mm256_cmp_pd::<_CMP_LT_OQ>(_mm256_and_pd(a.0[1], m), inf),
            ])
        }
    }
    /// m ? a : b
    #[inline(always)]
    unsafe fn sel(m: M, a: V, b: V) -> V {
        unsafe {
            V([
                _mm256_blendv_pd(b.0[0], a.0[0], m.0[0]),
                _mm256_blendv_pd(b.0[1], a.0[1], m.0[1]),
            ])
        }
    }
    #[inline(always)]
    unsafe fn floor_at(x: V, lo: V) -> V {
        unsafe { sel(lt(x, lo), lo, x) }
    }
    #[inline(always)]
    unsafe fn cap_at(x: V, hi: V) -> V {
        unsafe { sel(gt(x, hi), hi, x) }
    }
    /// table loads per lane (scalar loads: AVX2 hardware gathers are slow on many CPUs, e.g.
    /// with Intel's gather-data-sampling mitigation; same loaded values)
    #[inline(always)]
    unsafe fn idx8(idx: I) -> [i32; 8] {
        let mut a = [0i32; 8];
        unsafe { _mm256_storeu_si256(a.as_mut_ptr() as *mut __m256i, idx) };
        a
    }
    #[inline(always)]
    unsafe fn gi(base: *const f64, idx: I) -> V {
        unsafe {
            let i = idx8(idx);
            let g = |k: usize| *base.add(i[k] as usize);
            V([
                _mm256_setr_pd(g(0), g(1), g(2), g(3)),
                _mm256_setr_pd(g(4), g(5), g(6), g(7)),
            ])
        }
    }
    #[inline(always)]
    unsafe fn gim(src: V, m: M, base: *const f64, idx: I) -> V {
        unsafe {
            let i = idx8(idx);
            let mb = mbits(m);
            let mut o = [0.0f64; 8];
            st(&mut o, src);
            for k in 0..8 {
                if (mb >> k) & 1 != 0 {
                    o[k] = *base.add(i[k] as usize);
                }
            }
            ld(&o)
        }
    }
    #[inline(always)]
    unsafe fn gf32(base: *const f32, idx: I) -> V {
        unsafe {
            let i = idx8(idx);
            let g = |k: usize| *base.add(i[k] as usize) as f64;
            V([
                _mm256_setr_pd(g(0), g(1), g(2), g(3)),
                _mm256_setr_pd(g(4), g(5), g(6), g(7)),
            ])
        }
    }
    /// truncating f64 -> i32 (callers guarantee the range)
    #[inline(always)]
    unsafe fn cvtt(a: V) -> I {
        unsafe { _mm256_set_m128i(_mm256_cvttpd_epi32(a.0[1]), _mm256_cvttpd_epi32(a.0[0])) }
    }
    #[inline(always)]
    unsafe fn icgt(a: I, b: I) -> M {
        unsafe { m32(_mm256_cmpgt_epi32(a, b)) }
    }
    #[inline(always)]
    unsafe fn iceq(a: I, b: I) -> M {
        unsafe { m32(_mm256_cmpeq_epi32(a, b)) }
    }
    /// m ? a : b
    #[inline(always)]
    unsafe fn isel(m: M, a: I, b: I) -> I {
        unsafe { _mm256_blendv_epi8(b, a, im8(mbits(m))) }
    }
    #[inline(always)]
    unsafe fn izero_unless(m: M, a: I) -> I {
        unsafe { _mm256_and_si256(a, im8(mbits(m))) }
    }
    #[inline(always)]
    unsafe fn fgt0(a: F) -> M {
        unsafe {
            m32(_mm256_castps_si256(_mm256_cmp_ps::<_CMP_GT_OQ>(
                a,
                _mm256_setzero_ps(),
            )))
        }
    }
    /// m ? a : b
    #[inline(always)]
    unsafe fn fsel(m: M, a: F, b: F) -> F {
        unsafe { _mm256_blendv_ps(b, a, _mm256_castsi256_ps(im8(mbits(m)))) }
    }

    #[inline(always)]
    unsafe fn ild(a: &[i32; 8]) -> I {
        unsafe { _mm256_loadu_si256(a.as_ptr() as *const __m256i) }
    }
    #[inline(always)]
    unsafe fn ist(a: &mut [i32; 8], v: I) {
        unsafe { _mm256_storeu_si256(a.as_mut_ptr() as *mut __m256i, v) }
    }
    #[inline(always)]
    unsafe fn isp(x: i32) -> I {
        unsafe { _mm256_set1_epi32(x) }
    }
    #[inline(always)]
    unsafe fn iadd(a: I, b: I) -> I {
        unsafe { _mm256_add_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn isub(a: I, b: I) -> I {
        unsafe { _mm256_sub_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn imax(a: I, b: I) -> I {
        unsafe { _mm256_max_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn imin(a: I, b: I) -> I {
        unsafe { _mm256_min_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn imullo(a: I, b: I) -> I {
        unsafe { _mm256_mullo_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn isllv(a: I, b: I) -> I {
        unsafe { _mm256_sllv_epi32(a, b) }
    }
    #[inline(always)]
    unsafe fn iand(a: I, b: I) -> I {
        unsafe { _mm256_and_si256(a, b) }
    }
    /// floor(log2(x)) for 1 <= x < 2^24: the exponent of the exactly converted binary32
    #[inline(always)]
    unsafe fn ilog2(x: I) -> I {
        unsafe {
            _mm256_sub_epi32(
                _mm256_srli_epi32::<23>(_mm256_castps_si256(_mm256_cvtepi32_ps(x))),
                _mm256_set1_epi32(127),
            )
        }
    }
    #[inline(always)]
    unsafe fn gi32(base: *const i32, idx: I) -> I {
        unsafe {
            let i = idx8(idx);
            let g = |k: usize| *base.add(i[k] as usize);
            _mm256_setr_epi32(g(0), g(1), g(2), g(3), g(4), g(5), g(6), g(7))
        }
    }
    #[inline(always)]
    unsafe fn fld(a: &[f32; 8]) -> F {
        unsafe { _mm256_loadu_ps(a.as_ptr()) }
    }
    #[inline(always)]
    unsafe fn fst(a: &mut [f32; 8], v: F) {
        unsafe { _mm256_storeu_ps(a.as_mut_ptr(), v) }
    }
    #[inline(always)]
    unsafe fn fsp(x: f32) -> F {
        unsafe { _mm256_set1_ps(x) }
    }
    #[inline(always)]
    unsafe fn fsub(a: F, b: F) -> F {
        unsafe { _mm256_sub_ps(a, b) }
    }

    rollx_impl!(
        fantasy_x256_run,
        rollx_frame256,
        tq_idx256,
        tq_range256,
        "avx2,fma"
    );
}
