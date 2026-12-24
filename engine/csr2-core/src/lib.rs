//! CSR2 optimizer engine: exact race kernel (scalar reference and SIMD lanes), batched race
//! evaluation, worker pools and CPU topology.
//!
//! Exactness contract: every race value equals the Python reference `Sim.run` (and the C
//! kernel `csr2_sparse_core.h`) bit for bit, on every platform.  Rust guarantees IEEE-754
//! binary32 arithmetic without implicit fused multiply-add or excess precision, so the results
//! do not depend on the compiler, flags, operating system or CPU.

// Two lints are off on purpose, both because of that contract:
// * `neg_cmp_op_on_partial_ord`: `!(x > y)` is true when x or y is NaN, and the kernels and
//   bounds rely on that (a NaN must take the conservative branch); `partial_cmp` forms would only
//   hide it.
// * `manual_clamp`: `f32::clamp` keeps -0.0 and NaN and panics on bad bounds, where the
//   `if x <= lo { lo } ...` / `x.min(hi).max(lo)` chains of the game code give +0.0, a bound, and
//   never panic: not bit-identical.
// * The rest are style lints of newer Rust versions (1.100: `needless_late_init`,
//   `needless_range_loop`, `chunks_exact_to_as_chunks`, `map_or_identity`, `duplicated_attributes`)
//   in the simulation files.  Those files are the engine fingerprint: a purely cosmetic edit would
//   drop every cached result (2026-12-24).  `unknown_lints`: older versions do not know them all.
#![allow(clippy::neg_cmp_op_on_partial_ord, clippy::manual_clamp)]
#![allow(unknown_lints)]
#![allow(
    clippy::needless_late_init,
    clippy::needless_range_loop,
    clippy::chunks_exact_to_as_chunks,
    clippy::map_or_identity,
    clippy::duplicated_attributes
)]

pub mod animation_curve;
pub mod build_domain;
pub mod build_search;
pub mod car_data;
pub mod car_fallback;
pub mod car_repository;
pub mod cpu;
pub mod event_milestones;
pub mod fusion;
pub mod kernel;
pub mod lanes;
pub mod optimizer_context;
pub mod optimizer_request;
pub mod pool;
pub mod prerace;
pub mod prize_cars;
pub mod race_setup;
pub mod result_cache;
pub mod search_context;
pub mod sha256;
pub mod simd;
pub mod stage_numbers;
pub mod sweep;
pub mod trace;
pub mod track_conditions;
pub mod tunecert;
pub mod tuneproof;

pub use kernel::{Car, Controls, Pre, State, Tune};

/// mimalloc as the process allocator (2026-10-13): the searches allocate and free many small
/// buffers on every worker; the platform allocators (most of all the Windows heap) serialize
/// part of that.  Allocation never affects a result.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod control_search;

pub mod shift_table;
pub mod tune_setup;

pub mod firewall;
pub mod game_assets;
pub mod metadata;
pub mod net;
pub mod new_cars;
pub mod online_cache;
pub mod pipeline;
pub mod project_paths;
pub mod race_cache;
pub mod report;
pub mod tune_search;
pub mod unity;
pub mod webinfo;
