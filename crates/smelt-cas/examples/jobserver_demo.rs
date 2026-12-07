//! `smelt` jobserver demo: real workers contend for one token budget.
//!
//! Mirrors §2.1 "Global memfd jobserver": four workers each ask for two
//! front-end threads over a `P_core_count` of five — demand 8, cap 5 — so
//! the last worker must queue. Then the §3.7 oracle drives the fixture
//! schedule honest and planted, showing the oversubscription the cap
//! prevents.

use std::sync::Arc;

use smelt_cas::{JobViolation, Jobserver, drive_jobs, jobserver_schedule, planted_uncapped};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Live semaphore: demand 8 threads over a 5-token budget.
    let jobserver = Arc::new(Jobserver::new(5));
    let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let held = Arc::new(std::sync::Mutex::new(0_usize));
    let joins: Vec<_> = (0..4)
        .map(|_worker| {
            let jobserver = Arc::clone(&jobserver);
            let peak = Arc::clone(&peak);
            let held = Arc::clone(&held);
            std::thread::spawn(move || {
                // Two front-end threads per worker, §2.1 `-Zthreads`.
                let grant = jobserver.acquire(2).expect("2 fits the cap of 5");
                let mut held_now = held.lock().expect("counter lock");
                *held_now += 2;
                peak.fetch_max(*held_now, std::sync::atomic::Ordering::Relaxed);
                drop(held_now);
                std::thread::yield_now();
                drop(grant);
                let mut held_now = held.lock().expect("counter lock");
                *held_now -= 2;
            })
        })
        .collect();
    for join in joins {
        join.join().map_err(|panic| {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_else(|| "worker panicked".to_string());
            std::io::Error::other(message)
        })?;
    }
    println!(
        "live: 4 workers × 2 threads over P_core_count = 5 → peak held {} (cap {})",
        peak.load(std::sync::atomic::Ordering::Relaxed),
        jobserver.cap()
    );

    // The same fixture through the §3.7 oracle.
    let honest = drive_jobs(&jobserver_schedule(), 6, true);
    let planted = planted_uncapped();
    println!(
        "oracle honest: peak {} of cap 6, violations {:?}",
        honest.peak_held, honest.violations
    );
    println!(
        "oracle planted: peak {} of cap 6, caught {:?}",
        planted.peak_held,
        planted
            .violations
            .iter()
            .find(|violation| **violation == JobViolation::Oversubscribed)
    );
    Ok(())
}
