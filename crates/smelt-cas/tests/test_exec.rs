//! `smelt test` execution acceptance tests: fork-server isolation, timeouts +
//! retries, and deterministic result records.
//!
//! These pin the plan's §1.4 `smelt test` lifecycle, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! §1.4 `smelt test`, steps 3–4:
//! > "3. selected tests: build test image (same peregrine path as run),
//! >        execute via a fork-server (one process per test), parallel, with
//! >        timeouts + retries.
//! >  4. write test-result records keyed by (test base key, entered CodeIds,
//! >        outside-reads). Deterministic: same inputs → same stored verdict."
//!
//! Step 2's selection ([`smelt_cas::select`]) is already shipped; the executor
//! core here consumes selected test keys and produces the step-4 records. The
//! first test pins the acceptance criterion: one process per test — a
//! fork-server that serves two tests breaks §1.4's isolation and is caught.
//! The planted controls re-run the schedule with a reused process and with a
//! verdict drifting for one result key; §3.7: "If a mutation survives, the
//! test lacks teeth and is fixed before the feature lands."
//!
//! [`smelt_cas::select`]: smelt_cas::select

use smelt_cas::{
    Attempt, CodeId, ExecViolation, MemoryStore, Outcome, Postings, Record, Store, Tag, TestSpec,
    Verdict, drive_exec, exec_schedule, planted_process_reuse, planted_verdict_drift, result_key,
    select,
};

/// A stable test key the fixtures select under.
fn test_key(name: &str) -> smelt_cas::Key {
    smelt_cas::Key::domain("smelt test fixture", &[name.as_bytes()])
}

/// A stable code identity the fixtures enter.
fn code_id(n: u8) -> CodeId {
    CodeId::from_bytes([n; 32])
}

/// Three specs with distinct result keys.
fn specs() -> Vec<TestSpec> {
    vec![
        TestSpec {
            test: test_key("alpha"),
            entered: vec![code_id(1)],
            outside: vec![test_key("input-a")],
        },
        TestSpec {
            test: test_key("beta"),
            entered: vec![code_id(1), code_id(2)],
            outside: Vec::new(),
        },
        TestSpec {
            test: test_key("gamma"),
            entered: vec![code_id(3)],
            outside: vec![test_key("input-b")],
        },
    ]
}

/// §1.4 step 3, the acceptance pin: every test runs in its own fork-server
/// process, and the honest schedule records all three verdicts with zero
/// violations.
#[test]
fn fork_server_runs_one_test_per_process() {
    let report = exec_schedule();
    assert!(
        report.violations.is_empty(),
        "the honest schedule must satisfy §1.4 step 3"
    );
    assert_eq!(report.records.len(), 3, "every selected test gets a record");

    let reused = planted_process_reuse();
    assert!(
        reused.violations.contains(&ExecViolation::ProcessReuse),
        "a process that serves two tests is caught"
    );
}

/// §1.4 step 3 "with timeouts + retries": a hanging test retries in fresh
/// processes until it passes within the budget; hangs past the budget record
/// a timeout verdict.
#[test]
fn timeouts_retry_within_budget_then_record_timeout() {
    // beta hangs twice (budget 3), then passes in its own process; only
    // beta is scheduled here, so only beta is driven.
    let beta_spec = vec![TestSpec {
        test: test_key("beta"),
        entered: vec![code_id(1), code_id(2)],
        outside: Vec::new(),
    }];
    let attempts = vec![
        Attempt::hung(test_key("beta"), 10),
        Attempt::hung(test_key("beta"), 11),
        Attempt::of(test_key("beta"), 12, Outcome::Pass),
    ];
    let report = drive_exec(&beta_spec, &attempts, 3, &[]);
    assert!(
        report.violations.is_empty(),
        "a within-budget retry schedule is honest"
    );
    let beta = report
        .records
        .iter()
        .find(|record| record.test == test_key("beta"))
        .expect("beta is recorded");
    assert_eq!(beta.verdict, Verdict::Pass);
    assert_eq!(beta.attempts, 3);

    // gamma hangs past its budget: timeout, one record, no violation.
    let gamma_spec = vec![TestSpec {
        test: test_key("gamma"),
        entered: vec![code_id(3)],
        outside: vec![test_key("input-b")],
    }];
    let attempts = vec![
        Attempt::hung(test_key("gamma"), 20),
        Attempt::hung(test_key("gamma"), 21),
    ];
    let report = drive_exec(&gamma_spec, &attempts, 2, &[]);
    let gamma = report
        .records
        .iter()
        .find(|record| record.test == test_key("gamma"))
        .expect("gamma is recorded");
    assert_eq!(gamma.verdict, Verdict::Timeout);
}

/// §1.4 step 4: the record key is the (test base key, entered `CodeId`s,
/// outside-reads) tuple — the same tuple hashes to the same key, a changed
/// outside-read set does not, and the record round-trips through the CAS
/// under [`Tag::TestResult`].
#[test]
fn result_records_key_tuple_and_round_trip() {
    let key = result_key(test_key("alpha"), &[code_id(1)], &[test_key("input-a")]);
    let again = result_key(test_key("alpha"), &[code_id(1)], &[test_key("input-a")]);
    assert_eq!(key, again, "same inputs → same record key");

    let other_reads = result_key(test_key("alpha"), &[code_id(1)], &[test_key("input-z")]);
    assert_ne!(key, other_reads, "outside-reads fold into the record key");
    let other_codes = result_key(test_key("alpha"), &[code_id(9)], &[test_key("input-a")]);
    assert_ne!(key, other_codes, "entered CodeIds fold into the record key");

    let record = Record {
        key,
        test: test_key("alpha"),
        verdict: Verdict::Pass,
        attempts: 1,
    };
    let bytes = record.encode();

    let mut store = MemoryStore::new();
    store
        .insert(record.key, Tag::TestResult.pack(false), &bytes)
        .expect("a verdict record stores under its key");
    store.commit().expect("the verdict record commits");
    let (tag, stored) = store
        .get(&record.key)
        .expect("the committed generation verifies")
        .expect("the verdict record is committed");
    assert_eq!(tag, Tag::TestResult.pack(false));
    let reopened = Record::decode(&stored).expect("the record reopens");
    assert_eq!(reopened.verdict, Verdict::Pass);
    assert_eq!(reopened.test, test_key("alpha"));
}

/// §1.4 step 4 "Deterministic: same inputs → same stored verdict": re-driving
/// the same schedule produces the same records byte-for-byte, and a verdict
/// that drifts for one key is caught.
#[test]
fn same_inputs_same_stored_verdict() {
    let first = exec_schedule();
    let second = exec_schedule();
    let encoded: Vec<Vec<u8>> = first.records.iter().map(Record::encode).collect();
    let reencoded: Vec<Vec<u8>> = second.records.iter().map(Record::encode).collect();
    assert_eq!(encoded, reencoded, "same inputs → same stored verdict");

    let drift = planted_verdict_drift();
    assert!(
        drift.violations.contains(&ExecViolation::VerdictDrift),
        "a verdict that drifts for one result key is caught"
    );
}

/// The lifecycle seam: step 2's selection chooses the tests, and step 3/4
/// execute exactly those and record their verdicts — no record for an
/// unselected test.
#[test]
fn selection_feeds_the_executor() {
    let mut postings = Postings::new();
    postings.record(test_key("alpha"), &[code_id(1)]);
    postings.record(test_key("beta"), &[code_id(1), code_id(2)]);
    postings.record(test_key("gamma"), &[code_id(3)]);
    let selected = select(&postings, &[code_id(2)]);
    assert_eq!(
        selected,
        vec![test_key("beta")],
        "only beta entered code_id 2"
    );

    // Execute exactly the selected set: alpha and gamma have no attempts and
    // are not scheduled — the executor records verdicts for beta only.
    let specs = vec![TestSpec {
        test: test_key("beta"),
        entered: vec![code_id(1), code_id(2)],
        outside: Vec::new(),
    }];
    let attempts = vec![Attempt::of(test_key("beta"), 30, Outcome::Pass)];
    let report = drive_exec(&specs, &attempts, 1, &[]);
    assert!(
        report.violations.is_empty(),
        "the selected test executes honestly"
    );
    assert_eq!(report.records.len(), 1);
    assert_eq!(report.records[0].test, test_key("beta"));
}

/// A test with no usable attempt is never recorded: a reused process makes
/// its attempts untrusted, so the test ends up unrecorded.
#[test]
fn reused_process_attempts_are_untrusted() {
    let specs = specs();
    let attempts = vec![
        Attempt::of(test_key("alpha"), 7, Outcome::Pass),
        // The fork-server serves beta from alpha's process: both untrusted.
        Attempt::of(test_key("beta"), 7, Outcome::Pass),
    ];
    let report = drive_exec(&specs, &attempts, 1, &[]);
    assert!(
        report.violations.contains(&ExecViolation::ProcessReuse),
        "the reused process is caught"
    );
    assert!(
        report.violations.contains(&ExecViolation::Unrecorded),
        "the untrusted test has no verdict to record"
    );
    assert!(
        report
            .records
            .iter()
            .all(|record| record.test != test_key("beta")),
        "an untrusted test is never recorded"
    );
}
