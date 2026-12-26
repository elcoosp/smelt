//! `xtask` — SMELT-CORE's workspace task runner (`docs/ARCHITECTURE.md`
//! §4.3, §5 orders W02/W15):
//!
//! > "Deliverables: `crates/xtask` (workspace member) with `corpus gen`
//! >  (§4.3 params, deterministic seed) and `bounds [--check]` writing
//! >  `perf/bounds.json` with INV-12 tuples; `CORPUS-50`/`CORPUS-300`
//! >  generation reproducible byte-for-byte."
//!
//! > "W15 … Acceptance: `cargo run -p xtask -- gate g2` green."
//!
//! Three seams, each a sans-IO decision core in the library with the real
//! edge beside it, like every crate in this workspace:
//!
//! * [`corpus`] — the deterministic corpus generator behind `CORPUS-50` /
//!   `CORPUS-300`: a pure function from spec to tree ([`generate`]),
//!   content-keyed by [`tree_key`], with the planted nondeterminism
//!   control that proves the byte-for-byte gate has teeth.
//! * [`bounds`] — the §4.3 bounds harness: the real `cargo bench` edge
//!   over the cas benches, the INV-12 recording, the `--check` verdict,
//!   and the W31 launch half — the no-op probe over the real §2.1 seam,
//!   the measured µs rows, the class-gated [`drive_launch_gate`] verdict,
//!   and the launch checklist; the cas oracle cores stay the decisions.
//! * [`gate`] — the row gate harnesses: the fixed registry of the plan's
//!   three G2 stages (§5 W15) and two G3 stages (§5 W20), the harness
//!   audits over them, and the why stage's decision core; the real
//!   `cargo test` edges live in the crates that own the machinery.
//!
//! The binary (`src/main.rs`) is the argv edge only; the acceptance tests
//! drive the same surface both ways.
//!
//! [`generate`]: crate::corpus::generate
//! [`tree_key`]: crate::corpus::tree_key
//! [`drive_bounds`]: smelt_cas::drive_bounds

// The load-bearing `extern crate` block every target that links
// `smelt-driver` needs: the driver drives the pinned nightly's
// `rustc_private` libraries, and the linkage must reach every final
// binary the crate graph produces.
#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

pub mod bounds;
pub mod corpus;
pub mod gate;
pub mod refkit;
pub mod trace;
