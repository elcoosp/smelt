//! `smelt-engine` — SMELT-CORE's coordinator engine (`docs/
//! ARCHITECTURE.md` §2.3), the rustc-free half of the driver crate:
//!
//! > "`smelt-driver` — persistent worker pool (`compiler_entrypoint`
//! >  loop), FileLoader VFS, MetadataLoader CAS bridge, `-Cincremental`
//! >  RAM, FE/CG DAG scheduler"
//!
//! The worker side of that sentence — the `compiler_entrypoint` loop, the
//! `FileLoader` VFS and the `MetadataLoader` bridge — links the rustc private
//! crates and lives in `smelt-driver`. Everything the coordinator does
//! lives here, and none of it touches rustc: the pool talks to the worker
//! processes over the [`proto`] pipe pair, so the `smelt` CLI links this
//! crate alone and never loads the sysroot dylibs at start-up.
//!
//! The crate's pieces, each quoting its plan section:
//!
//! * [`proto`] — the coordinator↔worker wire language for the
//!   `Command::spawn` × N pool (§2.3.1).
//! * [`pool`] — the coordinator engine: ingest by content, explain-driven
//!   no-op path, schedule, harvest, commit (§1.4, §2.3.2).
//! * [`sched`] — the two-phase FE/CG DAG scheduler and its audit surface.
//! * [`build_script`] — the §3.2 build-script execution half: the real
//!   spawned-process edge the plan defers to the driver, wrapping
//!   `smelt_cas::drive_rerun` with a compiled host binary, a sandboxed
//!   spawn, `cargo:` directive parsing, CAS-cached `OUT_DIR`, and the
//!   reader-key join (W32).
//! * [`native`] — the §3.3 `cc` native objects execution half: a `CC`
//!   wrapper shim the driver injects into the build-script env, wrapping
//!   `smelt_cas::drive_native` with a real `cc` delegation, a CAS-keyed
//!   `.o`, and a copy-only restore for mutable objects (W33).
//! * [`proc_macro`] — the §3.1 proc-macro honest host path: a `[lib]
//!   proc-macro = true` crate recognized at graph ingestion (a workspace
//!   member's manifest, or — W42 — a registry-sourced package's pinned cache
//!   tree manifest), compiled to a host proc-macro dylib through a real
//!   worker (stock rustc — the §3.1 "falls back to stock rustc" clause
//!   satisfied by construction), keyed by content + the worker's recorded
//!   reads via `smelt_cas::drive_sandbox`, and passed to dependent consumer
//!   sessions as `--extern` (W34; W42 rides the W36 registry resolution for
//!   the recognition, keyed (package, version)).
//! * [`speculate`] — the idle-worker front-end session the §1.4 `smelt
//!   watch` lifecycle speculates the edited item on (§1.4 2b, W30): one
//!   real worker process, one stock FE attempt, the session's read-list
//!   returned for the warm hand-off.
//! * [`trace_file`] — the phase-trace writer the `SMELT_TRACE` env feeds.
//!
//! Toolchain honesty: the crate is nightly-only by the plan's own header
//! ("pinned nightly, zero rustc source patches") and `rust-toolchain.toml`
//! pins the exact nightly its scheduler is written against — but it links
//! no `rustc_private` crate, so the CLI that depends on it pays no sysroot
//! load. The cas cores (`smelt_cas`) stay the decision layer; this crate
//! is the real I/O edge that drives them.
//!
//! [`proto`]: crate::proto
//! [`pool`]: crate::pool
//! [`sched`]: crate::sched
//! [`build_script`]: crate::build_script
//! [`native`]: crate::native
//! [`proc_macro`]: crate::proc_macro
//! [`speculate`]: crate::speculate
//! [`trace_file`]: crate::trace_file

pub mod build_script;
pub mod daemon;
pub mod native;
pub mod pool;
pub mod proc_macro;
pub mod proto;
pub mod sched;
pub mod speculate;
pub mod trace_file;

pub use build_script::{
    BuildScriptOutcome, BuildScriptPlan, BuildScriptPrior, CacheSource, decide_registry_source,
};
pub use native::{
    NativeOutcome, NativePrior, ShimRoute, ShimRun, parse_cc_argv, route_cc_argv, shim_env,
};
pub use pool::{
    BuildReport, BuildRequest, BuildSession, Certificate, DriverError, GenerationRecord, Pool,
    UnitOutcome, UnitRecord, UnitWhy, WhySummary, checkout_answer, generation_certificate,
    generation_certificate_key, incremental_root, latest_generation_record, run_build, run_why,
};
pub use proc_macro::{
    ClosureLedger, ClosureMemberRun, MacroDepPlan, MacroDepPrior, ProcMacroOutcome, ProcMacroPlan,
    ProcMacroPrior, checkout_key, macro_dep_disambiguator, macro_dep_input_key,
    macro_dep_prior_key, proc_macro_prior_key, tree_fold,
};
pub use sched::{
    PollBoundary, PollCommit, PollLatencyRow, SchedAudit, SchedRun, SchedTrace, SchedViolation,
    poll_latency_row, poll_tick_ms, speculation_fresh,
};
pub use speculate::{SpeculationOutcome, speculate_unit};
