//! Utilization trace (2026-10-01aw, diagnostics only; never affects results).
//!
//! With CSR2_UTIL_TRACE=<file> every `pool::run` call records (worker, start, end, call site) and a
//! sampler thread records the process CPU time every 5 ms; `dump` writes both to the file.  The
//! offline analysis shows which stages leave workers idle at a given thread count.

use std::panic::Location;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Tr {
    t0: Instant,
    events: Mutex<Vec<(usize, f64, f64, &'static Location<'static>)>>,
    samples: Mutex<Vec<(f64, f64)>>,
}

fn tr() -> Option<&'static Tr> {
    static T: OnceLock<Option<Tr>> = OnceLock::new();
    T.get_or_init(|| {
        std::env::var_os("CSR2_UTIL_TRACE")?;
        // same clock origin as the stderr stage trace (CSR2_TRACE=1)
        Some(Tr {
            t0: *crate::pool::TRACE_T0.get_or_init(Instant::now),
            events: Mutex::new(Vec::new()),
            samples: Mutex::new(Vec::new()),
        })
    })
    .as_ref()
}

/// Process CPU seconds (user + system), or NaN where unsupported.
pub fn process_cpu() -> f64 {
    #[cfg(target_os = "linux")]
    {
        #[repr(C)]
        struct Ts {
            s: i64,
            ns: i64,
        }
        unsafe extern "C" {
            fn clock_gettime(clk: i32, ts: *mut Ts) -> i32;
        }
        let mut ts = Ts { s: 0, ns: 0 };
        // SAFETY: plain libc call with a valid out pointer; CLOCK_PROCESS_CPUTIME_ID = 2.
        if unsafe { clock_gettime(2, &mut ts) } == 0 {
            return ts.s as f64 + ts.ns as f64 * 1e-9;
        }
        f64::NAN
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Ft {
            lo: u32,
            hi: u32,
        }
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn GetProcessTimes(
                h: *mut std::ffi::c_void,
                c: *mut Ft,
                e: *mut Ft,
                k: *mut Ft,
                u: *mut Ft,
            ) -> i32;
        }
        let (mut c, mut e, mut k, mut u) =
            (Ft::default(), Ft::default(), Ft::default(), Ft::default());
        // SAFETY: kernel32 calls with valid out pointers; the pseudo handle needs no closing.
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } != 0 {
            let f = |x: &Ft| ((x.hi as u64) << 32 | x.lo as u64) as f64 * 1e-7;
            return f(&k) + f(&u);
        }
        f64::NAN
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        f64::NAN
    }
}

/// Start the CPU sampler (once) when tracing is on.
pub fn start() {
    static S: OnceLock<()> = OnceLock::new();
    if let Some(t) = tr() {
        S.get_or_init(|| {
            std::thread::spawn(move || {
                loop {
                    let w = t.t0.elapsed().as_secs_f64();
                    let c = process_cpu();
                    t.samples.lock().unwrap().push((w, c));
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            });
        });
    }
}

/// Time `f` as one event of `site` (only when tracing).
#[inline]
pub fn span<R>(site: &'static Location<'static>, f: impl FnOnce() -> R) -> R {
    match tr() {
        None => f(),
        Some(t) => {
            let a = t.t0.elapsed().as_secs_f64();
            let r = f();
            let b = t.t0.elapsed().as_secs_f64();
            let w = rayon::current_thread_index().map_or(usize::MAX, |i| i);
            t.events.lock().unwrap().push((w, a, b, site));
            r
        }
    }
}

/// Write the trace to the CSR2_UTIL_TRACE file.
pub fn dump() {
    let Some(t) = tr() else { return };
    let Some(path) = std::env::var_os("CSR2_UTIL_TRACE") else {
        return;
    };
    let mut s = String::new();
    for (w, a, b, l) in t.events.lock().unwrap().iter() {
        s.push_str(&format!(
            "E {} {:.6} {:.6} {}:{}\n",
            *w as i64,
            a,
            b,
            l.file(),
            l.line()
        ));
    }
    for (w, c) in t.samples.lock().unwrap().iter() {
        s.push_str(&format!("S {:.6} {:.6}\n", w, c));
    }
    let _ = std::fs::write(path, s);
}
