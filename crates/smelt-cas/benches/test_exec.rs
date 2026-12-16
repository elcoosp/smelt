//! Test-execution bench: the fork-server executor core over a synthetic
//! selection.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the result-key
//! and drive throughput and asserts the honest schedule records every
//! selected test, so `cargo test --benches` is green.

use std::time::Instant;

use smelt_cas::{
    Attempt, CodeId, Outcome, TestSpec, drive_exec, exec_schedule, planted_process_reuse,
    planted_verdict_drift, result_key,
};

/// Selected tests in the synthetic run.
const TESTS: u32 = 500;
/// Attempts per test: two hangs, then a pass.
const ATTEMPTS_PER_TEST: u32 = 3;

/// A stable test key for `n`.
fn key_of(n: u32) -> smelt_cas::Key {
    smelt_cas::Key::domain("smelt test exec bench", &[&n.to_le_bytes()])
}

fn main() {
    let specs: Vec<TestSpec> = (0..TESTS)
        .map(|n| TestSpec {
            test: key_of(n),
            entered: vec![
                CodeId::from_bytes([u8::try_from(n).unwrap_or(255); 32]),
                CodeId::from_bytes([1; 32]),
            ],
            outside: vec![key_of(n)],
        })
        .collect();

    let start = Instant::now();
    let mut keys = 0_u64;
    for spec in &specs {
        let key = result_key(spec.test, &spec.entered, &spec.outside);
        let _ = std::hint::black_box(key);
        keys += 1;
    }
    let key_us = start.elapsed().as_micros();

    let attempts: Vec<Attempt> = specs
        .iter()
        .enumerate()
        .flat_map(|(n, spec)| {
            (0..ATTEMPTS_PER_TEST)
                .map(|i| {
                    let process = u64::try_from(
                        n * usize::try_from(ATTEMPTS_PER_TEST).unwrap_or(0)
                            + usize::try_from(i).unwrap_or(0)
                            + 1,
                    )
                    .unwrap_or(u64::MAX);
                    if i + 1 == ATTEMPTS_PER_TEST {
                        Attempt::of(spec.test, process, Outcome::Pass)
                    } else {
                        Attempt::hung(spec.test, process)
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect();

    let start = Instant::now();
    let report = drive_exec(&specs, &attempts, 3, &[]);
    let drive_us = start.elapsed().as_micros();

    println!("result_key:  {keys} keys in {key_us} µs");
    println!(
        "drive_exec:  {} tests × {ATTEMPTS_PER_TEST} attempts in {drive_us} µs",
        report.records.len()
    );

    // The honest schedule records every test with a pass after its retries.
    assert_eq!(report.violations, Vec::new());
    assert_eq!(
        report.records.len(),
        usize::try_from(TESTS).unwrap_or(0),
        "every selected test is recorded"
    );

    // The planted controls keep their teeth at bench scale.
    let reuse = planted_process_reuse();
    assert_eq!(
        reuse.violations,
        vec![
            smelt_cas::ExecViolation::ProcessReuse,
            smelt_cas::ExecViolation::Unrecorded
        ]
    );
    let drift = planted_verdict_drift();
    assert_eq!(
        drift.violations,
        vec![smelt_cas::ExecViolation::VerdictDrift]
    );
    assert_eq!(exec_schedule().violations, Vec::new());
}
