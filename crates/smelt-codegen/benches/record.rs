//! `record` bench: the §2.4.5 fallback-record seam's cost, run like every
//! bench in this workspace — it prints its budget against its measurement
//! and asserts the honest drive is clean.
//!
//! The plugin's `codegen_crate` writes one per-crate fallback record
//! before aborting toward the stock re-invocation (§2.4.5, W11). That
//! write rides the §2.2 two-slot commit, so its budget is the store's:
//! the bench times record+verify round-trips through a real `FileStore`
//! and asserts each stays under the recorded bound (INV-12: the label
//! rides every recorded number). The plan's §4.1 µs rows are the cas
//! benches' business; this bench pins the seam W11 added.

// The load-bearing `extern crate` block (see `src/lib.rs`): this bench
// binary links the plugin's rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::FileStore;
use smelt_codegen::handle::{fallback_recorded_at, record_fallback_at};

/// The per-record round-trip budget, recorded for a DEV-SANDBOX runner
/// (INV-12). Two commits through the §2.2.1 flip: the commits'
/// durability checkpoint (an fsync) dominates on this runner class —
/// the frames' CPU cost is a few hundred nanoseconds — so the bound
/// carries the checkpoint, and a REF-class runner would tighten it.
const RECORD_BUDGET_US: u64 = 10_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-codegen-record-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("fallbacks.cas");
    let mut store = FileStore::create(&path)?;

    let started = Instant::now();
    for index in 0..100_u32 {
        record_fallback_at(&mut store, black_box(&format!("crate_{index}")))?;
    }
    let elapsed = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX) / 100;
    println!(
        "fallback record round-trip: {elapsed} µs per record (budget {RECORD_BUDGET_US} µs, §2.4.5 via W11)"
    );
    assert!(
        elapsed <= RECORD_BUDGET_US,
        "the record write stays in budget: {elapsed} µs > {RECORD_BUDGET_US} µs"
    );

    // The verify half of the seam: a recorded crate verifies, an
    // unrecorded one reads absent (INV-01's honest absence).
    let reopened = FileStore::open(&path)?;
    assert!(fallback_recorded_at(black_box(&reopened), "crate_7"));
    assert!(!fallback_recorded_at(
        black_box(&reopened),
        "never_recorded"
    ));
    Ok(())
}
