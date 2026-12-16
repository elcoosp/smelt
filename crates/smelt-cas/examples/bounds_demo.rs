//! §4.2 launch-gate bounds demo: feed measurements through the harness and
//! print the gate verdict, then trip the planted control.
//!
//! Mirrors §4.2 M6 ("every bound measured within 10% (blaze rule); no-op
//! ≤0.5 ms; warm edit ≤2 ms") over the §4.1 budget table: every row carries
//! a measurement, the blaze rule bounds regressions only, and the two named
//! hard gates bind regardless of the tolerance.

use smelt_cas::{
    BoundsViolation, Measurement, Metric, bounds_fixture, bounds_key, drive_bounds,
    planted_over_budget,
};

fn main() {
    // The honest launch state: every §4.1 row measured at its bound.
    let honest = bounds_fixture();
    println!(
        "at-budget run: violations={:?} within_budget={}",
        honest.violations,
        honest.within_budget.len()
    );
    assert!(honest.violations.is_empty(), "{:?}", honest.violations);

    // The planted control: the warm-edit row 25% over its ~1.75 ms bound —
    // past the blaze-rule limit and past the §4.2 2 ms hard gate.
    let planted = planted_over_budget();
    println!("planted warm-edit overrun: {:?}", planted.violations);
    assert!(planted.violations.iter().any(|v| matches!(
        v,
        BoundsViolation::OverBudget {
            metric: Metric::WarmEdit,
            ..
        }
    )));
    assert!(planted.violations.iter().any(|v| matches!(
        v,
        BoundsViolation::HardGate {
            metric: Metric::WarmEdit,
            ..
        }
    )));

    // A partial measurement set fails the gate: "every bound measured".
    let partial = [Measurement {
        metric: Metric::NoOpRebuild,
        measured_us: 200,
    }];
    let report = drive_bounds(&partial);
    println!(
        "one row measured: {} violations (unmeasured rows fail)",
        report.violations.len()
    );
    assert_eq!(report.violations.len(), Metric::ALL.len() - 1);

    // The verdict is content-addressed, so a launch run's verdict reopens
    // under one CAS key.
    println!("verdict key: {}", bounds_key(&partial));
}
