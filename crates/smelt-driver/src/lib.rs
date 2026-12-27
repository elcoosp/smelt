//! `smelt-driver` — SMELT-CORE's resident compile driver (`docs/
//! ARCHITECTURE.md` §2.3): the rustc-linked half of the driver crate.
//!
//! > "`smelt-driver` — persistent worker pool (`compiler_entrypoint`
//! >  loop), FileLoader VFS, MetadataLoader CAS bridge, `-Cincremental`
//! >  RAM, FE/CG DAG scheduler"
//!
//! This crate owns the three pieces that link the sysroot's rustc private
//! crates, and nothing else:
//!
//! * [`vfs`] — the CAS-backed source VFS, boxed into
//!   `rustc_interface::Config.file_loader` (§2.3.3).
//! * [`metadata`] — the CAS metadata bridge implementing the real
//!   `rustc_metadata::MetadataLoader` (§2.3.4); it goes live behind the
//!   backend when `smelt-codegen` lands (row M2's plugin slice).
//! * [`worker`] — the persistent loop: one job, one
//!   `rustc_driver_impl::compiler_entrypoint` session, one RAM incremental
//!   directory (§2.3.1, §2.3.5).
//!
//! The coordinator side — [`proto`], the pool, the scheduler, the
//! build-script and native shims, the proc-macro plan, the speculation
//! path — is rustc-free and lives in `smelt-engine`, which this crate
//! re-exports wholesale so the acceptance suites and benches keep their
//! `smelt_driver::` paths. The `smelt` CLI depends on `smelt-engine`
//! alone: it never links a sysroot dylib (W105).
//!
//! Toolchain honesty: the crate is nightly-only by the plan's own header
//! ("pinned nightly, zero rustc source patches") and `rust-toolchain.toml`
//! pins the exact nightly its `rustc-dev` component's APIs are written
//! against. The cas cores (`smelt_cas`) stay the decision layer; this crate
//! is the real I/O edge that drives them.
//!
//! [`vfs`]: crate::vfs
//! [`metadata`]: crate::metadata
//! [`worker`]: crate::worker
//! [`proto`]: smelt_engine::proto

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

pub mod metadata;
pub mod vfs;
pub mod worker;

pub use smelt_engine::{
    BuildReport, BuildRequest, BuildScriptOutcome, BuildScriptPlan, BuildScriptPrior, BuildSession,
    CacheSource, Certificate, ClosureLedger, ClosureMemberRun, DriverError, GenerationRecord,
    MacroDepPlan, MacroDepPrior, NativeOutcome, NativePrior, PollBoundary, PollCommit,
    PollLatencyRow, Pool, ProcMacroOutcome, ProcMacroPlan, ProcMacroPrior, SchedAudit, SchedRun,
    SchedTrace, SchedViolation, ShimRoute, ShimRun, SpeculationOutcome, UnitOutcome, UnitRecord,
    UnitWhy, WhySummary, checkout_key, decide_registry_source, generation_certificate,
    generation_certificate_key, incremental_root, latest_generation_record,
    macro_dep_disambiguator, macro_dep_input_key, macro_dep_prior_key, parse_cc_argv,
    poll_latency_row, poll_tick_ms, proc_macro_prior_key, route_cc_argv, run_build, run_why,
    shim_env, speculate_unit, speculation_fresh, tree_fold,
};
pub use smelt_engine::{
    build_script, native, pool, proc_macro, proto, sched, speculate, trace_file,
};
