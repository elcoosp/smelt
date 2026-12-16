//! The `smelt test` bench: the §1.4 step-2 rerun decision and the step-4
//! record round-trip at scale.
//!
//! Run with `cargo bench` or `cargo test --benches`. Two measurements, one
//! per decision layer the command drives:
//!
//! * the §1.4 step-2 selection — fold 500 tests' entered sets (20 code
//!   identities each) into the postings, then answer the changed set
//!   (10 identities) through [`smelt_cas::select`]; the printed per-test
//!   cost is the decision every `smelt test` run makes before the
//!   fork-server spawns;
//! * the §1.4 step-4 records — 500 result keys (`result_key` over the
//!   (test, entered, outside) tuple), the executor core's verdict pass
//!   ([`smelt_cas::drive_exec`]) over the decided attempts, and the
//!   records' encode/store/decode round-trip through a committed store;
//!   the printed per-test cost is the answer bookkeeping after the
//!   fork-server lands.
//!
//! §4.1 assigns no numeric test-selection budget, so nothing is compared
//! against a target — the numbers are recorded, INV-12-style, with the
//! scale they were measured at. The honest executor schedule
//! ([`smelt_cas::exec_schedule`]) must report zero violations, so
//! `cargo test --benches` is green only when the oracle still has teeth.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    Attempt, CodeId, Key, MemoryStore, Outcome, Postings, Record, Store, TestSpec, drive_exec,
    exec_schedule, result_key, select,
};

/// The selection's scale: 500 runnable tests.
const TESTS: usize = 500;
/// The entered-set size per test.
const ENTERED: usize = 20;
/// The changed set the postings answer against.
const CHANGED: usize = 10;

fn main() {
    selection_bench();
    records_bench();
    // The tree's bench rule: the honest drive must be clean, so
    // `cargo test --benches` is green only while the oracle has teeth.
    let honest = exec_schedule();
    assert!(
        honest.violations.is_empty(),
        "the honest executor schedule must be clean: {:?}",
        honest.violations
    );
    assert_eq!(honest.records.len(), 3, "the schedule decides every spec");
}

fn code(seed: usize) -> CodeId {
    let mut raw = [0_u8; 32];
    raw[..8].copy_from_slice(&(seed as u64).to_le_bytes());
    CodeId::from_bytes(raw)
}

fn test_key_at(index: usize) -> Key {
    Key::domain("smelt test bench", &[index.to_le_bytes().as_slice()])
}

/// The §1.4 step-2 decision at scale: fold the postings, answer the
/// changed set. Prints the per-test cost.
fn selection_bench() {
    let mut postings = Postings::new();
    let started = Instant::now();
    for index in 0..TESTS {
        let entered: Vec<CodeId> = (0..ENTERED)
            .map(|step| code(index * ENTERED + step))
            .collect();
        postings.record(test_key_at(index), &entered);
    }
    let changed: Vec<CodeId> = (0..CHANGED).map(code).collect();
    let selected = select(&postings, &changed);
    let fold_and_select = started.elapsed();
    let per_test = fold_and_select.as_nanos() / TESTS as u128;
    println!(
        "step-2 selection: {TESTS} tests × {ENTERED} entered identities folded, \
         {CHANGED} changed answered in {fold_and_select:?} ({per_test} ns/test, \
         {} selected) [dev-class runner, synthetic suite, no REF class]",
        selected.len()
    );
    black_box(selected);
}

/// The §1.4 step-4 records at scale: keys, verdicts, store round-trip.
/// Prints the per-test cost.
fn records_bench() {
    let specs: Vec<TestSpec> = (0..TESTS)
        .map(|index| TestSpec {
            test: test_key_at(index),
            entered: (0..ENTERED)
                .map(|step| code(index * ENTERED + step))
                .collect(),
            outside: Vec::new(),
        })
        .collect();
    let attempts: Vec<Attempt> = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            Attempt::of(
                spec.test,
                u64::try_from(index + 1).unwrap_or(u64::MAX),
                Outcome::Pass,
            )
        })
        .collect();

    let started = Instant::now();
    let exec = drive_exec(&specs, &attempts, 2, &[]);
    let decided = started.elapsed();

    let mut store = MemoryStore::default();
    let started = Instant::now();
    for record in &exec.records {
        record.write(&mut store).expect("the record writes");
    }
    store.commit().expect("the generation commits");
    let stored = started.elapsed();

    let started = Instant::now();
    let mut round_tripped = 0_usize;
    for spec in &specs {
        let key = result_key(spec.test, &spec.entered, &spec.outside);
        if let Some((_, bytes)) = store.get(&key).expect("the store probes") {
            let record = Record::decode(&bytes).expect("the record decodes");
            assert_eq!(record.test, spec.test, "the record answers its test");
            round_tripped += 1;
        }
    }
    let read_back = started.elapsed();

    let per_test = (decided + stored + read_back).as_nanos() / TESTS as u128;
    println!(
        "step-4 records: {TESTS} keys decided in {decided:?}, stored in {stored:?}, \
         read back in {read_back:?} ({per_test} ns/test) \
         [dev-class runner, synthetic suite, no REF class]"
    );
    assert_eq!(
        round_tripped, TESTS,
        "every record round-trips to its verdict"
    );
}
