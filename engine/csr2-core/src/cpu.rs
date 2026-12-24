//! CPU topology for the core-count setting: logical CPUs available to this process, physical
//! cores, simultaneous multithreading (Hyper-Threading / SMT), Apple performance / efficiency
//! cores, and the SIMD instruction set used by the lane kernel.

#[derive(Clone, Debug)]
pub struct CpuInfo {
    /// Logical CPUs this process may use (respects affinity masks and container CPU quotas).
    pub logical: usize,
    /// Physical cores.
    pub physical: usize,
    /// Logical CPUs per physical core > 1 (Hyper-Threading / SMT enabled).
    pub smt: bool,
    /// Apple Silicon: performance / efficiency cores (None elsewhere).
    pub performance_cores: Option<usize>,
    pub efficiency_cores: Option<usize>,
    /// Lane kernel in use (instruction set x lanes, e.g. "avx2x16", "avx512x32", "sse2x16").
    pub isa: &'static str,
    /// Races per lane batch.
    pub lanes: usize,
}

pub fn info() -> CpuInfo {
    let logical = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1);
    let physical = num_cpus::get_physical().max(1);
    let (performance_cores, efficiency_cores) = apple_perf_levels();
    CpuInfo {
        logical,
        physical: physical.min(logical.max(physical)),
        smt: num_cpus::get() > physical,
        performance_cores,
        efficiency_cores,
        isa: crate::sweep::isa(),
        lanes: crate::sweep::lane_width(),
    }
}

#[cfg(target_os = "macos")]
fn apple_perf_levels() -> (Option<usize>, Option<usize>) {
    fn sysctl_u32(name: &str) -> Option<usize> {
        let cname = std::ffi::CString::new(name).ok()?;
        let mut value: u32 = 0;
        let mut len: libc::size_t = std::mem::size_of::<u32>() as libc::size_t;
        // SAFETY: valid NUL-terminated name, output buffer of the size passed.
        let rc = unsafe {
            libc::sysctlbyname(
                cname.as_ptr(),
                &mut value as *mut u32 as *mut libc::c_void,
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0).then_some(value as usize)
    }
    let levels = sysctl_u32("hw.nperflevels").unwrap_or(1);
    if levels < 2 {
        return (None, None);
    }
    (
        sysctl_u32("hw.perflevel0.physicalcpu"),
        sysctl_u32("hw.perflevel1.physicalcpu"),
    )
}

#[cfg(not(target_os = "macos"))]
fn apple_perf_levels() -> (Option<usize>, Option<usize>) {
    (None, None)
}
