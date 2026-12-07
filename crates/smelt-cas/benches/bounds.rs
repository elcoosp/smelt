//! `bounds` bench: the §4.2 launch-gate harness over real and boundary
//! measurements.
//!
//! Run with `cargo bench` or `cargo test --benches`. It measures the one
//! §4.1 row this crate implements end to end — the §2.1 no-op path, one
//! integer compare plus one CAS probe — and feeds the real reading through
//! [`drive_bounds`]; exercises the blaze-rule decision boundary at exactly
//! bound + 10% and bound + 11%; and asserts the planted control is caught,
//! so `cargo test --benches` is green.

use std::fs;
use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    BLAZE_TOLERANCE_PCT, BoundsViolation, Certificate, Key, Measurement, MemoryStore, Metric,
    Store, Tag, Watcher, bounds_fixture, bounds_key, drive_bounds, no_op, planted_over_budget,
};

const N: usize = 10_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The §2.1 no-op path, set up like the M6 acceptance tests: a watched
    // hot file, a certificate stamped at the watcher's generation, one
    // committed CAS record. The probe loop then times the real seam — one
    // integer compare plus one CAS probe per call (§4.2 gate: ≤500 µs).
    let dir = std::env::temp_dir().join(format!("smelt-cas-bounds-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let hot = dir.join("lib.rs");
    fs::write(&hot, b"fn a() {}\n")?;

    let mut watcher = Watcher::new()?;
    watcher.add(&hot)?;

    let cert = Certificate::new(
        watcher.generation(),
        Key::domain("smelt bounds bench", &[b"rl"]),
    );
    let cert_key = cert.key();
    let mut store = MemoryStore::new();
    store.insert(cert_key, Tag::Certificate.pack(false), &cert.encode())?;
    store.commit()?;

    let start = Instant::now();
    let mut hits = 0_usize;
    for _ in 0..N {
        if no_op(&watcher, &store, &cert_key)? {
            hits += 1;
        }
    }
    let elapsed = start.elapsed();
    let per_call_us = elapsed.as_nanos() / u128::try_from(N).unwrap_or(1) / 1000;
    let noop_us = u64::try_from(per_call_us).unwrap_or(0).max(1);

    let real = [Measurement {
        metric: Metric::NoOpRebuild,
        measured_us: noop_us,
    }];
    let report = drive_bounds(&real);
    println!(
        "no-op probe: {N} calls in {elapsed:?} (~{noop_us} µs/call) hits={hits} verdict={:?}",
        report.violations
    );
    assert_eq!(hits, N, "every probe must hit the no-op path");
    // Only the no-op row was measured, so the other five rows are correctly
    // flagged Unmeasured; the real reading itself must clear the gate.
    let gate_failures: Vec<&BoundsViolation> = report
        .violations
        .iter()
        .filter(|v| !matches!(v, BoundsViolation::Unmeasured(_)))
        .collect();
    assert!(
        gate_failures.is_empty(),
        "the real no-op path must pass the §4.2 0.5 ms gate: {gate_failures:?}"
    );
    assert!(report.within_budget.contains(&Metric::NoOpRebuild));

    // Blaze-rule boundary: bound + 10% passes, bound + 11% is caught.
    for (over_pct, should_pass) in [
        (BLAZE_TOLERANCE_PCT, true),
        (BLAZE_TOLERANCE_PCT + 1, false),
    ] {
        let measurements: Vec<Measurement> = Metric::ALL
            .iter()
            .map(|&metric| Measurement {
                metric,
                measured_us: metric.budget_us() + metric.budget_us() * over_pct / 100,
            })
            .collect();
        let boundary = drive_bounds(&measurements);
        println!("bound +{over_pct}%: violations={:?}", boundary.violations);
        assert_eq!(
            boundary.violations.is_empty(),
            should_pass,
            "bound +{over_pct}% must {}pass",
            if should_pass { "" } else { "not " }
        );
        black_box(&boundary);
    }

    // The honest fixture and the planted control.
    let honest = bounds_fixture();
    assert!(
        honest.violations.is_empty(),
        "at-budget fixture: {honest:?}"
    );
    let planted = planted_over_budget();
    assert!(
        planted.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::OverBudget {
                metric: Metric::WarmEdit,
                ..
            }
        )),
        "the planted overrun must be caught"
    );

    // The verdict key is content-addressed: same readings, same key.
    let key = bounds_key(&real);
    assert_eq!(key, bounds_key(&real), "verdict keys are deterministic");
    black_box(key);

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
