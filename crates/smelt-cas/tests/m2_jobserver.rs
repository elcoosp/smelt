//! M2 `smelt` jobserver acceptance tests.
//!
//! These pin the plan's §2.1 "Global memfd jobserver" spec, quoted verbatim
//! from `docs/ARCHITECTURE.md`:
//!
//! > "A shared `memfd` counting semaphore caps total rustc threads across all
//! >  workers to `P_core_count`, so N workers × `-Zthreads` never
//! >  oversubscribes. Workers acquire a token before entering the front-end."
//!
//! The first test pins the acceptance criterion: with the cap enforced, a
//! schedule whose demand exceeds `P_core_count` never holds more than the cap
//! at any instant. The planted control re-runs the same schedule with the cap
//! ignored — the oversubscription §2.1 forbids — and the oracle must catch it
//! (§3.7: "If a mutation survives, the test lacks teeth").

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use smelt_cas::{JobOp, JobViolation, Jobserver, drive_jobs, jobserver_schedule, planted_uncapped};

/// §2.1 fixture: `P_core_count = 6`, four workers each asking `-Zthreads = 2`
/// — a total demand of 8 threads over a 6-token budget.
const P_CORE_COUNT: u32 = 6;

#[test]
fn capped_acquires_never_oversubscribe_the_budget() {
    let report = drive_jobs(&jobserver_schedule(), P_CORE_COUNT, true);
    assert_eq!(
        report.violations,
        Vec::new(),
        "honest schedule must satisfy §2.1"
    );
    assert_eq!(
        report.peak_held, P_CORE_COUNT,
        "the budget must saturate exactly at P_core_count, never above"
    );
    assert_eq!(report.served, 4, "every worker must eventually be granted");
}

#[test]
fn planted_uncapped_oversubscription_is_caught() {
    let report = planted_uncapped();
    assert_eq!(report.peak_held, 8, "uncapped demand grants all 8 threads");
    assert!(
        report.violations.contains(&JobViolation::Oversubscribed),
        "the planted no-cap run must be caught"
    );
}

#[test]
fn phantom_release_and_double_hold_are_flagged() {
    let ops = [
        JobOp::Acquire {
            worker: 0,
            threads: 2,
        },
        JobOp::Acquire {
            worker: 0,
            threads: 1,
        },
        JobOp::Release { worker: 1 },
        JobOp::Release { worker: 0 },
    ];
    let report = drive_jobs(&ops, P_CORE_COUNT, true);
    assert_eq!(
        report.violations,
        vec![JobViolation::DoubleHold, JobViolation::PhantomRelease],
        "a second acquire while held and a release of nothing must both flag"
    );
}

#[test]
fn queued_acquire_is_granted_as_soon_as_a_release_frees_room() {
    let ops = [
        JobOp::Acquire {
            worker: 0,
            threads: 3,
        },
        JobOp::Acquire {
            worker: 1,
            threads: 3,
        },
        JobOp::Release { worker: 0 },
    ];
    let report = drive_jobs(&ops, 4, true);
    assert_eq!(report.violations, Vec::new());
    assert_eq!(report.served, 2, "the queued worker must be granted");
    assert_eq!(report.peak_held, 3);
}

#[test]
fn an_acquire_larger_than_the_cap_is_never_granted() {
    let ops = [JobOp::Acquire {
        worker: 0,
        threads: P_CORE_COUNT + 1,
    }];
    let report = drive_jobs(&ops, P_CORE_COUNT, true);
    assert_eq!(report.violations, vec![JobViolation::GrantStarved]);
    assert_eq!(report.served, 0);
}

#[test]
fn live_semaphore_caps_concurrent_holders() {
    let jobserver = Arc::new(Jobserver::new(2));
    let concurrent = Arc::new(Mutex::new(0_usize));
    let peak = Arc::new(AtomicUsize::new(0));
    let joins: Vec<_> = (0..4)
        .map(|_| {
            let jobserver = Arc::clone(&jobserver);
            let concurrent = Arc::clone(&concurrent);
            let peak = Arc::clone(&peak);
            std::thread::spawn(move || {
                let grant = jobserver.acquire(1).expect("1 fits the cap of 2");
                let mut held = concurrent.lock().expect("counter lock");
                *held += 1;
                peak.fetch_max(*held, Ordering::Relaxed);
                drop(held);
                std::thread::yield_now();
                // The counter's slot is released BEFORE the token: a
                // decrement that lagged the grant's drop let a fast
                // successor's increment overcount the peak — the window
                // this test's own comment warns about, hit under a loaded
                // `cargo test --workspace` run.
                let mut held = concurrent.lock().expect("counter lock");
                *held -= 1;
                drop(held);
                drop(grant);
            })
        })
        .collect();
    for join in joins {
        join.join().expect("worker thread");
    }
    // §2.1 caps the holders at `P_core_count` — "never oversubscribes". The
    // peak may land under the cap (a fast holder can drop before the next
    // acquires), but it must never exceed it; pinning exact saturation here
    // raced the scheduler, not the semaphore.
    assert!(
        peak.load(Ordering::Relaxed) <= 2,
        "§2.1: holders must never exceed P_core_count"
    );
    assert_eq!(jobserver.held(), 0, "every grant was dropped");
}

#[test]
fn live_grant_drop_releases_the_tokens() {
    let jobserver = Jobserver::new(4);
    let grant = jobserver.acquire(3).expect("3 fits the cap of 4");
    assert_eq!(jobserver.held(), 3);
    assert_eq!(grant.threads(), 3);
    drop(grant);
    assert_eq!(jobserver.held(), 0);
}

#[test]
fn live_requests_over_the_cap_return_without_blocking() {
    let jobserver = Jobserver::new(2);
    assert!(
        jobserver.acquire(3).is_none(),
        "a request above the cap can never fit and must not block"
    );
    let grant = jobserver.acquire(2).expect("2 fits the cap of 2");
    assert!(
        jobserver.try_acquire(1).is_none(),
        "try_acquire must not block behind a held grant"
    );
    drop(grant);
    assert!(jobserver.try_acquire(1).is_some());
}
