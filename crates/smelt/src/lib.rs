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
//! commands and executes them against the `smelt-cas` seams. Per §4.2 the
//! rows land in order, so exactly one command is real today and the others
//! refuse by naming the roadmap row that owns them:
//!
//! | command | status | row |
//! | --- | --- | --- |
//! | `smelt du [dir]` | real: walks the tree and reports §1.4 accounting | M1 |
//! | `smelt build` | real: compiles the unit graph through the worker pool (§1.4 steps 1–6, slice 1: lib units, stock LLVM) | M2 |
//! | `smelt why [crate]` | real: diffs the two latest generations' recorded reads | M2 |
//! | `smelt run` | refuses; needs the in-memory image | M3 |
//! | `smelt gc` | refuses; needs release-path roots | M4 |
//! | `smelt test` | refuses; needs `CodeId` postings | M5 |
//! | `smelt watch` | refuses; needs the watcher + speculation | M6 |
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
pub mod cli;
pub mod du;
pub mod why;

pub use cli::{Command, ParseError, parse};
pub use du::DuReport;
