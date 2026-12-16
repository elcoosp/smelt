//! `selection` bench: the §2.4.2 behaviour-selection record's cost, run
//! like every bench in this workspace — it prints its budget against its
//! measurement and asserts the honest drive is clean.
//!
//! W26 derives each body's `CodeId` from live MIR and records the
//! per-crate selection record through the §2.2.1 two-slot commit; the
//! plan assigns no µs budget to W26 itself (§4.1 counts the test
//! selection step in the `smelt test` lifecycle, W27's), so this bench
//! pins the seam's own costs under recorded DEV-SANDBOX bounds (INV-12:
//! the label rides every recorded number): the record frame's CPU costs —
//! encode, decode, the postings build, and the §1.4 intersection a
//! coordinator runs per `smelt test` — plus one round-trip through the
//! evidence store, whose cost is the store's commit checkpoint (an fsync
//! on this runner class) and not the frame's. The MIR walk itself
//! (`crate_selection`) runs inside a real rustc session —
//! `tests/m5_selection.rs` drives it through the real plugin path.

// The load-bearing `extern crate` block (see `src/lib.rs`): this bench
// binary links the plugin's rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_abi;
extern crate rustc_attr_ir;
extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_hir;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{CodeId, FileStore, Key, SelectionRecord};
use smelt_codegen::handle::{record_selection_at, selection_record_at};

/// The record frame's CPU budget, recorded for a DEV-SANDBOX runner
/// (INV-12): encode + decode + the postings build over a fixture-sized
/// record.
const FRAME_BUDGET_US: u64 = 100;

/// The per-selection-intersection budget, recorded for a DEV-SANDBOX
/// runner (INV-12): the §1.4 intersection over a fixture-sized index.
const SELECTION_BUDGET_NS: u64 = 10_000;

/// The store round-trip budget, recorded for a DEV-SANDBOX runner
/// (INV-12): insert + commit + verify through the §2.2.1 flip. The cost
/// here is the commit's durability checkpoint (an fsync on this runner
/// class), not the frame's — a REF-class runner would tighten it.
const STORE_BUDGET_US: u64 = 10_000;

fn code(seed: u8) -> CodeId {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    CodeId::from_bytes(raw)
}

fn key(seed: u8) -> Key {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    Key::from_bytes(raw)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-codegen-selection-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("fallbacks.cas");
    let mut store = FileStore::create(&path)?;

    // A fixture-sized record: one compile-key→CodeId binding per body
    // owner, one entered set per `#[test]` item, sorted (INV-03).
    let bindings: Vec<(Key, CodeId)> = (0..16)
        .map(|index| (key(index * 2), code(index * 2 + 1)))
        .collect();
    let entered: Vec<(Key, Vec<CodeId>)> = (0..4)
        .map(|index| {
            (
                key(200 + index),
                (0..8).map(|callee| code(callee * 2 + 1)).collect(),
            )
        })
        .collect();
    let record = SelectionRecord::new(bindings, entered, Vec::new());

    // The frame's CPU cost: encode + decode + the postings build — the
    // part the coordinator pays on every derivation read-back.
    let started = Instant::now();
    for _ in 0..1_000_u32 {
        let encoded = black_box(&record).encode()?;
        let decoded = SelectionRecord::decode(black_box(&encoded))?;
        assert_eq!(decoded, record, "the frame round-trips");
        let _ = black_box(decoded.postings());
    }
    let frame_us = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX) / 1_000_000;
    println!(
        "selection frame (encode + decode + postings): {frame_us} µs per pass (budget {FRAME_BUDGET_US} µs, §2.4.2 via W26; {} bindings, {} entered sets)",
        record.bindings().len(),
        record.entered().len()
    );
    assert!(
        frame_us <= FRAME_BUDGET_US,
        "the frame stays in budget: {frame_us} µs > {FRAME_BUDGET_US} µs"
    );

    // The store round-trip: one record through the §2.2.1 flip. The cost
    // is the commit's durability checkpoint, not the frame's.
    let started = Instant::now();
    for index in 0..10_u32 {
        record_selection_at(
            &mut store,
            black_box(&format!("crate_{index}")),
            black_box(&record),
            false,
        )?;
    }
    let store_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX) / 10;
    println!(
        "selection record store round-trip: {store_us} µs per record (budget {STORE_BUDGET_US} µs, §2.4.2 via W26, fsync-bound on this runner class)",
    );
    assert!(
        store_us <= STORE_BUDGET_US,
        "the store round-trip stays in budget: {store_us} µs > {STORE_BUDGET_US} µs"
    );

    // The verify half: the recorded crate reads back as the same record;
    // an unrecorded crate reads as absent (INV-01's honest absence).
    let reopened = FileStore::open(&path)?;
    let read_back = selection_record_at(black_box(&reopened), "crate_7")?
        .expect("the recorded crate reads back");
    assert_eq!(read_back, record, "the selection record round-trips");
    assert!(
        selection_record_at(black_box(&reopened), "never_recorded")?.is_none(),
        "an unrecorded crate reads as absent"
    );

    // The §1.4 selection answer: the postings intersection a coordinator
    // runs per `smelt test` — build the index from the record's entered
    // sets, then intersect a changed set against it.
    let postings = record.postings();
    let changed: Vec<CodeId> = (0..4).map(|index| code(index * 2 + 1)).collect();
    let started = Instant::now();
    for _ in 0..1_000_u32 {
        let selected = black_box(&postings).affected(black_box(&changed));
        assert_eq!(selected.len(), 4, "every changed code selects its test");
    }
    let elapsed = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX) / 1_000;
    println!(
        "selection intersection: {elapsed} ns per answer (budget {SELECTION_BUDGET_NS} ns, §1.4 via W26; {} code identities, changed {})",
        postings.code_count(),
        changed.len()
    );
    assert!(
        elapsed <= SELECTION_BUDGET_NS,
        "the intersection stays in budget: {elapsed} ns > {SELECTION_BUDGET_NS} ns"
    );
    Ok(())
}
