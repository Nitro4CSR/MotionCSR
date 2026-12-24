//! What the engine fingerprint (the result cache's `engine` key) covers.  Shared by `build.rs`,
//! which hashes it, and the result-cache tests, which check that it stays complete.
//!
//! The fingerprint covers the simulation and everything that decides a result: every compiled
//! `src/**/*.rs` file except the ones below, the entries of `SIM_DEPS` in this crate's
//! `Cargo.toml`, their resolved versions in `Cargo.lock` (with everything they depend on) and the
//! workspace's `[profile.release]`.  The files below can never change a result, so editing them
//! (or the package version) keeps every cached result.

/// Source files (relative to `src/`, a trailing `/` for a folder) outside the fingerprint.
pub const NOT_SIMULATION: &[&str] = &[
    // the launcher, its windows and the optimizer's command line
    "bin/",
    // game-data download, Unity asset reading and installation (the data a result uses is in the
    // per-car performance fingerprint, the cache key's `data`)
    "game_assets.rs",
    "unity.rs",
    // web UI car information
    "webinfo.rs",
    "prize_cars.rs",
    "new_cars.rs",
    // Windows firewall rule, folder lookup, CPU topology (thread count), utilization trace
    "firewall.rs",
    "project_paths.rs",
    "cpu.rs",
    "trace.rs",
    // the cache store, the shared relay behind it, its hash, the request number format of the
    // command line
    "result_cache.rs",
    "online_cache.rs",
    // HTTP(S) (curl or the built-in client)
    "net.rs",
    "sha256.rs",
    "stage_numbers.rs",
    // module list and allocator
    "lib.rs",
];

/// The external crates the simulation files use.
pub const SIM_DEPS: &[&str] = &["libc", "libm", "rayon", "serde_json"];

/// Whether `rel` (a path below `src/`, `/` separators) is outside the fingerprint.
pub fn not_simulation(rel: &str) -> bool {
    NOT_SIMULATION.iter().any(|p| {
        if p.ends_with('/') {
            rel.starts_with(p)
        } else {
            rel == *p
        }
    })
}
