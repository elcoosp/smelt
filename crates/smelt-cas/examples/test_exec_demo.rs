//! `smelt test` execution demo: selection → fork-server execution → stored
//! verdicts.
//!
//! Mirrors §1.4 `smelt test` steps 2–4: the postings index selects only the
//! tests whose entered code identities changed; the executor core serves one
//! process per attempt, retries a hang within budget, and writes result
//! records keyed by (test, entered `CodeId`s, outside-reads) under
//! `Tag::TestResult`. The demo then reads a verdict back from the store and
//! shows the two planted controls being caught (§3.7).

use smelt_cas::{
    Attempt, CodeId, MemoryStore, Outcome, Postings, Store, Tag, TestSpec, drive_exec,
    exec_schedule, planted_process_reuse, planted_verdict_drift, result_key,
};

fn main() {
    // Step 2: selection. Only `beta` entered the changed code identity.
    let mut postings = Postings::new();
    let alpha = smelt_cas::Key::domain("smelt test fixture", &[b"alpha".as_slice()]);
    let beta = smelt_cas::Key::domain("smelt test fixture", &[b"beta".as_slice()]);
    let gamma = smelt_cas::Key::domain("smelt test fixture", &[b"gamma".as_slice()]);
    let changed = CodeId::from_bytes([2; 32]);
    postings.record(alpha, &[CodeId::from_bytes([1; 32])]);
    postings.record(beta, &[CodeId::from_bytes([1; 32]), changed]);
    postings.record(gamma, &[CodeId::from_bytes([3; 32])]);
    let selected = smelt_cas::select(&postings, &[changed]);
    println!("changed {changed:?}: rerun {selected:?}; alpha and gamma serve stored verdicts.");

    // Steps 3–4: execute exactly the selected set. beta hangs once (budget
    // two), then passes in a fresh process.
    let spec = TestSpec {
        test: beta,
        entered: vec![CodeId::from_bytes([1; 32]), changed],
        outside: Vec::new(),
    };
    let attempts = vec![Attempt::hung(beta, 1), Attempt::of(beta, 2, Outcome::Pass)];
    let report = drive_exec(std::slice::from_ref(&spec), &attempts, 2, &[]);
    println!(
        "executed beta: violations {:?}, attempts {}, verdicts recorded:",
        report.violations,
        report.records.first().map_or(0, |record| record.attempts)
    );
    for record in &report.records {
        println!("  {} → {:?}", record.test, record.verdict);
    }

    // The records land in the CAS under Tag::TestResult, keyed by the
    // (test, entered CodeIds, outside-reads) tuple.
    let mut store = MemoryStore::new();
    for record in &report.records {
        record.write(&mut store).expect("the verdict record stores");
    }
    store.commit().expect("the verdict records commit");
    for record in &report.records {
        let (tag, bytes) = store
            .get(&record.key)
            .expect("the committed generation verifies")
            .expect("the verdict is stored");
        assert_eq!(
            tag,
            Tag::TestResult.pack(false),
            "verdicts store as TestResult"
        );
        let reopened = smelt_cas::Record::decode(&bytes).expect("the record reopens");
        println!(
            "  store[{tag:#06x}] {} → {:?} (attempts {})",
            reopened.test, reopened.verdict, reopened.attempts
        );
    }
    let key = result_key(beta, &spec.entered, &spec.outside);
    println!("result key {key:?} folds the (test, entered, outside) tuple.");

    // §3.7 planted-bug controls: the mutations are caught.
    let reuse = planted_process_reuse();
    let drift = planted_verdict_drift();
    println!(
        "planted process-reuse caught {:?}; planted verdict-drift caught {:?}",
        reuse.violations, drift.violations
    );
    println!(
        "honest schedule: violations {:?} across {} records",
        exec_schedule().violations,
        exec_schedule().records.len()
    );
}
