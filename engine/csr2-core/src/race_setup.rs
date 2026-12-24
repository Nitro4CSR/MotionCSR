//! Persistent native race setup tying a built car, tune setup, pre-race state and exact race
//! kernel together.  This is the migration boundary that removes Python car dictionaries and
//! Python `Sim` construction from launch-state generation and live-player race evaluation.

use crate::kernel::{self, Car, Controls, Pre, State, Tune};
use crate::prerace::{self, PreCar, PreState};
use crate::tune_setup::TuneSetup;

#[derive(Clone)]
pub struct RaceSetup {
    pub car: Car,
    pub tune_setup: TuneSetup,
    pub pre_car: PreCar,
}

#[inline]
fn pre_from_state(s: &PreState) -> Pre {
    let (rpm, rev_timer, launched, engaged, held) = s.pre_tuple();
    Pre {
        rpm,
        rev_timer,
        launched,
        engaged,
        held,
        launch_frame: 0,
    }
}

impl RaceSetup {
    pub fn new(car: Car, tune_setup: TuneSetup, pre_car: PreCar) -> Self {
        Self {
            car,
            tune_setup,
            pre_car,
        }
    }

    pub fn reset_state(&self) -> PreState {
        PreState::from_reset(&self.pre_car)
    }

    pub fn full_throttle_state(&self, frames: i64) -> PreState {
        let mut st = self.reset_state();
        for _ in 0..frames.max(0) {
            st.step(&self.pre_car, 1.0, false, false, false);
        }
        st
    }

    /// Exact port of `Scenario.launch_family`: locate the first repeating limiter snapshot.
    pub fn launch_family(&self) -> (i64, i64) {
        let mut st = self.reset_state();
        let mut snaps: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(140);
        for _ in 0..140 {
            snaps.push((
                st.current_rpm,
                st.rev_limiter_timer,
                st.throttle,
                st.target_rpm,
            ));
            st.step(&self.pre_car, 1.0, false, false, false);
        }
        for start in 8usize..120usize {
            for per in 1usize..9usize {
                let mut same = true;
                for i in 0..=per {
                    if snaps[start + i] != snaps[start + i + per] {
                        same = false;
                        break;
                    }
                }
                if same {
                    return (start as i64, per as i64);
                }
            }
        }
        (36, 1)
    }

    /// Exact port of `Scenario.launch_bounds` for the clutch-disabled held-throttle launch domain.
    pub fn launch_bounds(&self, max_release: i64, max_reapply: i64) -> (i64, i64) {
        let max_release = max_release.max(1);
        let max_reapply = max_reapply.max(1);
        let (start, _) = self.launch_family();

        let mut st = self.reset_state();
        for _ in 0..start {
            st.step(&self.pre_car, 1.0, false, false, false);
        }
        let mut prev = st.current_rpm as f64;
        let mut r_bound = max_release;
        for r in 1..=max_release {
            st.step(&self.pre_car, 0.0, false, false, false);
            let cur = st.current_rpm as f64;
            if cur >= prev - 1.0e-3 && r > 8 {
                r_bound = max_release.min(r + 8);
                break;
            }
            prev = cur;
        }

        let mut st2 = self.reset_state();
        for _ in 0..start {
            st2.step(&self.pre_car, 1.0, false, false, false);
        }
        for _ in 0..r_bound {
            st2.step(&self.pre_car, 0.0, false, false, false);
        }
        let mut hist: Vec<f64> = Vec::with_capacity(max_reapply as usize);
        let mut k_bound = max_reapply;
        for _ in 0..max_reapply {
            st2.step(&self.pre_car, 1.0, false, false, false);
            hist.push(st2.current_rpm as f64);
            let n = hist.len();
            if n > 2 && hist[n - 1] <= hist[n - 2] + 1.0e-3 {
                k_bound = max_reapply.min(n as i64 + 4);
                break;
            }
        }
        (40.max(r_bound), 8.max(k_bound))
    }

    pub fn launch_state(&self, phase: i64, release: i64, reapply: i64) -> PreState {
        let (start, _) = self.launch_family();
        let mut st = self.reset_state();
        for _ in 0..(start + phase).max(0) {
            st.step(&self.pre_car, 1.0, false, false, false);
        }
        for _ in 0..release.max(0) {
            st.step(&self.pre_car, 0.0, false, false, false);
        }
        for _ in 0..reapply.max(0) {
            st.step(&self.pre_car, 1.0, false, false, false);
        }
        st
    }

    pub fn launch_state5(
        &self,
        phase: i64,
        release: i64,
        reapply: i64,
        release2: i64,
        reapply2: i64,
    ) -> PreState {
        let (start, _) = self.launch_family();
        let mut st = self.reset_state();
        for (throttle, count) in [
            (1.0f32, start + phase),
            (0.0f32, release),
            (1.0f32, reapply),
            (0.0f32, release2),
            (1.0f32, reapply2),
        ] {
            for _ in 0..count.max(0) {
                st.step(&self.pre_car, throttle, false, false, false);
            }
        }
        st
    }

    pub fn launch_table(
        &self,
        cycle_start: i64,
        period: i64,
        rmax: i64,
        kmax: i64,
    ) -> Vec<(crate::prerace::PreTuple, [i64; 3])> {
        // (the race car's input grid: `kernel::car_grid`)
        let grid = crate::kernel::car_grid(&self.car);
        prerace::launch_table(&self.pre_car, cycle_start, period, rmax, kmax, grid)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn polish_4seg(
        &self,
        start: i64,
        per: i64,
        r_lo: i64,
        r_hi: i64,
        k_hi: i64,
        extra: i64,
        launch_frame: i64,
    ) -> Vec<(crate::prerace::PreTuple, [i64; 5])> {
        prerace::polish_4seg(
            &self.pre_car,
            start,
            per,
            r_lo,
            r_hi,
            k_hi,
            extra,
            launch_frame,
            crate::kernel::car_grid(&self.car),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_value(
        &self,
        fd: f64,
        nr: f64,
        tp: f64,
        pre: &PreState,
        shifts: &[i32],
        nos_frame: Option<i32>,
        frame_count: i32,
        distance: f64,
        max_time: f64,
        metric: i32,
    ) -> Result<Option<f64>, String> {
        if !State::frames_fit(&self.car, 0, max_time) {
            return Err("max_time too large for the frame counter".into());
        }
        let constants = self.tune_setup.constants(fd, nr, tp)?;
        let tune = Tune::from_values(self.car.ngears, &constants)?;
        let ctl = Controls::new(shifts, nos_frame, frame_count)?;
        let p = pre_from_state(pre);
        let mut st = State::init(&self.car, &tune, &p);
        kernel::run(&mut st, &self.car, &tune, &ctl, distance, max_time, -1);
        Ok(st.metric_value(metric))
    }
}
