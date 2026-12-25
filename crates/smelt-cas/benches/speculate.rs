//! `speculate` bench: drive the §1.4 speculation contract end to end.
//!
//! Run with `cargo bench` or `cargo test --benches`. It measures the honest
//! drive loop (save → settle → build hand-off, plus the debounce), a longer
//! custom edit cycle, the planted controls, and the speculation-key
//! throughput, and asserts the oracle's verdicts on every run, so
//! `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    SPECULATE_STEPS, SpecOp, SpecViolation, drive_speculate, planted_rebuild, planted_stale_serve,
    speculate_debounce_schedule, speculate_schedule, speculation_key,
};

const N: usize = 10_000;

/// The cached path→crate table the fixtures use.
const OWNERS: &[(usize, usize)] = &[(0, 7), (1, 9)];

fn main() {
    // Hand-off schedule, driven N times.
    let start = Instant::now();
    let mut clean = 0_usize;
    for _ in 0..N {
        let report = speculate_schedule();
        if report.violations.is_empty() {
            clean += 1;
        }
        black_box(&report);
    }
    let handoff = start.elapsed();

    // Debounce schedule, driven N times.
    let start = Instant::now();
    let mut cancelled = 0_usize;
    for _ in 0..N {
        let report = speculate_debounce_schedule();
        cancelled += report.cancelled;
        black_box(&report);
    }
    let debounce = start.elapsed();

    // A longer custom cycle: alternating edits across both crates, each
    // settled and built — 16 hand-offs over the shared table.
    let mut ops = Vec::with_capacity(48);
    for cycle in 0..16 {
        ops.push(SpecOp::Save { file: cycle % 2 });
        ops.push(SpecOp::Settle {
            steps: SPECULATE_STEPS,
        });
        ops.push(SpecOp::Build);
    }
    let custom = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(
        custom.violations.is_empty(),
        "the edit-cycle schedule must be clean: {:?}",
        custom.violations
    );
    assert_eq!(
        custom.cold_frontends, 0,
        "every build serves its front-ends warm"
    );
    black_box(&custom);

    // The planted controls must stay caught across the whole loop.
    let start = Instant::now();
    let mut caught = 0_usize;
    for _ in 0..N {
        let stale = planted_stale_serve();
        if stale.violations.contains(&SpecViolation::StaleServe) {
            caught += 1;
        }
        let rebuild = planted_rebuild();
        if rebuild.violations.contains(&SpecViolation::FrontendRedone) {
            caught += 1;
        }
        black_box((&stale, &rebuild));
    }
    let planted = start.elapsed();

    // Key derivation throughput (the CAS seam every record rides on).
    let start = Instant::now();
    let mut keys = Vec::with_capacity(N);
    for i in 0..N {
        keys.push(speculation_key(i % 64, u64::try_from(i).unwrap_or(0)));
    }
    let keys_elapsed = start.elapsed();

    println!(
        "n={N} handoff={handoff:?} ({clean} clean) debounce={debounce:?} \
         (cancelled={cancelled}) planted={planted:?} ({caught}/{}) caught keys={keys_elapsed:?}",
        2 * N
    );

    assert_eq!(clean, N, "every honest hand-off drive must be clean");
    assert_eq!(
        cancelled, N,
        "every debounce drive cancels exactly one session"
    );
    assert_eq!(caught, 2 * N, "every planted drive must be caught");
    assert_eq!(
        keys.len(),
        N,
        "one domain-separated key per (crate, generation)"
    );
}
