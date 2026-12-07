//! `sched` bench: two-phase FE/CG schedule drives over a 50-unit cascade.
//!
//! Run with `cargo bench` or `cargo test --benches`. It drives the §2.3.6
//! oracle over a 50-unit chain — the shape §4.1 prices as the "50-crate
//! cascade" — honest and planted, asserting the honest run is clean, the
//! planted run is caught, and the honest makespan is shorter, so
//! `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Phase, SchedViolation, drive_sched, node};

/// 50 units in a chain: each gates on its predecessor.
const CHAIN: usize = 50;

fn cascade() -> Vec<Vec<usize>> {
    let mut units = vec![Vec::new()];
    for unit in 1..CHAIN {
        units.push(vec![unit - 1]);
    }
    units
}

fn main() {
    const DRIVES: usize = 100;
    let units = cascade();
    let refs: Vec<&[usize]> = units.iter().map(Vec::as_slice).collect();
    let start = Instant::now();
    let mut honest_makespan = 0_usize;
    for _ in 0..DRIVES {
        let report = drive_sched(black_box(&refs), &[], false, false);
        assert_eq!(
            report.violations,
            Vec::new(),
            "the honest cascade must be clean"
        );
        honest_makespan = report.makespan;
    }
    let planted = drive_sched(black_box(&refs), &[], true, false);
    let elapsed = start.elapsed();
    assert_eq!(planted.makespan, 2 * honest_makespan - 2);
    assert!(
        planted.violations.contains(&SchedViolation::LostOverlap),
        "the planted cascade must be caught"
    );
    assert_eq!(planted.runs.len(), CHAIN * 2);
    let fe_end = node(Phase::Cg, CHAIN - 1);
    assert!(
        planted
            .runs
            .iter()
            .any(|run| run.node == fe_end && run.step == planted.makespan - 1),
        "the last CG closes the planted schedule"
    );
    println!(
        "sched oracle: {DRIVES} drives of a {CHAIN}-unit cascade in {elapsed:?} \
         (honest makespan {honest_makespan}, planted {})",
        planted.makespan
    );
}
