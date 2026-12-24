//! Lane kernel: N independent races (same car and tune) stepped in lockstep with explicit SIMD.
//!
//! Exactness argument.  On every frame each active lane is classified:
//!
//! * **event lane** — not yet launched, in neutral, launch boost active, or a shift / NOS input
//!   scheduled on this frame.  Its frame is computed by the scalar reference [`kernel::step`]
//!   on an extracted [`State`] and written back.
//! * **plain lane** — none of the above.  For such a lane `kernel::step` takes one fixed branch
//!   skeleton (no shift attempt, no NOS input, no launch, gear >= 1) and the remaining
//!   data-dependent `if`s only choose between values.  The vector path computes exactly those
//!   binary32 operations in the same order, lane by lane, and selects per lane (see
//!   [`crate::simd`]: exact IEEE operations only).  So every lane is bit-identical to the
//!   scalar kernel.
//!
//! Work that no plain lane needs on a frame is skipped as a whole, and pure values are reused
//! where the reference recomputes them from identical inputs; each case is justified inline.
//! Verified bit-for-bit against the scalar kernel and the C kernel by the differential tests.

use crate::kernel::{self, Car, Controls, Curve, NEG_MPS_PER_MPH, State, Tune, curve_u};
use crate::simd::LaneVec;

/// Shift margin: the lanes are kept every `KEEP` frames (to take a lane back, see `replan`).
const KEEP: i32 = 8;

/// Structure-of-arrays state of up to N (<= 32) lanes; flags are bit masks (bit i = lane i).
/// All lanes share the frame index and the clock.
#[derive(Clone)]
pub struct Lanes<const N: usize> {
    pub rpm: [f32; N],
    pub clutch: [f32; N],
    pub clutch_delay: [f32; N],
    pub held_before_launch: [f32; N],
    pub rev_limiter_timer: [f32; N],
    pub v: [f32; N],
    pub dist: [f32; N],
    pub milestone_timer: [f32; N],
    pub wheelspin: [f32; N],
    pub engine_force_prev: [f32; N],
    pub mass: [f32; N],
    pub nitrous_left: [f32; N],
    pub engine_launch_rpm: [f32; N],
    pub qm_time: [f32; N],
    pub hm_time: [f32; N],
    pub mile_time: [f32; N],
    pub t060: [f32; N],
    pub t0100: [f32; N],
    pub spd_qm: [f32; N],
    pub spd_hm: [f32; N],
    pub gear: [i32; N],
    /// shift margin plan of the lane (`State::guard_at`, `sched_used`; `stay` below)
    pub guard_at: [i32; N],
    pub sched_used: [i32; N],
    pub guard_from: [i32; N],
    /// launch frame (`State::launch_frame`)
    pub launch_frame: [i32; N],
    pub stay: u32,
    pub planned: u32,
    // flags
    pub launched: u32,
    pub engaged: u32,
    pub boost: u32,
    pub armed: u32,
    pub used_nos: u32,
    pub using: u32,
    pub fake: u32,
    pub qm_rec: u32,
    pub hm_rec: u32,
    pub mile_rec: u32,
    pub finished: u32,
    pub sm1: u32,
    pub sm2: u32,
    /// lanes in use (the others are permanently finished)
    pub used: u32,
    // derived per-lane values (functions of gear / engine_launch_rpm, refreshed by `put`)
    combined: [f32; N],
    spin_add: [f32; N],
    gate_zero: u32,
    gear1: u32,
    gear_ge1: u32,
    /// carried plain torque sample: tq_val == torque(tq_rpm)
    tq_rpm: [f32; N],
    tq_val: [f32; N],
    /// clock / frame index at which a finished lane stopped (the kernel stops stepping it)
    fin_t: [f64; N],
    fin_frame: [i32; N],
    pub t: f64,
    pub frame_index: i32,
}

#[inline(always)]
fn bit(m: u32, i: usize) -> bool {
    (m >> i) & 1 != 0
}

#[inline(always)]
fn setbit(m: &mut u32, i: usize, on: bool) {
    if on {
        *m |= 1 << i;
    } else {
        *m &= !(1 << i);
    }
}

impl<const N: usize> Lanes<N> {
    /// Lanes from scalar states; all states must share `frame_index` and `t`.
    pub fn from_states(car: &Car, tn: &Tune, states: &[State]) -> Box<Lanes<N>> {
        assert!(N <= 32 && !states.is_empty() && states.len() <= N);
        let s0 = &states[0];
        let mut l = Box::new(Lanes::<N> {
            rpm: [0.0; N],
            clutch: [0.0; N],
            clutch_delay: [1.0; N],
            held_before_launch: [0.0; N],
            rev_limiter_timer: [0.0; N],
            v: [0.0; N],
            dist: [0.0; N],
            milestone_timer: [0.0; N],
            wheelspin: [0.0; N],
            engine_force_prev: [0.0; N],
            mass: [1.0; N],
            nitrous_left: [0.0; N],
            engine_launch_rpm: [0.0; N],
            qm_time: [0.0; N],
            hm_time: [0.0; N],
            mile_time: [0.0; N],
            t060: [0.0; N],
            t0100: [0.0; N],
            spd_qm: [0.0; N],
            spd_hm: [0.0; N],
            gear: [1; N],
            guard_at: [0; N],
            sched_used: [0; N],
            guard_from: [0; N],
            launch_frame: [0; N],
            stay: 0,
            planned: 0,
            launched: 0,
            engaged: 0,
            boost: 0,
            armed: 0,
            used_nos: 0,
            using: 0,
            fake: 0,
            qm_rec: 0,
            hm_rec: 0,
            mile_rec: 0,
            finished: u32::MAX,
            sm1: 0,
            sm2: 0,
            used: 0,
            combined: [0.0; N],
            spin_add: [0.0; N],
            gate_zero: 0,
            gear1: 0,
            gear_ge1: 0,
            tq_rpm: [f32::NAN; N],
            tq_val: [0.0; N],
            fin_t: [s0.t; N],
            fin_frame: [s0.frame_index; N],
            t: s0.t,
            frame_index: s0.frame_index,
        });
        for (i, s) in states.iter().enumerate() {
            assert!(
                s.frame_index == s0.frame_index && s.t == s0.t,
                "lanes must share the frame clock"
            );
            l.put(i, s, car, tn);
            l.used |= 1 << i;
        }
        l
    }

    /// Scalar state of lane i.
    pub fn get(&self, i: usize) -> State {
        State {
            rpm: self.rpm[i],
            clutch: self.clutch[i],
            clutch_delay: self.clutch_delay[i],
            held_before_launch: self.held_before_launch[i],
            rev_limiter_timer: self.rev_limiter_timer[i],
            v: self.v[i],
            dist: self.dist[i],
            milestone_timer: self.milestone_timer[i],
            wheelspin: self.wheelspin[i],
            engine_force_prev: self.engine_force_prev[i],
            mass: self.mass[i],
            nitrous_left: self.nitrous_left[i],
            engine_launch_rpm: self.engine_launch_rpm[i],
            qm_time: self.qm_time[i],
            hm_time: self.hm_time[i],
            mile_time: self.mile_time[i],
            t: if bit(self.finished, i) {
                self.fin_t[i]
            } else {
                self.t
            },
            gear: self.gear[i],
            frame_index: if bit(self.finished, i) {
                self.fin_frame[i]
            } else {
                self.frame_index
            },
            has_launched: bit(self.launched, i),
            has_engaged_clutch_before_launch: bit(self.engaged, i),
            launch_boost_active: bit(self.boost, i),
            nitrous_armed: bit(self.armed, i),
            has_used_nitrous: bit(self.used_nos, i),
            nitrous_using: bit(self.using, i),
            fake_graph_on: bit(self.fake, i),
            qm_rec: bit(self.qm_rec, i),
            hm_rec: bit(self.hm_rec, i),
            mile_rec: bit(self.mile_rec, i),
            finished: bit(self.finished, i),
            t060: self.t060[i],
            t0100: self.t0100[i],
            spd_qm: self.spd_qm[i],
            spd_hm: self.spd_hm[i],
            sm_idx: bit(self.sm1, i) as u8 + bit(self.sm2, i) as u8,
            guard_at: self.guard_at[i],
            guard_stay: bit(self.stay, i),
            sched_used: self.sched_used[i],
            guard_from: self.guard_from[i],
            launch_frame: self.launch_frame[i],
            guard_planned: bit(self.planned, i),
        }
    }

    /// Write a scalar state into lane i (the frame index and clock are shared, not written).
    pub fn put(&mut self, i: usize, s: &State, car: &Car, tn: &Tune) {
        self.put_impl(i, s, car, tn, true);
    }

    /// `put` for a lane that already holds a state written by `put` with the same car
    /// (2026-10-06): the fake-graph gate and spin offset are pure functions of
    /// `engine_launch_rpm` and the car, so they are kept when its bits are unchanged.
    pub fn put_stepped(&mut self, i: usize, s: &State, car: &Car, tn: &Tune) {
        self.put_impl(i, s, car, tn, false);
    }

    #[inline(always)]
    fn put_impl(&mut self, i: usize, s: &State, car: &Car, tn: &Tune, fresh: bool) {
        let launch_rpm_same =
            !fresh && self.engine_launch_rpm[i].to_bits() == s.engine_launch_rpm.to_bits();
        self.rpm[i] = s.rpm;
        self.clutch[i] = s.clutch;
        self.clutch_delay[i] = s.clutch_delay;
        self.held_before_launch[i] = s.held_before_launch;
        self.rev_limiter_timer[i] = s.rev_limiter_timer;
        self.v[i] = s.v;
        self.dist[i] = s.dist;
        self.milestone_timer[i] = s.milestone_timer;
        self.wheelspin[i] = s.wheelspin;
        self.engine_force_prev[i] = s.engine_force_prev;
        self.mass[i] = s.mass;
        self.nitrous_left[i] = s.nitrous_left;
        self.engine_launch_rpm[i] = s.engine_launch_rpm;
        self.qm_time[i] = s.qm_time;
        self.hm_time[i] = s.hm_time;
        self.mile_time[i] = s.mile_time;
        self.t060[i] = s.t060;
        self.t0100[i] = s.t0100;
        self.spd_qm[i] = s.spd_qm;
        self.spd_hm[i] = s.spd_hm;
        self.gear[i] = s.gear;
        self.guard_at[i] = s.guard_at;
        self.sched_used[i] = s.sched_used;
        setbit(&mut self.stay, i, s.guard_stay);
        self.guard_from[i] = s.guard_from;
        self.launch_frame[i] = s.launch_frame;
        setbit(&mut self.planned, i, s.guard_planned);
        setbit(&mut self.launched, i, s.has_launched);
        setbit(&mut self.engaged, i, s.has_engaged_clutch_before_launch);
        setbit(&mut self.boost, i, s.launch_boost_active);
        setbit(&mut self.armed, i, s.nitrous_armed);
        setbit(&mut self.used_nos, i, s.has_used_nitrous);
        setbit(&mut self.using, i, s.nitrous_using);
        setbit(&mut self.fake, i, s.fake_graph_on);
        setbit(&mut self.qm_rec, i, s.qm_rec);
        setbit(&mut self.hm_rec, i, s.hm_rec);
        setbit(&mut self.mile_rec, i, s.mile_rec);
        setbit(&mut self.finished, i, s.finished);
        if s.finished {
            self.fin_t[i] = s.t;
            self.fin_frame[i] = s.frame_index;
        }
        setbit(&mut self.sm1, i, s.sm_idx >= 1);
        setbit(&mut self.sm2, i, s.sm_idx >= 2);
        // derived values
        let g = s.gear.clamp(0, kernel::MAX_GEARS as i32) as usize;
        self.combined[i] = tn.combined[g];
        setbit(&mut self.gear1, i, s.gear == 1);
        setbit(&mut self.gear_ge1, i, s.gear >= 1);
        if let (Some(spin), false) = (&car.spin, launch_rpm_same) {
            // fake-graph gate and spin offset: functions of engine_launch_rpm only
            let gate = if car.engine_span == 0.0f32 {
                curve_u(spin, 0.0)
            } else {
                kernel::curve_affine(spin, s.engine_launch_rpm, car.idle, car.engine_span)
            };
            setbit(&mut self.gate_zero, i, gate == 0.0f32);
            let u = (s.engine_launch_rpm - car.spin_min) / car.spin_span;
            self.spin_add[i] = curve_u(spin, u);
        }
        self.tq_rpm[i] = f32::NAN; // force a fresh torque sample for this lane
    }
}

/// Per-lane event schedule: frames on which a lane must take the scalar path.
struct Events {
    /// `event_key(frame, lane)` sorted ascending, i.e. by (frame, lane)
    /// (2026-10-06: one packed integer per event instead of a tuple; the same order, a cheaper sort)
    list: Vec<u64>,
    pos: usize,
}

/// Order-preserving packing of (frame, lane): the frame's sign bit is flipped so that unsigned
/// order equals signed frame order for every `i32`.
#[inline(always)]
fn event_key(frame: i32, lane: u32) -> u64 {
    ((((frame as u32) ^ 0x8000_0000) as u64) << 32) | lane as u64
}

impl Events {
    fn new(ctls: &[Controls], from_frame: i32) -> Events {
        let mut list = Vec::with_capacity(ctls.len() * 8);
        for (l, c) in ctls.iter().enumerate() {
            for &f in c.shifts() {
                if f >= from_frame {
                    list.push(event_key(f, l as u32));
                }
            }
            if c.nos_frame >= from_frame {
                list.push(event_key(c.nos_frame, l as u32));
            }
        }
        list.sort_unstable();
        Events { list, pos: 0 }
    }

    /// Lanes with an input scheduled on frame `fi` (frames are visited in increasing order).
    #[inline(always)]
    fn at(&mut self, fi: i32) -> u32 {
        let lo = event_key(fi, 0);
        while self.pos < self.list.len() && self.list[self.pos] < lo {
            self.pos += 1;
        }
        let mut m = 0u32;
        let mut p = self.pos;
        while p < self.list.len() && (self.list[p] >> 32) == (lo >> 32) {
            m |= 1 << (self.list[p] as u32);
            p += 1;
        }
        m
    }
}

/// Car/tune constants hoisted out of the frame loop (each is exactly the value the reference
/// computes in the loop from the same binary32 inputs).
struct Hoisted {
    gden: f32,
    nhp: f32,
    de_norm: f32,
    de_nos: f32,
    /// grip fraction when it does not depend on wheelspin (no grip curve / zero span)
    grip_const: Option<f32>,
    /// grip fraction at wheelspin == +0.0
    grip_at_zero: f32,
}

impl Hoisted {
    fn new(car: &Car, tn: &Tune) -> Hoisted {
        let diameter = car.r + car.r;
        let gden = diameter * car.pi_f32;
        let nhp = tn.nos_hp * car.hp2tq;
        let grip_const = match &car.grip {
            None => Some(1.0f32),
            Some(g) => {
                if car.grip_span == 0.0f32 {
                    Some(curve_u(g, 0.0))
                } else {
                    None
                }
            }
        };
        let grip_at_zero = match &car.grip {
            Some(g) if car.grip_span != 0.0f32 => {
                kernel::curve_affine(g, 0.0, car.grip_lo, car.grip_span)
            }
            _ => grip_const.unwrap_or(1.0),
        };
        Hoisted {
            gden,
            nhp,
            de_norm: car.r * tn.mass_normal,
            de_nos: car.r * tn.mass_nos,
            grip_const,
            grip_at_zero,
        }
    }
}

/// Tune-dependent frame constants as lane vectors (2026-09-29am, generalized 2026-09-30aq).  With
/// a shared tune these are the same broadcasts the frame used to splat; with per-lane tunes
/// (certificate leaf races and line prefixes) each lane gets its own value computed with the
/// identical scalar f32 arithmetic.
#[derive(Clone, Copy)]
struct NosVecs<V> {
    mass_nos: V,
    de_nos: V,
    nhp: V,
    mass_normal: V,
    de_norm: V,
    grip_n: V,
    grip_nos: V,
    first_gear_max_mph: V,
    k_drag: V,
    rolling: V,
}

#[inline(always)]
unsafe fn nos_vecs<V: LaneVec, const N: usize>(
    car: &Car,
    tn: &Tune,
    h: &Hoisted,
    per_lane: Option<&[Tune]>,
) -> NosVecs<V> {
    unsafe {
        match per_lane {
            None => NosVecs {
                mass_nos: V::splat(tn.mass_nos),
                de_nos: V::splat(h.de_nos),
                nhp: V::splat(h.nhp),
                mass_normal: V::splat(tn.mass_normal),
                de_norm: V::splat(h.de_norm),
                grip_n: V::splat(tn.grip_n),
                grip_nos: V::splat(tn.grip_nos),
                first_gear_max_mph: V::splat(tn.first_gear_max_mph),
                k_drag: V::splat(tn.k_drag),
                rolling: V::splat(tn.rolling),
            },
            Some(tns) => {
                let mut a = [[0.0f32; N]; 10];
                // lane `k` of all ten columns
                #[allow(clippy::needless_range_loop)]
                for k in 0..N {
                    // unused lanes repeat the shared tune (they are never stepped)
                    let x = tns.get(k).unwrap_or(tn);
                    a[0][k] = x.mass_nos;
                    a[1][k] = car.r * x.mass_nos;
                    a[2][k] = x.nos_hp * car.hp2tq;
                    a[3][k] = x.mass_normal;
                    a[4][k] = car.r * x.mass_normal;
                    a[5][k] = x.grip_n;
                    a[6][k] = x.grip_nos;
                    a[7][k] = x.first_gear_max_mph;
                    a[8][k] = x.k_drag;
                    a[9][k] = x.rolling;
                }
                NosVecs {
                    mass_nos: V::load(a[0].as_ptr()),
                    de_nos: V::load(a[1].as_ptr()),
                    nhp: V::load(a[2].as_ptr()),
                    mass_normal: V::load(a[3].as_ptr()),
                    de_norm: V::load(a[4].as_ptr()),
                    grip_n: V::load(a[5].as_ptr()),
                    grip_nos: V::load(a[6].as_ptr()),
                    first_gear_max_mph: V::load(a[7].as_ptr()),
                    k_drag: V::load(a[8].as_ptr()),
                    rolling: V::load(a[9].as_ptr()),
                }
            }
        }
    }
}

/// Curve samples for all lanes (same arithmetic as `kernel::curve_u`).
///
/// Index: the reference computes i = clamp(floor_index(u / step), 0, n - 1) with NaN -> 0 and
/// j = min(i + 1, n - 1).  floor is monotonic, so clamping x = u / step to [0, n - 1] first
/// (NaN -> 0) and truncating (== floor for x >= 0) gives the same i for every input, including
/// +-inf and |x| >= 2^31; `next[i]` holds v[j].  The samples are loaded per lane.
#[inline(always)]
unsafe fn curve_v<V: LaneVec, const N: usize>(c: &Curve, u: V) -> V {
    unsafe {
        let step = V::splat(c.step);
        let zero = V::splat(0.0);
        let nm1 = V::splat((c.n - 1) as f32);
        let x = u.div(step);
        let xc = V::select(x.gt(zero), V::select(x.lt(nm1), x, nm1), zero);
        let iv = xc.cvtt();
        // 0 <= i <= n - 1 == v.len() - 1 == pairs.len() / 2 - 1 (2026-09-29am: hardware gather where
        // available; the same loaded values as the former per-lane loop)
        // 2026-09-30ar: one 64-bit gather per (v[i], v[i + 1]) pair (user PC: -5 % CPU)
        let (gi, gj) = V::gather_pair(c.pairs.as_ptr(), iv);
        let base = step.mul(V::cvtf(iv));
        let f = u.sub(base).div(step);
        let left = V::splat(1.0).sub(f).mul(gi);
        let right = f.mul(gj);
        left.add(right)
    }
}

/// Torque samples (`kernel::curve_rpm` with the force span).
#[inline(always)]
unsafe fn torque_v<V: LaneVec, const N: usize>(car: &Car, rpm: V) -> V {
    unsafe {
        let zero = V::splat(0.0);
        let one = V::splat(1.0);
        let x = rpm.sub(V::splat(car.idle)).div(V::splat(car.force_span));
        // if u <= 0 -> +0; else if u > 1 -> 1 (NaN stays NaN)
        let u = V::select(x.le(zero), zero, V::select(x.gt(one), one, x));
        curve_v::<V, N>(&car.torque, u)
    }
}

/// `pymin(a, b)` = b < a ? b : a
#[inline(always)]
unsafe fn vpymin<V: LaneVec>(a: V, b: V) -> V {
    unsafe { V::select(b.lt(a), b, a) }
}

/// `pymax(a, b)` = b > a ? b : a
#[inline(always)]
unsafe fn vpymax<V: LaneVec>(a: V, b: V) -> V {
    unsafe { V::select(b.gt(a), b, a) }
}

/// One frame for the plain lanes (bit mask `plain`); other lanes are left untouched.
/// Returns the plain lanes that crossed a milestone (handled by the caller) and the
/// pre-frame speeds they need.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn plain_frame<V: LaneVec, const N: usize>(
    l: &mut Lanes<N>,
    car: &Car,
    _tn: &Tune,
    h: &Hoisted,
    nv: &NosVecs<V>,
    plain: u32,
    in_range: bool,
    thr_one: u32,
) -> (u32, [f32; N]) {
    unsafe {
        let sp = |x: f32| V::splat(x);
        let zero = sp(0.0);
        let one = sp(1.0);
        let dt = sp(car.dt);
        let misfire = sp(car.misfire);
        let pm = V::mfrom(plain);

        let rpm0 = V::load(l.rpm.as_ptr());
        let clutch0 = V::load(l.clutch.as_ptr());
        let v0 = V::load(l.v.as_ptr());
        let left0 = V::load(l.nitrous_left.as_ptr());
        let comb = V::load(l.combined.as_ptr());
        let ws0 = V::load(l.wheelspin.as_ptr());
        let gear1 = V::mfrom(l.gear1);

        // throttle: gear 1 -> 1; gear >= 2 -> clutch >= 1 ? 1 : 0; out of the input range -> 0.
        // `thr_one`: lanes that shifted up on this frame (`lane_inputs`), whose throttle was
        // taken before the shift opened the clutch.
        let thr = if in_range {
            let open = V::mor(V::mor(gear1, clutch0.ge(one)), V::mfrom(thr_one));
            V::select(open, one, zero)
        } else {
            zero
        };
        let rlt = V::load(l.rev_limiter_timer.as_ptr()).sub(dt);
        // nitrous: no input and no launch boost on plain lanes
        let using = V::mand(left0.gt(zero), V::mfrom(l.armed));
        let left = V::select(using, left0.sub(dt), left0);
        let ntq = V::mand(using, left.gt(zero));
        let mass = V::select(using, nv.mass_nos, nv.mass_normal);
        let de = V::select(using, nv.de_nos, nv.de_norm); // == car.r * mass
        // implied_pre = ((v * 60) / (diameter * pi)) * combined
        let implied = v0.mul(sp(60.0)).div(sp(h.gden)).mul(comb);
        let over_pre = implied.sub(sp(car.redline));
        let over_m = over_pre.gt(zero);
        let any_over = V::mbits(over_m) & plain;
        let any_ntq = V::mbits(ntq) & plain;
        let any_slip = V::mbits(clutch0.lt(one)) & plain;
        let tq_rpm = V::load(l.tq_rpm.as_ptr());
        let need_tq0 = V::mbits(tq_rpm.ne(rpm0)) & plain;

        // torque at the frame's start rpm (the carried sample is exact where tq_rpm == rpm0)
        let tq0_plain = if need_tq0 != 0 {
            torque_v::<V, N>(car, rpm0)
        } else {
            V::load(l.tq_val.as_ptr())
        };
        let mut tq0 = tq0_plain;
        if any_ntq != 0 {
            // torque + (nos_hp * hp2tq) / rpm when NOS torque is on and rpm > 1
            let n = nv.nhp.div(rpm0);
            tq0 = V::select(V::mand(ntq, rpm0.gt(one)), tq0.add(n), tq0);
        }
        // rev-limit branch acceleration (shared by engine force and drive)
        let acc_lim = if any_over != 0 {
            let norm = over_pre.add(sp(-50.0)).div(sp(500.0));
            let frac = V::select(norm.gt(one), one, norm);
            let frac = V::select(norm.lt(zero), zero, frac);
            frac.mul(sp(car.peak_hp)).mul(sp(-0.5))
        } else {
            zero
        };
        // engine force at rpm0
        let acc0 = tq0.mul(comb).mul(sp(car.ft)).div(de).mul(thr);
        let ef_tq = acc0.mul(mass).mul(misfire);
        let ef = if any_over != 0 {
            V::select(over_m, acc_lim.mul(mass).mul(misfire), ef_tq)
        } else {
            ef_tq
        };

        // rpm (gear >= 1, launched)
        let r_spin = ws0.add(one).add(rpm0);
        let blend = implied.add(rpm0.sub(implied).mul(sp(0.5)));
        let k = V::select(
            clutch0.le(zero),
            zero,
            V::select(clutch0.gt(one), one, clutch0),
        );
        let mut out = blend.mul(k).add(rpm0.mul(one.sub(k)));
        out = V::select(out.lt(sp(car.idle)), sp(car.idle), out);
        out = V::select(out.gt(sp(car.redline)), sp(car.redline), out);
        let rpm1 = V::select(V::mand(ws0.gt(zero), implied.lt(rpm0)), r_spin, out);

        // clutch (only while some plain lane is still slipping)
        let clutch1 = if any_slip != 0 {
            let mut cl = clutch0.add(dt.div(V::load(l.clutch_delay.as_ptr())));
            cl = vpymin(one, cl);
            cl = vpymax(zero, cl);
            cl = V::select(cl.add(sp(car.eps_clutch)).ge(one), one, cl);
            V::select(clutch0.lt(one), cl, clutch0)
        } else {
            clutch0
        };

        // wheelspin
        let gf = V::select(using, nv.grip_nos, nv.grip_n);
        let fake0 = V::mfrom(l.fake);
        let (fake, add) = if car.spin.is_some() {
            let fake = V::mand(fake0, V::mnot(V::mfrom(l.gate_zero)));
            let slow = v0.mul(sp(car.mph)).lt(nv.first_gear_max_mph);
            (fake, V::mand(fake, V::mor(gear1, slow)))
        } else {
            (fake0, V::mfrom(0))
        };
        let gf_pos = gf.gt(zero);
        // The quotient engine_force / gf is needed unless it cannot matter: for FINITE gf > 0 and
        // engine_force <= gf (not NaN) the correctly rounded quotient is <= 1 (-inf included), so
        // without the fake-graph offset base_spin <= 0 and the clamped wheelspin is exactly +0.0
        // (the placeholder -1.0 gives the same).  gf = +inf is excluded: inf / inf is NaN, which
        // pymin turns into spin_max.
        let gf_inf = V::mnot(gf.lt(sp(f32::INFINITY)));
        let need_div = V::mand(gf_pos, V::mor(V::mor(V::mnot(ef.le(gf)), add), gf_inf));
        let q = if V::mbits(need_div) & plain != 0 {
            ef.div(gf).add(sp(-1.0))
        } else {
            sp(-1.0)
        };
        let mut base = V::select(gf_pos, q, zero);
        base = V::select(add, base.add(V::load(l.spin_add.as_ptr())), base);
        base = vpymin(sp(car.spin_max), base);
        let ws1 = vpymax(zero, base);
        let any_ws = V::mbits(ws1.ne(zero)) & plain;

        // drive torque at rpm1 (equals the plain sample at rpm0 where the rpm is unchanged)
        let any_rpm_change = V::mbits(rpm1.ne(rpm0)) & plain;
        let tq1 = if any_rpm_change != 0 {
            torque_v::<V, N>(car, rpm1)
        } else {
            tq0_plain
        };
        let mut torque1 = tq1;
        if any_ntq != 0 {
            let n = nv.nhp.div(rpm1);
            torque1 = V::select(V::mand(ntq, rpm1.gt(one)), torque1.add(n), torque1);
        }
        let acc_t = torque1.mul(comb).mul(sp(car.ft)).div(de).mul(thr);
        let acc = if any_over != 0 {
            V::select(over_m, acc_lim, acc_t)
        } else {
            acc_t
        };
        let drive = acc
            .mul(mass)
            .mul(misfire)
            .mul(clutch1)
            .mul(sp(car.tplm))
            .mul(sp(car.limp))
            .mul(sp(car.dampening));

        // grip fraction at the updated wheelspin
        let gfrac = match h.grip_const {
            Some(g) => sp(g),
            None => {
                if any_ws == 0 {
                    sp(h.grip_at_zero) // every plain lane has wheelspin == +0.0
                } else {
                    let g = car.grip.as_ref().unwrap();
                    curve_v::<V, N>(g, ws1.sub(sp(car.grip_lo)).div(sp(car.grip_span)))
                }
            }
        };

        // integrate
        let drag = nv.k_drag.mul(v0).mul(v0);
        // (double)v >= 0.1  <=>  v >= 0.1f32 (0.1f32 is the least binary32 >= 0.1)
        let roll = V::select(v0.ge(sp(0.1f32)), nv.rolling, zero);
        let mut ex = v0.mul(sp(car.inv150));
        ex = V::select(ex.lt(zero), zero, ex);
        ex = V::select(ex.gt(one), one, ex);
        let efric = ex.mul(sp(car.efric_max));
        let limit = gf.mul(gfrac);
        let neg_limit = limit.neg(); // `-limit`: exact sign flip (signed zeros and NaN included)
        let dmin = vpymin(drive, limit);
        let drive = vpymax(neg_limit, dmin);
        let mut net = drive.sub(drag).sub(roll).sub(efric);
        if let Some(w) = &car.weather {
            // track condition (`kernel::Weather`): F - m * F, m by phase, 0 before the launch
            let t0 = V::load(l.milestone_timer.as_ptr());
            let m = V::select(t0.lt(sp(w.dur)), sp(w.m_init), sp(w.m_pers));
            let m = V::select(V::mfrom(l.launched), m, zero);
            net = net.sub(m.mul(net));
        }
        let dv = net.mul(dt).div(mass);
        let nv0 = v0.add(dv);
        let nv = V::select(nv0.lt(zero), zero, nv0);
        let dist0 = V::load(l.dist.as_ptr());
        let nd = dist0.add(nv.mul(dt));
        let mt = V::load(l.milestone_timer.as_ptr()).add(dt);

        // commit (plain lanes only)
        macro_rules! commit {
            ($f:ident, $new:expr) => {
                V::select(pm, $new, V::load(l.$f.as_ptr())).store(l.$f.as_mut_ptr());
            };
        }
        commit!(rev_limiter_timer, rlt);
        commit!(nitrous_left, left);
        commit!(mass, mass);
        commit!(rpm, rpm1);
        commit!(engine_force_prev, ef);
        commit!(clutch, clutch1);
        commit!(wheelspin, ws1);
        commit!(tq_rpm, rpm1);
        commit!(tq_val, tq1);
        commit!(v, nv);
        commit!(dist, nd);
        commit!(milestone_timer, mt);
        l.using = (l.using & !plain) | (V::mbits(using) & plain);
        l.fake = (l.fake & !plain) | (V::mbits(fake) & plain);

        // milestone crossings on this frame (rare: handled per lane by the caller)
        let pos = nv.gt(zero);
        let mut cross = V::mbits(V::mand(pos, nd.gt(sp(car.quarter)))) & !l.qm_rec;
        cross |= V::mbits(V::mand(pos, nd.gt(sp(car.half)))) & !l.hm_rec;
        cross |= V::mbits(V::mand(pos, nd.gt(sp(car.mile)))) & !l.mile_rec;
        let spd = nv.mul(sp(car.mph));
        cross |= V::mbits(spd.ge(sp(60.0))) & !l.sm1;
        cross |= V::mbits(spd.ge(sp(100.0))) & l.sm1 & !l.sm2;
        cross &= plain;
        let mut v_prev = [0.0f32; N];
        if cross != 0 {
            v0.store(v_prev.as_mut_ptr());
        }
        (cross, v_prev)
    }
}

/// Input frames in the lanes (2026-11-10).  A lane with a shift or the NOS input on a frame used
/// to take the scalar reference step for that frame; about one lane-frame in a hundred, but a
/// reference step costs more than a whole vector frame, a sixth of a search without bounds.
/// For a launched lane in gear without launch boost, the inputs only change the state the frame
/// starts from (`lane_inputs`), after which the frame is a plain one.  CSR2_NO_LANE_INPUTS=1
/// restores the reference step; CSR2_LANE_VERIFY=1 checks every such frame against it.
fn lane_inputs_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_NO_LANE_INPUTS").is_none());
    *ON
}

fn lane_verify() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("CSR2_LANE_VERIFY").is_some());
    *ON
}

/// Lane-frames checked by CSR2_LANE_VERIFY.
pub static LANE_VERIFIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The input part of `kernel::step` (no shift margin) for lane `i` on frame `fi`: a launched lane
/// in gear >= 1 without launch boost.  The scheduled upshift (next gear, open clutch, the shift's
/// wheelspin, exactly as the reference step computes them) and the NOS input (armed).  Returns
/// whether the lane shifted: its throttle on this frame is the one before the shift, 1.
#[inline(always)]
fn lane_inputs<const N: usize>(
    l: &mut Lanes<N>,
    car: &Car,
    tn: &Tune,
    ctl: &Controls,
    sidx: &mut usize,
    i: usize,
    fi: i32,
) -> bool {
    let in_range = fi < ctl.frame_count;
    while *sidx < ctl.nshifts && ctl.shifts[*sidx] < fi {
        *sidx += 1;
    }
    let scheduled_up = in_range && *sidx < ctl.nshifts && ctl.shifts[*sidx] == fi;
    let nitrous_input = in_range
        && ctl.nos_frame >= 0
        && fi == ctl.nos_frame
        && l.milestone_timer[i] >= car.nos_gate;
    let gear = l.gear[i];
    let mut shifted = false;
    if scheduled_up && gear < car.ngears && l.clutch[i] >= 1.0f32 {
        // gear >= 1 and the clutch is in: the frame's throttle is 1
        let throttle = 1.0f32;
        let misfire = car.misfire;
        let using = bit(l.using, i);
        let new_gear = gear + 1;
        let gf_now = if using { tn.grip_nos } else { tn.grip_n };
        let rpm = l.rpm[i];
        let mass = l.mass[i];
        let mut tq_s = kernel::curve_rpm(&car.torque, rpm, car.idle, car.engine_span);
        if using && l.nitrous_left[i] > 0.0f32 {
            let mut n = tn.nos_hp * car.hp2tq;
            n /= rpm;
            tq_s += n;
        }
        let shift_ratio = tn.combined[new_gear as usize];
        let num = l.v[i] * 60.0f32;
        let den = (car.r + car.r) * car.pi_f32;
        let shift_wheel_rpm = num / den;
        let shift_over = (shift_wheel_rpm * shift_ratio) - car.redline;
        let shift_accel;
        if shift_over > 0.0f32 {
            let mut norm = shift_over + -50.0f32;
            norm /= 500.0f32;
            let mut frac = norm;
            if frac > 1.0f32 {
                frac = 1.0;
            }
            if norm < 0.0f32 {
                frac = 0.0;
            }
            shift_accel = (frac * car.peak_hp) * -0.5f32;
        } else {
            let mut nu = tq_s * shift_ratio;
            nu *= car.ft;
            let de = car.r * mass;
            shift_accel = (nu / de) * throttle;
        }
        let ef_s = (shift_accel * mass) * misfire;
        let spin;
        if gf_now > 0.0f32 && ef_s > gf_now {
            let mut sp = (ef_s / gf_now) + -1.0f32;
            sp = kernel::pymin(car.spin_max, sp);
            sp = kernel::pymax(0.0, sp);
            spin = sp;
        } else {
            spin = 0.0;
        }
        l.gear[i] = new_gear;
        l.clutch[i] = 0.0;
        l.clutch_delay[i] = car.cd_other;
        l.wheelspin[i] = spin;
        // derived values, as `put` keeps them
        l.combined[i] = shift_ratio;
        setbit(&mut l.gear1, i, false);
        shifted = true;
    }
    if nitrous_input {
        setbit(&mut l.used_nos, i, true);
        if l.nitrous_left[i] > 0.0f32 && !bit(l.armed, i) {
            setbit(&mut l.armed, i, true);
        }
    }
    shifted
}

/// CSR2_LANE_VERIFY: the state of a lane after its frame, bit for bit.
fn state_bits(s: &State) -> ([u32; 20], f64, [i32; 6], [bool; 13], u8) {
    (
        [
            s.rpm.to_bits(),
            s.clutch.to_bits(),
            s.clutch_delay.to_bits(),
            s.held_before_launch.to_bits(),
            s.rev_limiter_timer.to_bits(),
            s.v.to_bits(),
            s.dist.to_bits(),
            s.milestone_timer.to_bits(),
            s.wheelspin.to_bits(),
            s.engine_force_prev.to_bits(),
            s.mass.to_bits(),
            s.nitrous_left.to_bits(),
            s.engine_launch_rpm.to_bits(),
            s.qm_time.to_bits(),
            s.hm_time.to_bits(),
            s.mile_time.to_bits(),
            s.t060.to_bits(),
            s.t0100.to_bits(),
            s.spd_qm.to_bits(),
            s.spd_hm.to_bits(),
        ],
        s.t,
        [
            s.gear,
            s.frame_index,
            s.guard_at,
            s.sched_used,
            s.launch_frame,
            s.guard_from,
        ],
        [
            s.has_launched,
            s.has_engaged_clutch_before_launch,
            s.launch_boost_active,
            s.nitrous_armed,
            s.has_used_nitrous,
            s.nitrous_using,
            s.fake_graph_on,
            s.qm_rec,
            s.hm_rec,
            s.mile_rec,
            s.finished,
            s.guard_stay,
            s.guard_planned,
        ],
        s.sm_idx,
    )
}

/// Milestones of lane i after its (plain) frame: the tail of `kernel::step`.
#[inline(always)]
fn lane_milestones<const N: usize>(l: &mut Lanes<N>, car: &Car, i: usize, v_prev: f32) {
    let nd = l.dist[i];
    let nv = l.v[i];
    let mt = l.milestone_timer[i];
    if !bit(l.qm_rec, i) && nd > car.quarter && nv > 0.0f32 {
        l.qm_time[i] = mt - ((nd - car.quarter) / nv);
        setbit(&mut l.qm_rec, i, true);
        l.spd_qm[i] = nv * car.mph;
    }
    if !bit(l.hm_rec, i) && nd > car.half && nv > 0.0f32 {
        l.hm_time[i] = mt - ((nd - car.half) / nv);
        setbit(&mut l.hm_rec, i, true);
        l.spd_hm[i] = nv * car.mph;
    }
    if !bit(l.mile_rec, i) && nd > car.mile && nv > 0.0f32 {
        l.mile_time[i] = mt - ((nd - car.mile) / nv);
        setbit(&mut l.mile_rec, i, true);
    }
    let sm = bit(l.sm1, i) as u8 + bit(l.sm2, i) as u8;
    if sm < 2 {
        let th = if sm != 0 { 100.0f32 } else { 60.0f32 };
        let spd_mph = nv * car.mph;
        if spd_mph >= th {
            let accel = (nv - v_prev) / car.dt;
            let over = nv + th * NEG_MPS_PER_MPH;
            let tm = mt - over / accel;
            if sm != 0 {
                l.t0100[i] = tm;
                setbit(&mut l.sm2, i, true);
            } else {
                l.t060[i] = tm;
                setbit(&mut l.sm1, i, true);
            }
        }
    }
}

/// Run every lane to completion (the `kernel::run` loop condition per lane, no stop frame).
/// `ctls[i]` are the lane controls (all with the same frame_count).
///
/// # Safety
/// The CPU must support the instruction set of `V`, and `V::N == N`.
#[inline(always)]
pub unsafe fn run_lanes<V: LaneVec, const N: usize>(
    l: &mut Lanes<N>,
    car: &Car,
    tn: &Tune,
    ctls: &[Controls],
    distance: f64,
    max_time: f64,
) {
    unsafe { run_lanes_ex::<V, N>(l, car, tn, None, ctls, distance, max_time, -1) }
}

/// `run_lanes` with optional per-lane tunes and a stop frame (2026-09-29am).
///
/// `per_lane[i]` is lane i's tune (any field may differ from `tn` since 2026-09-30aq; the lanes must
/// have been filled with `put` using the same per-lane tunes).  With `stop_frame >= 0` the loop ends when the shared frame index reaches
/// it, after the finish check of that frame, exactly like `kernel::run(.., stop_frame)`.
///
/// # Safety
/// The CPU must support the instruction set of `V`, and `V::N == N`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub unsafe fn run_lanes_ex<V: LaneVec, const N: usize>(
    l: &mut Lanes<N>,
    car: &Car,
    tn: &Tune,
    per_lane: Option<&[Tune]>,
    ctls: &[Controls],
    distance: f64,
    max_time: f64,
    stop_frame: i32,
) {
    unsafe {
        let mut r = LaneRun::<V, N>::new(l, car, tn, per_lane, ctls, distance, max_time);
        r.advance(l, stop_frame);
    }
}

/// A resumable `run_lanes_ex` (2026-09-30au): the loop's car/tune constants, per-lane NOS
/// vectors, the sorted input-event list and the shift cursors are built once and kept across
/// `advance` calls, so a caller that stops at intermediate frames (mid-race abandonment checks)
/// does not rebuild them.  `advance(l, stop)` then `advance(l, -1)` is exactly one
/// `run_lanes_ex(.., -1)`: the loop state lives entirely in `l` plus these monotonic cursors.
pub struct LaneRun<'a, V: LaneVec, const N: usize> {
    car: &'a Car,
    tn: &'a Tune,
    per_lane: Option<&'a [Tune]>,
    ctls: &'a [Controls],
    max_time: f64,
    h: Hoisted,
    nv: NosVecs<V>,
    ev: Events,
    sidx: [usize; N],
    frame_count: i32,
    dist_lim: f32,
    distance: f64,
    /// shift margin: the lanes at the start of each of the last margin + 2 frames
    ring: Vec<Lanes<N>>,
}

impl<'a, V: LaneVec, const N: usize> LaneRun<'a, V, N> {
    /// # Safety
    /// The CPU must support `V`'s instruction set.
    #[inline(always)]
    pub unsafe fn new(
        l: &Lanes<N>,
        car: &'a Car,
        tn: &'a Tune,
        per_lane: Option<&'a [Tune]>,
        ctls: &'a [Controls],
        distance: f64,
        max_time: f64,
    ) -> Self {
        debug_assert_eq!(V::N, N);
        if kernel::grid_verify() {
            for c in ctls {
                kernel::verify_grid(car, c);
            }
        }
        let h = Hoisted::new(car, tn);
        let nv = unsafe { nos_vecs::<V, N>(car, tn, &h, per_lane) };
        let ev = Events::new(ctls, l.frame_index);
        let frame_count = ctls.first().map(|c| c.frame_count).unwrap_or(0);
        // (dist as f64) < distance  <=>  dist < dist_lim, with dist_lim the least binary32 >= distance
        let dist_lim = {
            let f = distance as f32;
            if (f as f64) < distance {
                f.next_up()
            } else {
                f
            }
        };
        LaneRun {
            car,
            tn,
            per_lane,
            ctls,
            max_time,
            h,
            nv,
            ev,
            sidx: [0usize; N],
            frame_count,
            dist_lim,
            distance,
            ring: if car.shift_guard > 0 {
                vec![l.clone(); (car.shift_guard + 1) as usize / KEEP as usize + 2]
            } else {
                Vec::new()
            },
        }
    }

    /// Shift margin: lane `i` meets the redline at the start of frame `r` of its input-free
    /// stretch, so its gear had to be left on `L = max(r - margin - 1, start of the stretch)`.
    /// Takes the lane back to the kept frame at or before `L` (never before the frame it entered
    /// these lanes with: such a lane comes with its plan, or clear through that frame +
    /// margin + 1; the same holds for every kept frame, which this keeps up to date) and replays it to
    /// the shared frame with the reference step.  `at_r`: the lane at `r`, when at hand.
    #[cold]
    #[inline(never)]
    fn replan(&mut self, l: &mut Lanes<N>, i: usize, r: i32, at_r: Option<&State>) {
        let (car, n, fi, fc) = (
            self.car,
            self.car.shift_guard,
            l.frame_index,
            self.frame_count,
        );
        let ti = self.per_lane.map_or(self.tn, |p| &p[i]);
        let from = l.guard_from[i];
        let at = kernel::guard_leave_frame(car, r, from).min(fi);
        let mut s = if at == fi {
            l.get(i)
        } else {
            let b = &self.ring[self.slot(at)];
            debug_assert!(b.frame_index <= at);
            b.get(i)
        };
        let in_gear = |s: &State| s.gear >= 1 && s.gear < car.ngears;
        let mut sidx = 0usize;
        let h = fi + n + 1;
        if from <= s.frame_index && !s.guard_planned {
            // same stretch, no input that counts up to L: its plan is made at L
            while s.frame_index < at {
                kernel::step_hinted_guard(
                    &mut s,
                    car,
                    ti,
                    &self.ctls[i],
                    &mut sidx,
                    None,
                    kernel::GUARD_LAZY,
                );
            }
            let plan = match at_r {
                Some(at_r) => kernel::guard_decide(&s, at_r, car, ti, fc),
                None => kernel::guard_plan(&s, car, ti, fc, i32::MAX),
            };
            kernel::guard_set(&mut s, plan);
        } else if !s.guard_planned && in_gear(&s) {
            let plan = kernel::guard_plan(&s, car, ti, fc, h);
            kernel::guard_set(&mut s, plan);
        }
        loop {
            let b = self.slot(s.frame_index);
            if self.ring[b].frame_index == s.frame_index {
                self.ring[b].put(i, &s, car, ti);
            }
            if s.frame_index >= fi {
                break;
            }
            if !s.running(car, self.distance, self.max_time) {
                s.finished = true;
                break;
            }
            kernel::step_hinted_guard(&mut s, car, ti, &self.ctls[i], &mut sidx, None, h);
        }
        self.sidx[i] = 0;
        l.put(i, &s, car, ti);
    }

    /// Kept-frame slot of frame `f` (frames are kept every `KEEP` frames).
    #[inline(always)]
    fn slot(&self, f: i32) -> usize {
        f.div_euclid(KEEP).rem_euclid(self.ring.len() as i32) as usize
    }

    /// Shift margin: look ahead margin + 1 frames for the lanes of `m` that have no plan
    /// (before an input changes their course, or before they are handed out).
    #[cold]
    #[inline(never)]
    fn look_ahead(&mut self, l: &mut Lanes<N>, m: u32) {
        let (car, n, fi) = (self.car, self.car.shift_guard, l.frame_index);
        let mut m = m & !l.planned & l.used & !l.finished;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            if l.gear[i] < 1 || l.gear[i] >= car.ngears {
                continue;
            }
            let ti = self.per_lane.map_or(self.tn, |p| &p[i]);
            let mut s = l.get(i);
            match kernel::guard_plan(&s, car, ti, self.frame_count, fi + n + 1) {
                plan @ kernel::GuardPlan::Found { r, .. } => {
                    if r - n > fi || l.guard_from[i] >= fi {
                        // L is this very frame
                        kernel::guard_set(&mut s, plan);
                        l.put(i, &s, car, ti);
                        let b = self.slot(fi);
                        if self.ring[b].frame_index == fi {
                            self.ring[b].put(i, &s, car, ti);
                        }
                    } else {
                        self.replan(l, i, r, None);
                    }
                }
                kernel::GuardPlan::Clear => l.planned |= 1 << i,
                kernel::GuardPlan::Unknown => {}
            }
        }
    }

    /// Run until every lane finished, or the shared frame index reaches `stop_frame` (>= 0).
    ///
    /// # Safety
    /// The CPU must support `V`'s instruction set.
    #[inline(always)]
    pub unsafe fn advance(&mut self, l: &mut Lanes<N>, stop_frame: i32) {
        let (car, tn, per_lane, ctls, max_time, frame_count, dist_lim) = (
            self.car,
            self.tn,
            self.per_lane,
            self.ctls,
            self.max_time,
            self.frame_count,
            self.dist_lim,
        );
        let guard = car.shift_guard > 0;
        let step_mode = if guard {
            kernel::GUARD_LAZY
        } else {
            kernel::GUARD_OFF
        };
        // sprint goal (`Car::goal_sm`): the lanes past the goal speed have finished
        let goal = |l: &Lanes<N>| match car.goal_sm {
            0 => 0u32,
            1 => l.sm1,
            _ => l.sm2,
        };
        unsafe {
            loop {
                if guard && l.t < max_time {
                    // Shift margin.  Keep the frame's start, then: lanes without a plan that
                    // start it on the redline had to leave their gear margin + 1 frames ago.
                    let fi = l.frame_index;
                    if fi.rem_euclid(KEEP) == 0 {
                        let b = self.slot(fi);
                        self.ring[b].clone_from(l);
                    }
                    let mut red = 0u32;
                    for i in 0..N {
                        red |= ((kernel::guard_red(l.rpm[i], l.wheelspin[i], car)
                            && l.gear[i] >= 1
                            && l.gear[i] < car.ngears
                            && l.dist[i] < dist_lim) as u32)
                            << i;
                    }
                    red &= l.used & !l.finished & !l.planned & !goal(l);
                    if red != 0 && fi > frame_count.saturating_add(car.shift_guard + 1) {
                        l.planned |= red; // past the throttle window: nothing is shifted
                        red = 0;
                    }
                    while red != 0 {
                        let i = red.trailing_zeros() as usize;
                        red &= red - 1;
                        let at_r = l.get(i);
                        self.replan(l, i, fi, Some(&at_r));
                    }
                }
                let ev = &mut self.ev;
                // loop condition per lane (the clock is shared)
                let active = if l.t < max_time {
                    V::mbits(V::load(l.dist.as_ptr()).lt(V::splat(dist_lim)))
                        & l.used
                        & !l.finished
                        & !goal(l)
                } else {
                    0
                };
                let stopped = l.used & !active & !l.finished;
                if stopped != 0 {
                    let mut m = stopped;
                    while m != 0 {
                        let i = m.trailing_zeros() as usize;
                        m &= m - 1;
                        l.fin_t[i] = l.t;
                        l.fin_frame[i] = l.frame_index;
                    }
                    l.finished |= stopped;
                }
                if active == 0 {
                    break;
                }
                if stop_frame >= 0 && l.frame_index >= stop_frame {
                    if guard {
                        // lanes are handed out with a plan or clear through margin + 1 frames
                        self.look_ahead(l, active);
                    }
                    break;
                }
                let fi = l.frame_index;
                let odd = !l.launched | !l.gear_ge1 | l.boost;
                let mut inputs = ev.at(fi);
                let mut due = 0u32;
                let mut active = active;
                if guard {
                    // an input may change a lane's course: settle what lay ahead without it
                    if inputs & active & !l.planned != 0 {
                        self.look_ahead(l, inputs & active);
                        active &= !l.finished;
                    }
                    // lanes whose margin shift is due (made by the reference step)
                    if kernel::on_grid(kernel::car_grid(car), fi) {
                        for i in 0..N {
                            due |= ((l.guard_at[i] > 0 && fi >= l.guard_at[i] - 1) as u32) << i;
                        }
                    }
                    due &= !l.stay;
                    inputs |= due;
                }
                let (h, nv, sidx) = (&self.h, &self.nv, &mut self.sidx);
                let mut event = active & (inputs | odd);
                let mut plain = active & !event;
                // input lanes that are launched, in gear and without launch boost: their inputs
                // are applied to the lane, then the frame is a plain one (`lane_inputs`)
                let mut thr_one = 0u32;
                let mut checks: Vec<(usize, State)> = Vec::new();
                if !guard && lane_inputs_enabled() {
                    let verify = lane_verify();
                    let mut e = event & !odd;
                    while e != 0 {
                        let i = e.trailing_zeros() as usize;
                        e &= e - 1;
                        if ctls[i].frame_count != frame_count {
                            continue;
                        }
                        let ti = per_lane.map_or(tn, |p| &p[i]);
                        if verify {
                            let mut s = l.get(i);
                            let mut sx = sidx[i];
                            kernel::step_hinted_guard(
                                &mut s, car, ti, &ctls[i], &mut sx, None, step_mode,
                            );
                            checks.push((i, s));
                        }
                        if lane_inputs(l, car, ti, &ctls[i], &mut sidx[i], i, fi) {
                            thr_one |= 1 << i;
                        }
                        plain |= 1 << i;
                        event &= !(1 << i);
                    }
                }
                if plain != 0 {
                    let (cross, v_prev) =
                        plain_frame::<V, N>(l, car, tn, h, nv, plain, fi < frame_count, thr_one);
                    let mut c = cross;
                    while c != 0 {
                        let i = c.trailing_zeros() as usize;
                        c &= c - 1;
                        lane_milestones(l, car, i, v_prev[i]);
                    }
                }
                for (i, want) in checks {
                    // the lane's clock and frame index are the shared ones, advanced below
                    let mut got = l.get(i);
                    got.t = want.t;
                    got.frame_index = want.frame_index;
                    let ti = per_lane.map_or(tn, |p| &p[i]);
                    let g = want.gear.clamp(0, kernel::MAX_GEARS as i32) as usize;
                    assert!(
                        state_bits(&got) == state_bits(&want)
                            && l.combined[i].to_bits() == ti.combined[g].to_bits()
                            && bit(l.gear1, i) == (want.gear == 1)
                            && bit(l.gear_ge1, i) == (want.gear >= 1),
                        "lane input frame {fi} differs from the reference step:\n{got:?}\n{want:?}"
                    );
                    LANE_VERIFIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                // event lanes: exact scalar reference step on their untouched pre-frame state
                let mut e = event;
                while e != 0 {
                    let i = e.trailing_zeros() as usize;
                    e &= e - 1;
                    let mut s = l.get(i);
                    let ti = per_lane.map_or(tn, |p| &p[i]);
                    // 2026-10-06: the lane already holds the fake-graph gate and spin offset of
                    // its launch rpm (`put`) and the loop the grip sample at zero wheelspin; the
                    // reference step takes them instead of re-sampling the curves (`StepHint`).
                    let hint = kernel::StepHint {
                        elr_bits: l.engine_launch_rpm[i].to_bits(),
                        gate_zero: bit(l.gate_zero, i),
                        spin_add: l.spin_add[i],
                        grip_at_zero: h.grip_at_zero,
                    };
                    kernel::step_hinted_guard(
                        &mut s,
                        car,
                        ti,
                        &ctls[i],
                        &mut sidx[i],
                        Some(&hint),
                        step_mode,
                    );
                    l.put_stepped(i, &s, car, ti);
                }
                l.t += car.dt_d;
                l.frame_index = fi + 1;
            }
        }
    }
}

#[cfg(test)]
mod event_tests {
    use super::*;

    /// The packed event list reports, frame by frame, exactly the lanes whose controls have a
    /// shift or the NOS input on that frame (events before the start frame never fire).
    #[test]
    fn packed_events_match_a_direct_scan() {
        let mut seed = 99u64;
        let mut next = |m: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % m
        };
        for round in 0..200 {
            let from = [0, 0, 7, 40, -3][round % 5];
            let ctls: Vec<Controls> = (0..1 + next(32) as usize)
                .map(|_| {
                    let shifts: Vec<i32> = (0..next(8)).map(|_| next(70) as i32 - 5).collect();
                    let nos = (next(4) != 0).then(|| next(70) as i32 - 5);
                    Controls::new(&shifts, nos, 60).unwrap()
                })
                .collect();
            let mut ev = Events::new(&ctls, from);
            for fi in from..80 {
                let mut want = 0u32;
                for (l, c) in ctls.iter().enumerate() {
                    if c.shifts().contains(&fi) || c.nos_frame == fi {
                        want |= 1 << l;
                    }
                }
                assert_eq!(ev.at(fi), want, "round {round} frame {fi}");
            }
        }
        assert!(
            event_key(-1, 31) < event_key(0, 0) && event_key(i32::MIN, 0) < event_key(i32::MAX, 0)
        );
    }
}
