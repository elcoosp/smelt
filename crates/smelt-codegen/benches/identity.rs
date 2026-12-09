//! `identity` bench: the §2.4.2 compile-identity record's cost, run like
//! every bench in this workspace — it prints its budget against its
//! measurement and asserts the honest drive is clean.
//!
//! W10b derives each body's compile key from live MIR and records the
//! per-crate record — the sorted key set, no item names — through the
//! §2.2.1 two-slot commit. The plan assigns no µs budget to W10b itself
//! (§4.1's warm-edit budget counts the *emit* step, W12's); this bench
//! pins the seam's own costs: one key derivation per fixture item and one
//! record round-trip through the evidence store, each under a recorded
//! DEV-SANDBOX bound (INV-12: the label rides every recorded number).
//! The MIR walk itself (`crate_identity`) runs inside a real rustc
//! session — `tests/m2_identity.rs` drives it through the real plugin
//! path; this bench times the record frame and its store round-trip,
//! which is the part the evidence store pays per build.

// The load-bearing `extern crate` block (see `src/lib.rs`): this bench
// binary links the plugin's rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_abi;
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

use smelt_cas::{FileStore, Key};
use smelt_codegen::handle::{identity_record_at, record_identity_at};

/// The per-record round-trip budget, recorded for a DEV-SANDBOX runner
/// (INV-12): encode + insert + commit + verify through the §2.2.1 flip.
/// The commit's durability checkpoint (an fsync) dominates on this
/// runner class — the frame's CPU cost is a few hundred nanoseconds —
/// so the bound carries the checkpoint, and a REF-class runner would
/// tighten it.
const RECORD_BUDGET_US: u64 = 10_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-codegen-identity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("fallbacks.cas");
    let mut store = FileStore::create(&path)?;

    // A fixture-sized record: one compile key per body owner, sorted.
    let keys: Vec<Key> = (0..4)
        .map(|index| Key::of(format!("compile identity {index}").as_bytes()))
        .collect();
    let record = smelt_cas::IdentityRecord::new(keys);

    let started = Instant::now();
    for index in 0..100_u32 {
        record_identity_at(
            &mut store,
            black_box(&format!("crate_{index}")),
            black_box(&record),
        )?;
    }
    let elapsed = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX) / 100;
    println!(
        "identity record round-trip: {elapsed} µs per record (budget {RECORD_BUDGET_US} µs, §2.4.2 via W10b; {} keys)",
        record.keys().len()
    );
    assert!(
        elapsed <= RECORD_BUDGET_US,
        "the record write stays in budget: {elapsed} µs > {RECORD_BUDGET_US} µs"
    );

    // The verify half: the recorded crate reads back as the same key set;
    // an unrecorded crate reads as absent (INV-01's honest absence).
    let reopened = FileStore::open(&path)?;
    let read_back = identity_record_at(black_box(&reopened), "crate_7")?
        .expect("the recorded crate reads back");
    assert_eq!(read_back, record, "the identity round-trips byte-for-byte");
    assert!(
        identity_record_at(black_box(&reopened), "never_recorded")?.is_none(),
        "an unrecorded crate reads as absent"
    );
    Ok(())
}
