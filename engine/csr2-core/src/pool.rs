//! Worker thread pools (one per requested size).
//!
//! Pools are keyed by process id as well: a pool created before a `fork()` (Python
//! multiprocessing on Linux) has no threads in the child, so the child builds its own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rayon::ThreadPool;

/// Worker pools by (process id, thread count, tag).
type PoolMap = HashMap<(u32, usize, usize), Arc<ThreadPool>>;

static POOLS: OnceLock<Mutex<PoolMap>> = OnceLock::new();

fn get_pool(threads: usize) -> Arc<ThreadPool> {
    get_tagged_pool(threads, 0)
}

/// A pool of `threads` workers of its own (`tag` > 0): tasks never move between pools of
/// different tags.
fn get_tagged_pool(threads: usize, tag: usize) -> Arc<ThreadPool> {
    let pid = std::process::id();
    let map = POOLS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut m = map.lock().unwrap_or_else(|e| e.into_inner());
    if m.keys().any(|k| k.0 != pid) {
        // Inherited across fork: the parent's worker threads do not exist here.  Never drop
        // those pools (their threads cannot be joined); leak them.
        let stale: Vec<_> = m.keys().filter(|k| k.0 != pid).cloned().collect();
        for k in stale {
            if let Some(p) = m.remove(&k) {
                std::mem::forget(p);
            }
        }
    }
    m.entry((pid, threads, tag))
        .or_insert_with(|| {
            Arc::new(
                rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .thread_name(move |i| {
                        if tag == 0 {
                            format!("csr2-worker-{i}")
                        } else {
                            format!("csr2-worker-{tag}-{i}")
                        }
                    })
                    .build()
                    .expect("thread pool"),
            )
        })
        .clone()
}

/// Run `f` on a pool of `threads` workers (parallel iterators inside `f` use that pool).
///
/// Nested calls (2026-09-29al): when the caller already runs on a worker of one of these pools,
/// `f` runs inline and its parallel iterators join the caller's pool.  Outer levels (independent
/// builds, independent tune keys) and inner lane batches then share one set of workers instead
/// of funnelling every inner call through a separate, shared pool (the 1-thread pool would
/// serialize all concurrent callers).  Results never depend on this: every parallel collect is
/// index-ordered and batch boundaries depend on the SIMD lane width only.
#[track_caller]
pub fn run<R: Send>(threads: usize, f: impl FnOnce() -> R + Send) -> R {
    let site = std::panic::Location::caller();
    crate::trace::span(site, || run_inner(threads, f))
}

fn run_inner<R: Send>(threads: usize, f: impl FnOnce() -> R + Send) -> R {
    if rayon::current_thread_index().is_some() {
        return f();
    }
    let threads = threads.clamp(1, 1024);
    if threads == 1 {
        // sequential: a 1-thread pool keeps rayon iterators on this worker
        return get_pool(1).install(f);
    }
    get_pool(threads).install(f)
}

/// `run` on a pool of its own (`tag` >= 1, 2026-10-31): the 30 FPS input phases of one request
/// run side by side, each on its own workers (nested `run` calls inside `f` stay on that pool).
pub fn run_tagged<R: Send>(tag: usize, threads: usize, f: impl FnOnce() -> R + Send) -> R {
    let threads = threads.clamp(1, 1024);
    get_tagged_pool(threads, tag.max(1)).install(f)
}

/// Outer parallel tasks currently running (2026-09-30ao): build-level screens / finalists, tune-key
/// jobs, global-scan candidates.  Used only to decide whether spare threads exist for speculative
/// or finer-grained inner work; never affects any result.
static ACTIVE_OUTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub struct OuterTask(());

impl Drop for OuterTask {
    fn drop(&mut self) {
        ACTIVE_OUTER.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Mark the current closure as one outer parallel task for as long as the guard lives.
pub fn outer_task() -> OuterTask {
    ACTIVE_OUTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    OuterTask(())
}

/// Whether at least two worker threads per running outer task are available.
pub fn has_spare(threads: usize) -> bool {
    let active = ACTIVE_OUTER
        .load(std::sync::atomic::Ordering::Relaxed)
        .max(1);
    threads >= 2 * active
}

/// Speculative control-search prefetch switch (CSR2_NO_SPEC=1 disables; A/B benchmarks).
static FINISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FINISH_CUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// "Finish now" (2026-10-07): the user asks for the best complete result found so far.  The
/// searches poll `finish_requested` between stages and skip the remaining ones.
pub fn request_finish() {
    FINISH.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether to skip the work that would follow.  A caller that sees `true` must skip it: the
/// result is then marked as stopped early and is not cached.
pub fn finish_requested() -> bool {
    let on = FINISH.load(std::sync::atomic::Ordering::Relaxed);
    if on {
        FINISH_CUT.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    on
}

/// Whether any search stage was skipped on a finish request.
pub fn finished_early() -> bool {
    FINISH_CUT.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn speculation_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CSR2_NO_SPEC").is_none())
}

/// Certificate / search-pass overlap switch (CSR2_NO_OVERLAP=1 disables; A/B benchmarks).
pub fn stage_overlap_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CSR2_NO_OVERLAP").is_none())
}

/// Half-width batch splitting switch (CSR2_NO_SPLIT=1 disables; A/B benchmarks).
pub fn split_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CSR2_NO_SPLIT").is_none())
}

/// Default worker count: CSR2_THREADS if set, else every logical CPU available to the process.
pub fn default_threads() -> usize {
    if let Ok(s) = std::env::var("CSR2_THREADS")
        && let Ok(n) = s.trim().parse::<usize>()
        && n >= 1
    {
        return n;
    }
    crate::cpu::info().logical
}

/// Stage timing trace on stderr (CSR2_TRACE=1; diagnostics only, never affects results).
pub fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CSR2_TRACE").is_some())
}

static TRACE_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) static TRACE_T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Stage timer for one pipeline: `lap(stage)` prints the time since the previous lap.
pub struct Trace {
    id: usize,
    last: std::time::Instant,
}

impl Trace {
    pub fn new(what: &str) -> Option<Trace> {
        if !trace_on() {
            return None;
        }
        let t0 = *TRACE_T0.get_or_init(std::time::Instant::now);
        start_cpu_sampler();
        let id = TRACE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = std::time::Instant::now();
        eprintln!(
            "[trace {:7.3}] p{id} begin {what} (outer tasks {})",
            (now - t0).as_secs_f64(),
            ACTIVE_OUTER.load(std::sync::atomic::Ordering::Relaxed)
        );
        Some(Trace { id, last: now })
    }

    pub fn lap(&mut self, stage: &str) {
        let t0 = *TRACE_T0.get_or_init(std::time::Instant::now);
        let now = std::time::Instant::now();
        eprintln!(
            "[trace {:7.3}] p{} {stage:<22} {:8.3} s",
            (now - t0).as_secs_f64(),
            self.id,
            (now - self.last).as_secs_f64()
        );
        self.last = now;
    }
}

/// One-line trace event with the absolute trace clock.
pub fn trace_event(msg: &str) {
    if !trace_on() {
        return;
    }
    let t0 = *TRACE_T0.get_or_init(std::time::Instant::now);
    eprintln!(
        "[trace {:7.3}] {msg} (outer tasks {})",
        t0.elapsed().as_secs_f64(),
        ACTIVE_OUTER.load(std::sync::atomic::Ordering::Relaxed)
    );
}

/// `lap` on an optional trace.
pub fn lap(t: &mut Option<Trace>, stage: &str) {
    if let Some(t) = t.as_mut() {
        t.lap(stage);
    }
}

/// Fast non-cryptographic hasher for the race memo tables (2026-09-30ao; FxHash-style).  Hash
/// maps never decide results (the default hasher is randomly seeded per process already), so the
/// hasher only changes speed.
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    h: u64,
}

impl FxHasher {
    #[inline]
    fn add(&mut self, x: u64) {
        self.h = (self.h.rotate_left(5) ^ x).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut c = bytes.chunks_exact(8);
        for w in &mut c {
            self.add(u64::from_le_bytes(w.try_into().unwrap()));
        }
        for &b in c.remainder() {
            self.add(b as u64);
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.add(i as u32 as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn write_isize(&mut self, i: isize) {
        self.add(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.h
    }
}

pub type FxBuild = std::hash::BuildHasherDefault<FxHasher>;
pub type FxHashMap<K, V> = std::collections::HashMap<K, V, FxBuild>;
pub type FxHashSet<K> = std::collections::HashSet<K, FxBuild>;

/// Process CPU time in seconds (all threads), where available.
pub fn process_cpu_seconds() -> Option<f64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default, Clone, Copy)]
        struct FileTime {
            lo: u32,
            hi: u32,
        }
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn GetProcessTimes(
                h: *mut core::ffi::c_void,
                creation: *mut FileTime,
                exit: *mut FileTime,
                kernel: *mut FileTime,
                user: *mut FileTime,
            ) -> i32;
        }
        let (mut c, mut e, mut k, mut u) = Default::default();
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        if ok == 0 {
            return None;
        }
        let f = |t: FileTime| ((t.hi as u64) << 32 | t.lo as u64) as f64 * 1e-7;
        Some(f(k) + f(u))
    }
    #[cfg(unix)]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let r = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
        (r == 0).then_some(ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9)
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

/// CPU sampler (CSR2_CPU_TRACE=<file>, diagnostics only): every 20 ms one line
/// "<trace clock s> <busy threads over the interval>".
fn start_cpu_sampler() {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    STARTED.get_or_init(|| {
        let Some(path) = std::env::var_os("CSR2_CPU_TRACE") else {
            return;
        };
        let Ok(mut f) = std::fs::File::create(path) else {
            return;
        };
        let t0 = *TRACE_T0.get_or_init(std::time::Instant::now);
        std::thread::spawn(move || {
            use std::io::Write;
            let mut last_t = t0.elapsed().as_secs_f64();
            let mut last_c = process_cpu_seconds().unwrap_or(0.0);
            loop {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let t = t0.elapsed().as_secs_f64();
                let c = process_cpu_seconds().unwrap_or(0.0);
                let _ = writeln!(f, "{t:.3} {:.2}", (c - last_c) / (t - last_t).max(1e-9));
                last_t = t;
                last_c = c;
            }
        });
    });
}
