//! `smelt` — the CLI + coordinator of SMELT-CORE (`docs/ARCHITECTURE.md` §1.1):
//!
//! > "`smelt` (CLI + coordinator)
//! >   • Cargo metadata/graph ingestion (never runs cargo builds)
//! >   • kqueue/inotify watcher + generation certificate
//! >   • global memfd jobserver
//! >   • commands: build run test watch why du gc"
//!
//! §2.1 assigns this crate the command surface and the coordinator role.
//! This module tree is that surface: it parses argv into the plan's seven
//! commands and executes them against the `smelt-cas` and `smelt-image`
//! seams. Per §4.2 the rows land in order, so the commands whose rows have
//! landed are real and the others refuse by naming the roadmap row that
//! owns them:
//!
//! | command | status | row |
//! | --- | --- | --- |
//! | `smelt du [dir]` | real: walks the tree and reports §1.4 accounting | M1 |
//! | `smelt build` | real: compiles the unit graph through the worker pool (§1.4 steps 1–6, slice 1: lib units, stock LLVM) | M2 |
//! | `smelt build --release` | real: the same lifecycle at the release profile, exporting the emitted ingots as the §2.5.6 release image — compact layout, deterministic content UUID, one-`pwritev`-pass cold write (§5 W22); the artifact reopens and executes through the §2.5.4 GOT publish (`release::execute_artifact`) | M4 |
//! | `smelt why [crate]` | real: diffs the two latest generations' recorded reads | M2 |
//! | `smelt run` | real: cold path + hot-reload loop — builds, links the emitted ingots into the §2.5.1 dev image, executes through the §2.5.4 GOT publish; the loop rebuilds and hot-patches per watcher delta (§5 W20) | M3 |
//! | `smelt gc` | real: collects the records store down to the live leases' and the checkout answer's roots, reaps stale leases (`kill(pid,0)`), retires replaced segments for the §7 D-05 grace period (§5 W24) | M4 |
//! | `smelt test` | real: diffs the lib selection records against the run's baseline for the changed set, folds the harness sessions' entered sets into the postings, selects, and executes through the fork-server — resident servers, one forked child per attempt, timeouts + retries — storing the step-4 verdict records; unchanged tests serve their stored verdicts (§5 W27) | M5 |
//! | `smelt watch` | real: the §1.4 watch lifecycle — the real watcher delivers the save, the cached path→crate table maps it, the edited crate's front-end session runs on a real idle worker (`smelt_driver::speculate_unit`, §1.4 2b), the record commits under the cas core's `speculation_key`, an arriving command serves it warm or computes its own front-end, and a newer save cancels the in-flight session — its record never stages (§5 W30) | M6 |
//!
//! The coordinator pieces §2.1 lists besides the commands (graph ingestion,
//! watcher + certificate, jobserver) live in `smelt-cas` as sans-IO cores
//! (`ingest`, `watch`, `jobserver`) until their rows wire them here; this
//! crate does not re-mirror them.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `src/main.rs`): this crate's own test
// binary links the driver's rustc sysroot dylibs, and without the block the
// link fails with "cannot satisfy dependencies so `std` only shows up once".
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

pub mod build;
pub mod clean;
pub mod cli;
pub mod doctor;
pub mod du;
pub mod fork_server;
pub mod gc;
pub mod json;
pub mod release;
pub mod repair;
pub mod replay;
pub mod run;
pub mod stats;
pub mod test;
pub mod timings;
pub mod verify;
pub mod watch;
pub mod why;
pub mod wrap;

pub use cli::{Command, ParseError, parse};
pub use du::DuReport;
pub use fork_server::{AttemptReport, AttemptRequest, ForkServerPool};
pub use gc::{GcError, GcReport, LeaseGuard};
pub use json::{JsonError, JsonValue, Schema, SchemaError};
pub use release::{ReleaseAnswer, ReleaseError, ReleaseExport};
pub use run::{CycleReport, ExecutedAnswer, ReloadAudit, ReloadStep, RunError, RunSession};
pub use stats::StatsReport;
pub use test::{TestError, TestOptions};
pub use watch::{
    ServeOutcome, ServeReport, SpecCycle, SpecTurn, SpeculationRecord, WatchError, WatchSession,
};
