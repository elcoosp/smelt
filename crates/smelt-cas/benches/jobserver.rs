//! `jobserver` bench: grant throughput + oracle schedule drive.
//!
//! Run with `cargo bench` or `cargo test --benches`. It acquires and drops a
//! large run of grants, then drives the §2.1 oracle schedule honest and
//! planted, asserting the honest run is clean and the planted run is caught,
//! so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{JobViolation, Jobserver, drive_jobs, jobserver_schedule, planted_uncapped};

const N: usize = 100_000;

fn main() {
    let jobserver = Jobserver::new(6);
    let start = Instant::now();
    let mut held_any = 0_usize;
    for i in 0..N {
        let threads = u32::try_from(i % 3).unwrap_or(0);
        if let Some(grant) = jobserver.try_acquire(threads) {
            held_any += grant.threads() as usize;
        }
    }
    let elapsed = start.elapsed();
    assert_eq!(jobserver.held(), 0, "every grant was dropped");
    println!(
        "jobserver: {N} acquire/drop cycles in {elapsed:?} ({held_any} tokens held at least once)"
    );

    let start = Instant::now();
    let honest = drive_jobs(black_box(&jobserver_schedule()), 6, true);
    let planted = planted_uncapped();
    let elapsed = start.elapsed();
    assert_eq!(
        honest.violations,
        Vec::new(),
        "honest schedule must be clean"
    );
    assert_eq!(honest.peak_held, 6, "the budget must saturate at the cap");
    assert!(
        planted.violations.contains(&JobViolation::Oversubscribed),
        "the planted run must be caught"
    );
    println!(
        "jobserver oracle: honest peak {} / planted peak {} in {elapsed:?}",
        honest.peak_held, planted.peak_held
    );
}
