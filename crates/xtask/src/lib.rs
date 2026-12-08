//! `xtask` — SMELT-CORE's workspace task runner (`docs/ARCHITECTURE.md`
//! §4.3, §5 order W02):
//!
//! > "Deliverables: `crates/xtask` (workspace member) with `corpus gen`
//! >  (§4.3 params, deterministic seed) and `bounds [--check]` writing
//! >  `perf/bounds.json` with INV-12 tuples; `CORPUS-50`/`CORPUS-300`
//! >  generation reproducible byte-for-byte."
//!
//! Two seams, each a sans-IO decision core in the library with the real
//! edge beside it, like every crate in this workspace:
//!
//! * [`corpus`] — the deterministic corpus generator behind `CORPUS-50` /
//!   `CORPUS-300`: a pure function from spec to tree ([`generate`]),
//!   content-keyed by [`tree_key`], with the planted nondeterminism
//!   control that proves the byte-for-byte gate has teeth.
//! * [`bounds`] — the §4.3 bounds harness skeleton: the real `cargo bench`
//!   edge over the cas benches, the INV-12 recording, and the `--check`
//!   verdict; the cas [`drive_bounds`] oracle stays the decision core.
//!
//! The binary (`src/main.rs`) is the argv edge only; the acceptance tests
//! drive the same surface both ways.
//!
//! [`generate`]: crate::corpus::generate
//! [`tree_key`]: crate::corpus::tree_key
//! [`drive_bounds`]: smelt_cas::drive_bounds

pub mod bounds;
pub mod corpus;
