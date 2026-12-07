//! M2 per-crate LLVM fallback acceptance tests.
//!
//! These pin the plan's §2.4.5 "Automatic per-crate LLVM fallback" spec,
//! quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "A crate Forge cannot compile → the plugin records it and `smelt`
//! >  re-invokes rustc **without** `-Zcodegen-backend` (stock LLVM). The
//! >  fallback is stock rustc, zero maintenance."
//!
//! and the §4.2 M2 gate the roadmap attaches to it:
//!
//! > "per-crate LLVM fallback fires correctly"
//!
//! The first test pins that gate: the failed crate is reassigned to stock
//! rustc, re-invoked, and nothing else moves. The following tests pin the
//! two clauses of the §2.4.5 sentence the plan underlines as the contract —
//! "the plugin records it" (the record is a CAS record under
//! [`Tag::Fallback`]) and "without `-Zcodegen-backend`" (a stock unit's
//! output is an `.rlib`, never a forge ingot — §3.6 invariant 1: a value is
//! valid by its key, and an ingot key would lie about who produced those
//! bytes). The planted controls prove the checks have teeth (§3.7: "If a
//! mutation survives, the test lacks teeth and is fixed before the feature
//! lands").

use smelt_cas::{
    Backend, Error, FallbackRecord, FallbackViolation, MemoryStore, Store, Tag, drive_fallback,
    fallback_key, fallback_schedule, planted_stock_ingot, planted_unrecorded,
};

#[test]
fn fallback_fires_correctly_for_the_failed_crate() {
    // §4.2 M2 gate: "per-crate LLVM fallback fires correctly". The §2.3.6
    // cascade fixture with Forge failing on unit 2: exactly unit 2 moves to
    // stock rustc and is re-invoked without `-Zcodegen-backend`; the other
    // three stay on Forge — the fallback is per-crate, never per-build —
    // and the FE gating adjacency is untouched, so dependents still consume
    // unit 2's metadata (§2.3.6: FE gates on FE).
    let (units, failures) = fallback_schedule();
    let report = drive_fallback(units, failures, false, false);
    assert_eq!(report.violations, Vec::new(), "honest run must be clean");
    assert_eq!(
        report.assignment,
        vec![
            Backend::Forge,
            Backend::Forge,
            Backend::Stock,
            Backend::Forge
        ],
        "only the failed crate falls back"
    );
    assert_eq!(report.reinvoked, vec![2], "the failed crate is re-invoked");
    let stock = report
        .record
        .as_ref()
        .expect("the plugin records the fallback");
    assert_eq!(stock.units, vec![2]);
}

#[test]
fn the_fallback_record_is_a_committed_cas_record() {
    // §2.4.5: "the plugin records it". The record round-trips through the
    // store under Tag::Fallback, keyed by the generation that ran it — a
    // different generation keeps a different record.
    let (units, failures) = fallback_schedule();
    let report = drive_fallback(units, failures, false, false);
    let record = report.record.expect("an honest run records the fallback");

    let mut store = MemoryStore::new();
    let key = fallback_key(store.generation());
    let wire = record.encode().unwrap();
    store.insert(key, Tag::Fallback.pack(false), &wire).unwrap();
    store.commit().unwrap();
    let Some((tag, bytes)) = store.get(&key).unwrap() else {
        panic!("the fallback record must be committed");
    };
    let (kind, _) = Tag::unpack(tag).unwrap();
    assert_eq!(kind, Tag::Fallback);
    assert_eq!(FallbackRecord::decode(&bytes).unwrap(), record);

    // The record's key discriminates the generation, so two builds never
    // alias their fallback stories.
    assert_ne!(fallback_key(1), fallback_key(2));
}

#[test]
fn a_stock_unit_never_carries_a_forge_ingot() {
    // §2.4.5: stock rustc is re-invoked "without -Zcodegen-backend" — no
    // backend, no ingots. A stock unit's code output restores as
    // Tag::Rlib (§2.2.4's hardlink-eligible immutable output); recording
    // it as Tag::Ingot would forge an identity (§3.6 invariant 1).
    let (units, failures) = fallback_schedule();
    let honest = drive_fallback(units, failures, false, false);
    assert_eq!(honest.violations, Vec::new());
    let planted = planted_stock_ingot();
    assert_eq!(
        planted.violations,
        vec![FallbackViolation::StockIngot],
        "the planted bug must be caught, not served"
    );
}

#[test]
fn an_unrecorded_fallback_is_caught() {
    // §2.4.5: "the plugin records it" — a fallback that fires but leaves no
    // record is a violation, so `smelt why` can always explain the rerun.
    let (units, failures) = fallback_schedule();
    let honest = drive_fallback(units, failures, false, false);
    assert_eq!(honest.violations, Vec::new());
    let planted = planted_unrecorded();
    assert_eq!(planted.violations, vec![FallbackViolation::Unrecorded]);
    assert!(
        planted.record.is_none(),
        "the planted run must actually drop the record"
    );
}

#[test]
fn every_failing_crate_is_reassigned_and_reinvoked() {
    // Several crates can fail Forge independently; each one falls back,
    // each one is re-invoked, and one record carries all of them in unit
    // order.
    let units: [&[usize]; 5] = [&[], &[0], &[0], &[1, 2], &[2]];
    let report = drive_fallback(&units, &[1, 4], false, false);
    assert_eq!(report.violations, Vec::new());
    assert_eq!(
        report.assignment,
        vec![
            Backend::Forge,
            Backend::Stock,
            Backend::Forge,
            Backend::Forge,
            Backend::Stock
        ]
    );
    assert_eq!(report.reinvoked, vec![1, 4]);
    assert_eq!(
        report.record.expect("recorded").units,
        vec![1, 4],
        "one record, unit order, no duplicates"
    );
}

#[test]
fn a_malformed_record_is_an_error_never_silent_bytes() {
    // §3.6 invariant 5: torn or rotten records error; the record's magic,
    // version, and length must all agree to decode.
    let bytes = FallbackRecord { units: vec![2] }.encode().unwrap();
    assert_eq!(FallbackRecord::decode(&bytes).unwrap().units, vec![2]);
    assert_eq!(
        FallbackRecord::decode(&bytes[..4]).unwrap_err(),
        Error::Truncated
    );
    let mut bad_magic = bytes.clone();
    bad_magic[0] = 0;
    assert_eq!(
        FallbackRecord::decode(&bad_magic).unwrap_err(),
        Error::Integrity
    );
    let mut bad_version = bytes;
    bad_version[4] = 99;
    assert_eq!(
        FallbackRecord::decode(&bad_version).unwrap_err(),
        Error::Integrity
    );
}
